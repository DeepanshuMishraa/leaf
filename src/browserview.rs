//! The browser and simulator drawn by the terminal itself.
//!
//! The WebKit helper (src/browser/surface.swift) runs the whole browser, its
//! bar, find bar, composer and dialogs included, in a window off the Mac's
//! screen, and sends pictures of it here. This view draws them into the pane
//! with Kitty graphics (`kitty`) and sends back the mouse, keys and pastes
//! the terminal reports. Because the pane itself holds the browser, it shows
//! wherever the terminal does: in Rex on the Mac, on an iPhone or iPad
//! connected to the same session, or in any other terminal with Kitty
//! graphics. Nothing floats over the terminal, so nothing can drift away
//! from it or disappear when spaces change.
//!
//! The pane is cut into rows of cells, each known by its content (`Rows`),
//! and only rows the terminal doesn't hold yet are sent: typing in a field
//! sends a row, and scrolling sends the rows that come into view while the
//! rest move, which matters most over a phone's connection.
//!
//! Questions about elements picked in the page come from the helper as the
//! overlay's requests do, and are answered by `browser::answer`.

use std::collections::{HashMap, HashSet};
use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::process::{ChildStdin, Command as Process, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use base64::Engine;
use crossterm::event::{
    self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, Event as TermEvent, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, KeyboardEnhancementFlags, MouseButton, MouseEvent, MouseEventKind,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate, SetTitle};
use crossterm::{execute, queue};
use ratatui::layout::Rect;
use ratatui_image::picker::{Picker, ProtocolType};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::browserkeys::BrowserAction;
use crate::browserlog::{self, BrowserLog};
use crate::designchrome::{self, Chrome};
use crate::keymap::Keymap;
use crate::kitty::{self, Encoded, Kitty};

/// The largest message the helper may send: a frame for a 6K pane.
const MAX_MESSAGE: usize = 8 + 6144 * 3456 * 4;
/// How long the loop waits for input or a frame before it looks anyway.
const IDLE: Duration = Duration::from_millis(100);

#[derive(Debug, thiserror::Error)]
pub enum ViewFailed {
    #[error("this terminal doesn't show Kitty graphics")]
    NoGraphics,
    #[error("couldn't start the helper at {path} ({error})")]
    Start { path: String, error: io::Error },
    #[error("the terminal stopped responding ({0})")]
    Terminal(#[from] io::Error),
    #[error("the pane helper stopped ({0})")]
    HelperStopped(String),
    #[error("{0}")]
    Setup(String),
}

// MARK: The helper's protocol

/// Input for the helper, one JSON line on its stdin.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Command {
    /// The pane's size in pixels, and device pixels per point.
    Resize {
        width: u32,
        height: u32,
        scale: f64,
    },
    Mouse {
        action: MouseAction,
        button: Button,
        x: u32,
        y: u32,
        mods: Vec<&'static str>,
    },
    Scroll {
        x: u32,
        y: u32,
        dx: i32,
        dy: i32,
        mods: Vec<&'static str>,
    },
    /// `key` names a key that types no text (`enter`, `left`, `f5`); for
    /// one that does it's empty and `text` holds what it types.
    Key {
        key: String,
        text: String,
        mods: Vec<&'static str>,
    },
    /// Pasted text.
    Text {
        text: String,
    },
    FocusLost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum MouseAction {
    Down,
    Up,
    Drag,
    Move,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Button {
    Left,
    Right,
    Middle,
}

impl From<MouseButton> for Button {
    fn from(button: MouseButton) -> Self {
        match button {
            MouseButton::Left => Button::Left,
            MouseButton::Right => Button::Right,
            MouseButton::Middle => Button::Middle,
        }
    }
}

/// What the helper tells this view, beside the requests `browser::answer`
/// handles.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Event {
    /// The page's title, for the terminal's.
    Title {
        title: String,
    },
    /// What a copy put on the Mac's clipboard, for the person's own.
    Clipboard {
        text: String,
    },
    /// The person closed the browser (`cmd+w`, the bar's close button).
    Closed {},
    Failed {
        message: String,
    },
}

/// One message from the helper's stdout.
#[derive(Debug, PartialEq)]
enum Message {
    Event(Event),
    /// A request for leaf, as the overlay sends them: a question for the
    /// agent, or which agent that would be.
    Request(String),
    Frame {
        width: u32,
        height: u32,
        pixels: Vec<u8>,
    },
}

/// The requests the view's `answer` handles, by their key: `browser::answer`
/// for web pages, `designview` for the design canvas.
const REQUESTS: [&str; 4] = ["ask", "agent", "pane_address", "design"];

/// Swift draws at this size. Only a deliberately reduced frame is
/// stretched across the grid, so resizing can't put an old frame under
/// the pointer coordinates of the new one.
fn simulator_frame_fits(grid: Grid, width: u32, height: u32) -> bool {
    let (w, h) = grid.pixels();
    let reduce = reduction(w, h);
    width > 0 && height > 0 && (width, height) == (w / reduce, h / reduce)
}

impl Message {
    /// Reads one message: a kind byte, a little-endian u32 length, the body.
    /// `None` at the end of the stream.
    fn read(from: &mut impl Read) -> io::Result<Option<Message>> {
        loop {
            let mut header = [0u8; 5];
            match from.read_exact(&mut header) {
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
                other => other?,
            }
            let length = u32::from_le_bytes([header[1], header[2], header[3], header[4]]) as usize;
            if length > MAX_MESSAGE {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("a message of {length} bytes, more than a frame can be"),
                ));
            }
            if header[0] == b'F' {
                return Message::read_frame(from, length).map(Some);
            }
            let mut body = vec![0; length];
            from.read_exact(&mut body)?;
            // An event from a newer helper is skipped, not fatal.
            if let Some(message) = Message::decode(header[0], body)? {
                return Ok(Some(message));
            }
        }
    }

    /// Reads a frame's body of `length` bytes: its size, then the pixels,
    /// straight into their own buffer. A frame can be tens of megabytes, and
    /// cutting the size off the front afterwards would move all of it.
    fn read_frame(from: &mut impl Read, length: usize) -> io::Result<Message> {
        let invalid = |why: String| io::Error::new(io::ErrorKind::InvalidData, why);
        if length < 8 {
            return Err(invalid(format!("a frame of {length} bytes")));
        }
        let mut size = [0u8; 8];
        from.read_exact(&mut size)?;
        let width = u32::from_le_bytes([size[0], size[1], size[2], size[3]]);
        let height = u32::from_le_bytes([size[4], size[5], size[6], size[7]]);
        let expected = u64::from(width) * u64::from(height);
        if width == 0 || height == 0 || (length - 8) as u64 / 4 != expected || length % 4 != 0 {
            return Err(invalid(format!(
                "a {width}×{height} frame with {} bytes of pixels, expected 4 bytes per pixel",
                length - 8
            )));
        }
        let mut pixels = vec![0; length - 8];
        from.read_exact(&mut pixels)?;
        Ok(Message::Frame {
            width,
            height,
            pixels,
        })
    }

    fn decode(kind: u8, body: Vec<u8>) -> io::Result<Option<Message>> {
        let invalid = |why: String| io::Error::new(io::ErrorKind::InvalidData, why);
        match kind {
            b'J' => {
                let value: serde_json::Value = serde_json::from_slice(&body)
                    .map_err(|e| invalid(format!("an event that isn't JSON ({e})")))?;
                let request = value
                    .as_object()
                    .is_some_and(|object| REQUESTS.iter().any(|key| object.contains_key(*key)));
                if request {
                    return Ok(Some(Message::Request(value.to_string())));
                }
                Ok(serde_json::from_value(value).ok().map(Message::Event))
            }
            other => Err(invalid(format!("a message of unknown kind {other}"))),
        }
    }
}

// MARK: Rows

/// How the pane is cut: its size in cells and a cell's size in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Grid {
    cols: u16,
    rows: u16,
    cell: (u16, u16),
    /// Counts the changes of size. The terminal's pictures are let go of at
    /// each one, so a grid that comes back to an earlier size is still a
    /// new one, whose rows all have to be sent again.
    generation: u64,
}

impl Grid {
    /// The frame size, in pixels, that fills the grid exactly.
    fn pixels(self) -> (u32, u32) {
        (
            u32::from(self.cols) * u32::from(self.cell.0),
            u32::from(self.rows) * u32::from(self.cell.1),
        )
    }
}

/// A frame as the helper sends it: BGRA, rows packed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Frame {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

/// A row of the pane's pixels, known by their content.
type RowKey = u64;

/// FNV-style hashing a word at a time: fast enough to run over every pixel
/// of every frame, and 64 bits leave collisions out of reach.
fn row_key(pixels: &[u8]) -> RowKey {
    let (words, rest) = pixels.as_chunks::<8>();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for word in words {
        hash = (hash ^ u64::from_le_bytes(*word)).wrapping_mul(0x0100_0000_01b3);
        hash ^= hash >> 29;
    }
    for byte in rest {
        hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// What the screen is to show next.
enum Update {
    /// A frame that doesn't fit the grid, shown whole, stretched over the
    /// pane, while the helper catches up with a new size.
    Whole(Encoded),
    /// The pane row by row, each row named by its content, with pictures
    /// for the rows the terminal doesn't have yet.
    Rows {
        rows: Vec<RowKey>,
        pictures: HashMap<RowKey, Encoded>,
    },
}

impl Update {
    /// Folds a newer update into this one, which hasn't been shown yet: the
    /// newer layout wins, and every picture either brings stays, since the
    /// newer one counts on the older one's having arrived.
    fn merge(&mut self, newer: Update) {
        let older = std::mem::replace(self, newer);
        if let (Update::Rows { pictures: kept, .. }, Update::Rows { rows, pictures }) =
            (older, self)
        {
            // Rows the newest layout doesn't show are of no use; one that
            // comes back later is encoded again.
            for (key, picture) in kept {
                if rows.contains(&key) {
                    pictures.entry(key).or_insert(picture);
                }
            }
        }
    }
}

/// Cuts frames into rows of cells and finds the ones the terminal lacks.
/// A page that scrolls brings back rows it already has, one cell lower or
/// higher, so a scroll costs only the rows that come into view, and a fixed
/// header costs nothing. Every row is sent sharp.
#[derive(Default)]
struct Rows {
    /// The rows of the last frame, which the terminal holds.
    known: HashSet<RowKey>,
    grid: Option<Grid>,
    /// Frames keep their alpha, so the terminal shows through clear
    /// pixels (the design canvas).
    see_through: bool,
}

impl Rows {
    fn encoder(&self) -> fn(u32, u32, &[u8]) -> Option<Encoded> {
        if self.see_through {
            Encoded::bgra_see_through
        } else {
            Encoded::bgra
        }
    }

    fn update(&mut self, grid: Grid, frame: &Frame) -> Option<Update> {
        if grid.cols == 0 || grid.rows == 0 {
            return None;
        }
        if (frame.width, frame.height) != grid.pixels() {
            self.known.clear();
            self.grid = None;
            return (self.encoder())(frame.width, frame.height, &frame.pixels).map(Update::Whole);
        }
        if self.grid != Some(grid) {
            self.known.clear();
            self.grid = Some(grid);
        }
        let size = frame.width as usize * 4 * usize::from(grid.cell.1);
        let cut: Vec<&[u8]> = frame.pixels.chunks_exact(size).collect();
        let rows = keys_of(&cut);
        let mut fresh: Vec<(RowKey, &[u8])> = Vec::new();
        for (&key, &pixels) in rows.iter().zip(&cut) {
            if !self.known.contains(&key) && !fresh.iter().any(|(seen, _)| *seen == key) {
                fresh.push((key, pixels));
            }
        }
        let height = u32::from(grid.cell.1);
        let pictures = encode_all(&fresh, frame.width, height, self.encoder());
        self.known = rows.iter().copied().collect();
        Some(Update::Rows { rows, pictures })
    }
}

/// Hash and encode on the same workers for every frame.
fn keys_of(rows: &[&[u8]]) -> Vec<RowKey> {
    rows.par_iter().map(|row| row_key(row)).collect()
}

fn encode_all(
    rows: &[(RowKey, &[u8])],
    width: u32,
    height: u32,
    encode: fn(u32, u32, &[u8]) -> Option<Encoded>,
) -> HashMap<RowKey, Encoded> {
    rows.par_iter()
        .filter_map(|(key, pixels)| Some((*key, encode(width, height, pixels)?)))
        .collect()
}

/// What reaches the loop from other threads. Everything comes down one
/// channel, so the loop sleeps until there's something to do and draws a
/// frame the moment it's cut, rather than at the next poll.
enum Incoming {
    /// What the terminal reports: keys, the mouse, pastes and resizes.
    Terminal(TermEvent),
    /// Reading the terminal failed.
    TerminalFailed(io::Error),
    Event(Event),
    Request(String),
    /// An answer to a request, for the helper.
    Reply(String),
    /// A new update is in the slot.
    Frame,
    /// The helper closed its output, with why.
    Gone(String),
}

/// The newest frame not yet cut, and the signal that one arrived.
#[derive(Default)]
struct Latest {
    frame: Mutex<Option<Frame>>,
    arrived: Condvar,
    closed: AtomicBool,
}

/// Reads the helper's messages on a thread of its own, and cuts frames on
/// another. Only the newest frame is ever cut: a slow terminal skips frames
/// rather than falling behind, and updates not yet shown merge in `slot`.
fn read_helper(
    from: impl Read + Send + 'static,
    to: Sender<Incoming>,
    slot: Arc<Mutex<Option<(u64, Update)>>>,
    grid: Arc<Mutex<Grid>>,
    log: BrowserLog,
    simulator: bool,
    see_through: bool,
) {
    let latest = Arc::new(Latest::default());
    let frames = Arc::clone(&latest);
    let wake = to.clone();
    std::thread::spawn(move || cut_frames(&frames, &grid, &slot, &wake, simulator, see_through));
    std::thread::spawn(move || {
        let mut from = BufReader::with_capacity(1 << 20, from);
        let mut frames: u64 = 0;
        loop {
            let incoming = match Message::read(&mut from) {
                Ok(Some(Message::Event(event))) => Incoming::Event(event),
                Ok(Some(Message::Request(line))) => Incoming::Request(line),
                Ok(Some(Message::Frame {
                    width,
                    height,
                    pixels,
                })) => {
                    frames += 1;
                    if browserlog::worth_logging(frames) {
                        log.line(&format!("frame {frames} from the helper: {width}x{height}"));
                    }
                    if let Ok(mut waiting) = latest.frame.lock() {
                        *waiting = Some(Frame {
                            width,
                            height,
                            pixels,
                        });
                        latest.arrived.notify_one();
                    }
                    continue;
                }
                Ok(None) => Incoming::Gone("it closed its output".into()),
                Err(error) => Incoming::Gone(error.to_string()),
            };
            if let Incoming::Gone(why) = &incoming {
                log.line(&format!("helper output ended after {frames} frames: {why}"));
            }
            let gone = matches!(incoming, Incoming::Gone(_));
            if to.send(incoming).is_err() || gone {
                break;
            }
        }
        if let Ok(_waiting) = latest.frame.lock() {
            latest.closed.store(true, Ordering::Release);
            latest.arrived.notify_one();
        }
    });
}

/// Reads the terminal on a thread of its own until `stop` is set.
fn read_terminal(to: Sender<Incoming>, stop: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            // A timeout, so a stopped loop is noticed: `read` alone would
            // wait for a key that may never come.
            let incoming = match event::poll(IDLE) {
                Ok(false) => continue,
                Ok(true) => match event::read() {
                    Ok(event) => Incoming::Terminal(event),
                    Err(error) => Incoming::TerminalFailed(error),
                },
                Err(error) => Incoming::TerminalFailed(error),
            };
            let failed = matches!(incoming, Incoming::TerminalFailed(_));
            if to.send(incoming).is_err() || failed {
                break;
            }
        }
    });
}

fn cut_frames(
    latest: &Latest,
    grid: &Mutex<Grid>,
    slot: &Mutex<Option<(u64, Update)>>,
    to: &Sender<Incoming>,
    simulator: bool,
    see_through: bool,
) {
    let mut rows = Rows {
        see_through,
        ..Rows::default()
    };
    loop {
        let frame = {
            let Ok(waiting) = latest.frame.lock() else {
                return;
            };
            let Ok(mut waiting) = latest.arrived.wait_while(waiting, |frame| {
                frame.is_none() && !latest.closed.load(Ordering::Acquire)
            }) else {
                return;
            };
            if latest.closed.load(Ordering::Acquire) {
                return;
            }
            waiting.take()
        };
        let (Some(frame), Ok(grid)) = (frame, grid.lock().map(|grid| *grid)) else {
            continue;
        };
        if simulator && !simulator_frame_fits(grid, frame.width, frame.height) {
            continue;
        }
        let Some(update) = rows.update(grid, &frame) else {
            continue;
        };
        let Ok(mut slot) = slot.lock() else { return };
        let wake = slot.is_none();
        // An update for an earlier size is of no use any more.
        match slot.as_mut() {
            Some((generation, waiting)) if *generation == grid.generation => waiting.merge(update),
            _ => *slot = Some((grid.generation, update)),
        }
        drop(slot);
        if wake && to.send(Incoming::Frame).is_err() {
            return;
        }
    }
}

// MARK: Keys for the page

fn mods(modifiers: KeyModifiers) -> Vec<&'static str> {
    [
        (KeyModifiers::SHIFT, "shift"),
        (KeyModifiers::CONTROL, "ctrl"),
        (KeyModifiers::ALT, "alt"),
        (KeyModifiers::SUPER, "cmd"),
    ]
    .into_iter()
    .filter(|(flag, _)| modifiers.contains(*flag))
    .map(|(_, name)| name)
    .collect()
}

/// The key the browser gets for a key typed in the terminal.
fn page_key(key: &KeyEvent) -> Option<Command> {
    let mut modifiers = key.modifiers;
    let named = |name: &str| (name.to_owned(), String::new());
    let (name, text) = match key.code {
        KeyCode::Char(c) => (String::new(), c.to_string()),
        KeyCode::Enter => named("enter"),
        KeyCode::Tab => named("tab"),
        KeyCode::BackTab => {
            modifiers |= KeyModifiers::SHIFT;
            named("tab")
        }
        KeyCode::Backspace => named("backspace"),
        KeyCode::Esc => named("esc"),
        KeyCode::Left => named("left"),
        KeyCode::Right => named("right"),
        KeyCode::Up => named("up"),
        KeyCode::Down => named("down"),
        KeyCode::Home => named("home"),
        KeyCode::End => named("end"),
        KeyCode::PageUp => named("pageup"),
        KeyCode::PageDown => named("pagedown"),
        KeyCode::Delete => named("delete"),
        KeyCode::Insert => named("insert"),
        KeyCode::F(n @ 1..=12) => (format!("f{n}"), String::new()),
        _ => return None,
    };
    Some(Command::Key {
        key: name,
        text,
        mods: mods(modifiers),
    })
}

/// The browser shortcut an action stands for, as a key for the helper.
fn shortcut(action: BrowserAction) -> Option<Command> {
    let (text, mods) = action.shortcut()?;
    Some(Command::Key {
        key: String::new(),
        text: text.to_owned(),
        mods: mods.to_vec(),
    })
}

// MARK: The view

/// What the helper shows, which decides how keys, frames and the rows
/// around the picture work.
pub(crate) enum Pane {
    /// A web page, with leaf's browser keys.
    Browser(Keymap<BrowserAction>),
    /// The live phone: every key goes to it, and its frames are kept small
    /// enough to stream.
    Simulator,
    /// The design canvas, with leaf's panels drawn as text around it.
    Design(Box<Chrome>),
}

impl Pane {
    fn chrome(&mut self) -> Option<&mut Chrome> {
        match self {
            Pane::Design(chrome) => Some(chrome),
            _ => None,
        }
    }

    /// Rows above and below the picture that leaf draws text in.
    fn rows_around(&self) -> (u16, u16) {
        match self {
            Pane::Design(_) => (designchrome::TOP, designchrome::BOTTOM),
            _ => (0, 0),
        }
    }
}

struct App {
    helper: ChildStdin,
    pane: Pane,
    answer: Answer,
    grid: Arc<Mutex<Grid>>,
    /// Columns and rows of the terminal, and the pixels of one cell.
    size: (u16, u16),
    cell: (u16, u16),
    frame_cell: (u16, u16),
    /// Mouse positions come in pixels (SGR-Pixels, mode 1016), not cells.
    pixel_mouse: bool,
    /// How many times smaller than the pane the helper draws: 1, except for
    /// a pane too big for one frame to fit in a message.
    reduce: u32,
    /// The button held since a press, so its release goes to the browser too.
    pressed: Option<MouseButton>,
    kitty: Kitty,
    /// The pictures in the terminal, by the row they show, and which row
    /// goes where. A frame that didn't fit is shown whole instead.
    pictures: HashMap<RowKey, kitty::Image>,
    rows: Vec<RowKey>,
    whole: Option<kitty::Image>,
    title: String,
    /// Text to put on the clipboard with OSC 52.
    copy: Option<String>,
    /// Replies to requests, from the threads that answer them.
    replies: Sender<Incoming>,
    quit: bool,
    log: BrowserLog,
    /// Updates drawn so far, counted for the log.
    drawn: u64,
}

impl App {
    fn send(&mut self, command: &Command) {
        // A helper that's gone shows up as `Incoming::Gone`; nothing to do here.
        if let Ok(mut line) = serde_json::to_vec(command) {
            line.push(b'\n');
            let _ = self
                .helper
                .write_all(&line)
                .and_then(|()| self.helper.flush());
        }
    }

    /// Device pixels per point. A cell over 24 pixels tall comes from a
    /// Retina screen; terminals report device pixels.
    fn scale(&self) -> u32 {
        if self.cell.1 >= 24 { 2 } else { 1 }
    }

    /// A reply for the page, one JSON line, as answers to its requests go.
    fn reply(&mut self, reply: &str) {
        let _ = self
            .helper
            .write_all(reply.as_bytes())
            .and_then(|()| self.helper.write_all(b"\n"))
            .and_then(|()| self.helper.flush());
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        self.size = (cols, rows);
        if let Some(chrome) = self.pane.chrome() {
            chrome.touch();
        }
        // The picture leaves the rows leaf draws text in.
        let (above, below) = self.pane.rows_around();
        let rows = rows.saturating_sub(above + below).max(1);
        if let Ok(window) = crossterm::terminal::window_size()
            && window.width > 0
            && window.height > 0
            && window.columns > 0
            && window.rows > 0
        {
            self.cell = (
                (window.width / window.columns).max(1),
                (window.height / window.rows).max(1),
            );
        }
        let cell = match self.pane {
            Pane::Simulator => simulator_cell(cols, rows, self.cell),
            Pane::Design(_) => design_cell(self.cell),
            Pane::Browser(_) => self.cell,
        };
        self.frame_cell = cell;
        let Ok(mut shared) = self.grid.lock() else {
            return;
        };
        let changed = (shared.cols, shared.rows, shared.cell) != (cols, rows, cell);
        if changed {
            *shared = Grid {
                cols,
                rows,
                cell,
                generation: shared.generation + 1,
            };
        }
        let grid = *shared;
        drop(shared);
        if changed {
            // Pictures are placed at the size they were made for.
            for (_, old) in self.pictures.drain() {
                self.kitty.free(old);
            }
            if let Some(old) = self.whole.take() {
                self.kitty.free(old);
            }
            self.rows.clear();
        }
        let (width, height) = grid.pixels();
        self.reduce = reduction(width, height);
        let command = Command::Resize {
            width: width / self.reduce,
            height: height / self.reduce,
            scale: f64::from(self.scale()) * f64::from(cell.1)
                / f64::from(self.cell.1)
                / f64::from(self.reduce),
        };
        self.log.line(&format!(
            "pane {cols}x{rows} cells of {}x{} pixels; sent {command:?}",
            self.cell.0, self.cell.1
        ));
        self.send(&command);
    }

    fn key(&mut self, key: KeyEvent) {
        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            return;
        }
        let keys = match &mut self.pane {
            Pane::Browser(keys) => keys,
            Pane::Design(chrome) => {
                match chrome.key(&key) {
                    designchrome::Key::Page => {
                        if let Some(command) = page_key(&key) {
                            self.send(&command);
                        }
                    }
                    designchrome::Key::Taken => {}
                    designchrome::Key::Reply(reply) => self.reply(&reply),
                }
                return;
            }
            Pane::Simulator => {
                if let Some(command) = page_key(&key) {
                    self.send(&command);
                }
                return;
            }
        };
        // `cmd` belongs to the page. Key bindings can't name it, so a plain
        // `z` binding would otherwise take `cmd+z` too.
        if key.modifiers.contains(KeyModifiers::SUPER) {
            if let Some(command) = page_key(&key) {
                self.send(&command);
            }
            return;
        }
        // Plain text goes to the page. Option can name a browser shortcut.
        let actions = if key.modifiers.contains(KeyModifiers::ALT) {
            keys.actions(&key)
        } else {
            keys.actions_while_typing(&key)
        };
        match actions.first().copied() {
            Some(BrowserAction::Quit) => self.quit = true,
            Some(action) => {
                if let Some(command) = shortcut(action) {
                    self.send(&command);
                }
            }
            None => {
                if let Some(command) = page_key(&key) {
                    self.send(&command);
                }
            }
        }
    }

    /// The pixel a mouse report points at.
    /// The pixel a mouse report points at, in the frames the helper draws.
    fn pixel(&self, event: &MouseEvent) -> (u32, u32) {
        let (x, y) = self.pane_pixel(event);
        // The picture starts below the rows of text above it.
        let y = y.saturating_sub(u32::from(self.pane.rows_around().0) * u32::from(self.cell.1));
        (
            frame_pixel(x, self.cell.0, self.frame_cell.0) / self.reduce,
            frame_pixel(y, self.cell.1, self.frame_cell.1) / self.reduce,
        )
    }

    /// The pixel a mouse report points at, in the pane.
    fn pane_pixel(&self, event: &MouseEvent) -> (u32, u32) {
        if self.pixel_mouse {
            // crossterm takes one off the reported position, and Rex counts
            // pixels from 0, which comes out as the largest number.
            (
                u32::from(event.column.wrapping_add(1)),
                u32::from(event.row.wrapping_add(1)),
            )
        } else {
            let (w, h) = (u32::from(self.cell.0), u32::from(self.cell.1));
            (
                u32::from(event.column) * w + w / 2,
                u32::from(event.row) * h + h / 2,
            )
        }
    }

    /// Whether a mouse report is on the design canvas's text rather than its
    /// picture, or the comment box is open and holds the pointer back.
    /// The terminal row under the mouse, whether it reports cells or pixels.
    fn cell_row(&self, event: &MouseEvent) -> u16 {
        if self.pixel_mouse {
            u16::try_from(u32::from(event.row.wrapping_add(1)) / u32::from(self.cell.1))
                .unwrap_or(u16::MAX)
        } else {
            event.row
        }
    }

    fn off_picture(&mut self, event: &MouseEvent) -> bool {
        let (cols, rows) = self.size;
        let Pane::Design(chrome) = &self.pane else {
            return false;
        };
        let row = self.cell_row(event);
        let picture = designchrome::TOP
            ..rows.saturating_sub(designchrome::BOTTOM + chrome.covers(cols, rows));
        let pointing = matches!(
            event.kind,
            MouseEventKind::Down(_) | MouseEventKind::Up(_) | MouseEventKind::Drag(_)
        );
        // A press that began on the picture still ends there.
        let held = self.pressed.is_some()
            && matches!(event.kind, MouseEventKind::Up(_) | MouseEventKind::Drag(_));
        (!picture.contains(&row) && !held) || (chrome.typing() && pointing)
    }

    fn mouse(&mut self, event: MouseEvent) {
        // The wheel over the panel scrolls a long layer card.
        let down = match event.kind {
            MouseEventKind::ScrollDown => Some(true),
            MouseEventKind::ScrollUp => Some(false),
            _ => None,
        };
        if let Some(down) = down {
            let row = self.cell_row(&event);
            let (cols, rows) = self.size;
            if let Pane::Design(chrome) = &mut self.pane {
                let bottom = rows.saturating_sub(designchrome::BOTTOM);
                let panel = bottom.saturating_sub(chrome.covers(cols, rows))..bottom;
                if panel.contains(&row) {
                    chrome.scroll_panel(down, cols, rows);
                    return;
                }
            }
        }
        if self.off_picture(&event) {
            return;
        }
        let (x, y) = self.pixel(&event);
        let held = mods(event.modifiers);
        let step = 3 * i32::from(self.frame_cell.1) / self.reduce as i32;
        let mouse = |action, button: MouseButton, mods| Command::Mouse {
            action,
            button: button.into(),
            x,
            y,
            mods,
        };
        let scroll = |dx, dy, mods| Command::Scroll { x, y, dx, dy, mods };
        let command = match event.kind {
            MouseEventKind::Down(button) => {
                self.pressed = Some(button);
                mouse(MouseAction::Down, button, held)
            }
            MouseEventKind::Up(button) => {
                if self.pressed.take().is_none() {
                    return;
                }
                mouse(MouseAction::Up, button, held)
            }
            MouseEventKind::Drag(button) => mouse(MouseAction::Drag, button, held),
            MouseEventKind::Moved => mouse(MouseAction::Move, MouseButton::Left, held),
            MouseEventKind::ScrollDown => scroll(0, step, held),
            MouseEventKind::ScrollUp => scroll(0, -step, held),
            MouseEventKind::ScrollRight => scroll(step, 0, held),
            MouseEventKind::ScrollLeft => scroll(-step, 0, held),
        };
        self.send(&command);
    }

    fn event(&mut self, event: Event) -> Result<(), ViewFailed> {
        match event {
            Event::Title { title } => {
                // A page writes its title, and a control character in it
                // could end the terminal's title sequence early.
                let title: String = title.chars().filter(|c| !c.is_control()).collect();
                let title = match title.trim() {
                    "" | "browser" => "leaf browser".to_owned(),
                    title => title.to_owned(),
                };
                if title != self.title {
                    let _ = queue!(io::stdout(), SetTitle(&title));
                    self.title = title;
                }
            }
            Event::Clipboard { text } => self.copy = Some(text),
            Event::Closed {} => self.quit = true,
            Event::Failed { message } => return Err(ViewFailed::HelperStopped(message)),
        }
        Ok(())
    }

    /// Answers a request on a thread: sending a question to the agent can
    /// take a moment. The reply goes back to the helper by `replies`.
    fn request(&mut self, line: String) {
        // The design canvas's panels are leaf's to draw, not a question.
        if let Some(chrome) = self.pane.chrome()
            && let Some(reply) = chrome.take(&line)
        {
            if let Some(reply) = reply {
                self.reply(&reply);
            }
            return;
        }
        let replies = self.replies.clone();
        let answer = Arc::clone(&self.answer);
        std::thread::spawn(move || {
            if let Some(reply) = answer(&line) {
                let _ = replies.send(Incoming::Reply(reply));
            }
        });
    }

    /// Takes the latest update: uploads the rows the terminal lacks, and
    /// lets go of the ones no row shows any more.
    fn take_update(&mut self, slot: &Mutex<Option<(u64, Update)>>) -> bool {
        let Some((generation, update)) = slot.lock().ok().and_then(|mut slot| slot.take()) else {
            return false;
        };
        // Cut before the last resize: the rows it counts on were let go of.
        if self
            .grid
            .lock()
            .map_or(true, |grid| grid.generation != generation)
        {
            return false;
        }
        let cols = self.size.0;
        match update {
            Update::Whole(encoded) => {
                if let Some(old) = self.whole.take() {
                    self.kitty.free(old);
                }
                for (_, old) in self.pictures.drain() {
                    self.kitty.free(old);
                }
                self.rows.clear();
                self.whole = Some(self.kitty.upload_encoded(&encoded, cols, self.size.1, 1));
            }
            Update::Rows { rows, pictures } => {
                if let Some(old) = self.whole.take() {
                    self.kitty.free(old);
                }
                let wanted: HashSet<RowKey> = rows.iter().copied().collect();
                for (key, encoded) in pictures {
                    if wanted.contains(&key) && !self.pictures.contains_key(&key) {
                        let image = self.kitty.upload_encoded(&encoded, cols, 1, 1);
                        self.pictures.insert(key, image);
                    }
                }
                let gone: Vec<RowKey> = self
                    .pictures
                    .keys()
                    .filter(|key| !wanted.contains(key))
                    .copied()
                    .collect();
                for key in gone {
                    if let Some(old) = self.pictures.remove(&key) {
                        self.kitty.free(old);
                    }
                }
                self.rows = rows;
            }
        }
        self.drawn += 1;
        if browserlog::worth_logging(self.drawn) {
            self.log.line(&format!("drew update {}", self.drawn));
        }
        true
    }

    fn flush_pixels(&mut self) -> io::Result<()> {
        let (cols, rows) = self.size;
        let (above, below) = self.pane.rows_around();
        let tall = rows.saturating_sub(above + below);
        // Rows at the bottom of the picture that the design panel covers.
        let covered = match &self.pane {
            Pane::Design(chrome) => chrome.covers(cols, rows),
            _ => 0,
        };
        let shown = tall.saturating_sub(covered);
        let wanted: Vec<(kitty::Image, Rect)> = match self.whole {
            // A whole frame can't leave the panel's rows; it waits for rows.
            Some(_) if covered > 0 => Vec::new(),
            Some(image) => vec![(image, Rect::new(0, above, cols, tall))],
            None => self
                .rows
                .iter()
                .enumerate()
                .filter_map(|(row, key)| {
                    let row = u16::try_from(row).ok()?;
                    if row >= shown {
                        return None;
                    }
                    let image = self.pictures.get(key)?;
                    Some((*image, Rect::new(0, above + row, cols, 1)))
                })
                .collect(),
        };
        self.kitty.flush(&mut io::stdout(), &wanted)
    }

    /// Draws the design canvas's panels when they changed.
    fn draw_chrome(&mut self) -> io::Result<()> {
        let (cols, rows) = self.size;
        let Some(chrome) = self.pane.chrome() else {
            return Ok(());
        };
        if !chrome.due() {
            return Ok(());
        }
        chrome.draw(&mut io::stdout(), cols, rows)
    }
}

/// The live phone can repaint every pixel during a turn. At large Retina
/// sizes, limit the pixels that have to cross the pipe and through Kitty
/// every frame. Keep rows aligned to terminal cells so they can still be
/// reused, and keep small panes at native resolution.
fn simulator_cell(cols: u16, rows: u16, native: (u16, u16)) -> (u16, u16) {
    const PIXELS: f64 = 1_350_000.0;
    let area = f64::from(cols) * f64::from(rows) * f64::from(native.0) * f64::from(native.1);
    let ratio = (PIXELS / area).sqrt().min(1.0);
    let scale = |size: u16| (f64::from(size) * ratio).max(1.0) as u16;
    (scale(native.0), scale(native.1))
}

fn frame_pixel(pixel: u32, native: u16, drawn: u16) -> u32 {
    (u64::from(pixel) * u64::from(drawn) / u64::from(native)) as u32
}

/// The cell the design canvas is drawn at: the terminal's own, at full size,
/// unlike the simulator's. A cell under 24 pixels tall comes from a 1x
/// screen or a terminal that reports points, and a Retina screen shows it
/// at twice that, so the canvas is drawn at twice the size there to keep
/// its text sharp. The page lays out the same either way.
fn design_cell(cell: (u16, u16)) -> (u16, u16) {
    if cell.1 < 24 {
        (cell.0.saturating_mul(2), cell.1.saturating_mul(2))
    } else {
        cell
    }
}

/// The smallest whole factor that brings a `width` × `height` pane under
/// the largest frame the helper may send. The page lays out the same; it's
/// drawn with fewer pixels and stretched over the pane.
fn reduction(width: u32, height: u32) -> u32 {
    (1..)
        .find(|d| {
            let pixels = u64::from(width / d) * u64::from(height / d);
            pixels * 4 + 8 <= MAX_MESSAGE as u64
        })
        .unwrap_or(1)
}

/// Whether the terminal reports mouse positions in pixels (DECRQM for mode
/// 1016 answers 1 or 2 when it knows the mode, 3 when it's always on).
/// Debug builds go by cells: crossterm overflows on a position of 0 there.
fn pixel_mouse_supported() -> bool {
    !cfg!(debug_assertions)
        && crate::viewer::query_terminal("\x1b[?1016$p")
            .is_some_and(|reply| decrpm_supported(&reply, b"1016"))
}

fn decrpm_supported(reply: &[u8], mode: &[u8]) -> bool {
    let mut needle = b"[?".to_vec();
    needle.extend_from_slice(mode);
    needle.push(b';');
    let Some(at) = reply
        .windows(needle.len())
        .position(|window| window == needle.as_slice())
    else {
        return false;
    };
    matches!(reply.get(at + needle.len()), Some(b'1' | b'2' | b'3'))
}

/// Opens the page (or the start page) in this terminal until the person
/// closes it. `executable` is the unpacked WebKit helper.
pub fn run(
    executable: &Path,
    url: Option<&str>,
    keys: Keymap<BrowserAction>,
    log: &BrowserLog,
) -> Result<(), ViewFailed> {
    let mut command = Process::new(executable);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(log.helper_stderr().map_or_else(Stdio::null, Stdio::from))
        .env("LEAF_BROWSER_SURFACE", "terminal")
        .env(
            "LEAF_AGENT",
            crate::agent::default_agent().unwrap_or_default(),
        )
        .env("LEAF_BROWSER_BAR", crate::browser::bar_path());
    if let Some(url) = url {
        command.env("LEAF_BROWSER_URL", url);
    }
    run_helper(
        command,
        "leaf browser",
        Pane::Browser(keys),
        Arc::new(|line| serde_json::to_string(&crate::browser::answer(line, |_| {})?).ok()),
        |_| Ok(()),
        log,
    )
}

pub(crate) type Answer = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Runs a native helper that speaks the terminal pane protocol. The helper
/// never handles Rex bindings. Rex resolves them before the PTY sees a key.
pub(crate) fn run_helper(
    mut command: Process,
    title: &str,
    mut pane: Pane,
    answer: Answer,
    started: impl FnOnce(u32) -> Result<(), String>,
    log: &BrowserLog,
) -> Result<(), ViewFailed> {
    let path = command.get_program().to_string_lossy().into_owned();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(
            io::stdout(),
            DisableMouseCapture,
            DisableBracketedPaste,
            DisableFocusChange,
            PopKeyboardEnhancementFlags
        );
        let _ = io::stdout().write_all(b"\x1b[?1016l");
        previous(info);
    }));
    // Cells are never drawn: ratatui only sets up the screen and puts it back.
    let _terminal = ratatui::init();
    let picker = Picker::from_query_stdio().unwrap_or_else(|error| {
        log.line(&format!("terminal query failed: {error}"));
        Picker::halfblocks()
    });
    let font = picker.font_size();
    log.line(&format!(
        "terminal: TERM={:?} TERM_PROGRAM={:?}; graphics {:?}, tmux {}, cell {}x{} pixels",
        std::env::var("TERM").unwrap_or_default(),
        std::env::var("TERM_PROGRAM").unwrap_or_default(),
        picker.protocol_type(),
        picker.tmux_detected(),
        font.width,
        font.height
    ));
    if picker.protocol_type() != ProtocolType::Kitty || picker.tmux_detected() {
        ratatui::restore();
        return Err(ViewFailed::NoGraphics);
    }
    let pixel_mouse = pixel_mouse_supported();
    let light = crate::viewer::query_color_scheme();
    let enhanced = crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false);
    log.line(&format!(
        "pixel mouse {pixel_mouse}, light theme {light:?}, keyboard enhancement {enhanced}; starting {}",
        path
    ));
    if let Some(light) = light {
        let variable = if matches!(pane, Pane::Browser(_)) {
            "LEAF_BROWSER_DARK"
        } else {
            "LEAF_TERMINAL_DARK"
        };
        command.env(variable, if light { "0" } else { "1" });
    }
    if let Some(chrome) = pane.chrome() {
        // The canvas behind the designs takes the terminal's own colors.
        chrome.set_colors(
            crate::viewer::query_color(11)
                .zip(crate::viewer::query_color(10))
                .map(|(background, foreground)| designchrome::Colors {
                    background,
                    foreground,
                }),
        );
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            ratatui::restore();
            return Err(ViewFailed::Start {
                path: path.clone(),
                error,
            });
        }
    };
    if let Err(error) = started(child.id()) {
        let _ = child.kill();
        let _ = child.wait();
        ratatui::restore();
        return Err(ViewFailed::Setup(error));
    }
    let (Some(to_helper), Some(from_helper)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        ratatui::restore();
        return Err(ViewFailed::Start {
            path: path.clone(),
            error: io::Error::other("its input and output weren't connected"),
        });
    };
    let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
    let cell = (font.width.max(1), font.height.max(1));
    let grid = Arc::new(Mutex::new(Grid {
        cols,
        rows,
        cell,
        generation: 0,
    }));
    let (sender, receiver) = mpsc::channel();
    let slot = Arc::new(Mutex::new(None));
    read_helper(
        from_helper,
        sender.clone(),
        Arc::clone(&slot),
        Arc::clone(&grid),
        log.clone(),
        matches!(pane, Pane::Simulator),
        matches!(pane, Pane::Design(_)),
    );
    let mut app = App {
        helper: to_helper,
        pane,
        answer,
        grid,
        size: (cols, rows),
        cell,
        frame_cell: cell,
        pixel_mouse,
        reduce: 1,
        pressed: None,
        kitty: Kitty::default(),
        pictures: HashMap::new(),
        rows: Vec::new(),
        whole: None,
        title: String::new(),
        copy: None,
        replies: sender.clone(),
        quit: false,
        log: log.clone(),
        drawn: 0,
    };
    let setup = execute!(
        io::stdout(),
        crossterm::cursor::Hide,
        EnableMouseCapture,
        EnableBracketedPaste,
        SetTitle(title)
    )
    .and_then(|()| {
        if matches!(app.pane, Pane::Simulator) {
            execute!(io::stdout(), EnableFocusChange)?;
        }
        if enhanced {
            execute!(
                io::stdout(),
                PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
            )?;
        }
        if pixel_mouse {
            io::stdout().write_all(b"\x1b[?1016h")?;
            io::stdout().flush()?;
        }
        Ok(())
    });
    app.resize(cols, rows);
    let stop = Arc::new(AtomicBool::new(false));
    read_terminal(sender, Arc::clone(&stop));
    let result = setup
        .map_err(ViewFailed::from)
        .and_then(|()| event_loop(&mut app, &receiver, &slot));
    stop.store(true, Ordering::Relaxed);
    log.line(&format!(
        "closed after {} drawn updates: {result:?}",
        app.drawn
    ));
    let _ = app.kitty.flush(&mut io::stdout(), &[]);
    let _ = io::stdout().write_all(b"\x1b[?1016l");
    if enhanced {
        let _ = execute!(io::stdout(), PopKeyboardEnhancementFlags);
    }
    let _ = execute!(
        io::stdout(),
        DisableMouseCapture,
        DisableBracketedPaste,
        DisableFocusChange,
        crossterm::cursor::Show
    );
    ratatui::restore();
    drop(app);
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn event_loop(
    app: &mut App,
    receiver: &Receiver<Incoming>,
    slot: &Mutex<Option<(u64, Update)>>,
) -> Result<(), ViewFailed> {
    while !app.quit {
        let first = match receiver.recv_timeout(IDLE) {
            Ok(incoming) => Some(incoming),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => {
                return Err(ViewFailed::HelperStopped("its messages stopped".into()));
            }
        };
        // Everything already waiting is handled before drawing.
        for incoming in first
            .into_iter()
            .chain(std::iter::from_fn(|| receiver.try_recv().ok()).take(127))
        {
            match incoming {
                Incoming::Terminal(TermEvent::Key(key)) => app.key(key),
                Incoming::Terminal(TermEvent::Mouse(mouse)) => app.mouse(mouse),
                Incoming::Terminal(TermEvent::Paste(text)) => {
                    // The design canvas's comment box takes a paste while open.
                    if !app.pane.chrome().is_some_and(|chrome| chrome.paste(&text)) {
                        app.send(&Command::Text { text });
                    }
                }
                Incoming::Terminal(TermEvent::Resize(cols, rows)) => app.resize(cols, rows),
                Incoming::Terminal(TermEvent::FocusLost) if matches!(app.pane, Pane::Simulator) => {
                    app.pressed = None;
                    app.send(&Command::FocusLost);
                }
                Incoming::Terminal(TermEvent::FocusGained | TermEvent::FocusLost) => {}
                Incoming::TerminalFailed(error) => return Err(ViewFailed::Terminal(error)),
                Incoming::Event(event) => app.event(event)?,
                Incoming::Request(line) => app.request(line),
                Incoming::Reply(mut reply) => {
                    reply.push('\n');
                    let _ = app
                        .helper
                        .write_all(reply.as_bytes())
                        .and_then(|()| app.helper.flush());
                }
                Incoming::Frame => {}
                // Closing from the browser sends `Closed` first.
                Incoming::Gone(_) if app.quit => {}
                Incoming::Gone(why) => return Err(ViewFailed::HelperStopped(why)),
            }
            if app.quit {
                break;
            }
        }
        let chrome_due = app.pane.chrome().is_some_and(Chrome::due);
        if app.take_update(slot) || chrome_due {
            // One synchronized update covers every row and the panels, so
            // the terminal never shows half of a change.
            queue!(io::stdout(), BeginSynchronizedUpdate)?;
            let drawn = app.draw_chrome().and_then(|()| app.flush_pixels());
            let ended = execute!(io::stdout(), EndSynchronizedUpdate);
            drawn.and(ended)?;
        } else {
            // Clears away replaced pictures once they've been covered long enough.
            app.flush_pixels()?;
        }
        if let Some(text) = app.copy.take() {
            let encoded = base64::engine::general_purpose::STANDARD.encode(text);
            let mut out = io::stdout();
            write!(out, "\x1b]52;c;{encoded}\x07")?;
            out.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(kind: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![kind];
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
        out
    }

    fn frame(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&width.to_le_bytes());
        body.extend_from_slice(&height.to_le_bytes());
        body.extend_from_slice(pixels);
        message(b'F', &body)
    }

    #[test]
    fn big_simulator_panes_keep_cell_aligned_frames_and_scale_pointer_positions() {
        assert_eq!(simulator_cell(75, 46, (16, 24)), (16, 24));
        let cell = simulator_cell(109, 43, (19, 38));
        assert_eq!(cell, (12, 24));
        assert_eq!(frame_pixel(19 * 54, 19, cell.0), 54 * u32::from(cell.0));
        assert_eq!(frame_pixel(38 * 21, 38, cell.1), 21 * u32::from(cell.1));
    }

    #[test]
    fn simulator_frames_from_the_old_size_cannot_cover_the_new_layout() {
        let narrow = Grid {
            cols: 50,
            rows: 40,
            cell: (16, 30),
            generation: 1,
        };
        let wide = Grid {
            cols: 100,
            generation: 2,
            ..narrow
        };
        assert!(simulator_frame_fits(narrow, 800, 1200));
        assert!(!simulator_frame_fits(wide, 800, 1200));
        assert!(simulator_frame_fits(wide, 1600, 1200));
    }

    #[test]
    fn simulator_focus_loss_is_a_distinct_message_to_release_touches() {
        let command = serde_json::to_value(Command::FocusLost).unwrap();
        assert_eq!(command, serde_json::json!({"op": "focus_lost"}));
    }

    #[test]
    fn frames_events_and_requests_are_read_in_order_and_the_stream_ends_cleanly() {
        let mut stream = frame(2, 1, &[1, 2, 3, 255, 4, 5, 6, 255]);
        stream.extend(message(b'J', br#"{"title":{"title":"Example"}}"#));
        stream.extend(message(b'J', br#"{"agent":{}}"#));
        let mut reader = stream.as_slice();
        assert_eq!(
            Message::read(&mut reader).unwrap(),
            Some(Message::Frame {
                width: 2,
                height: 1,
                pixels: vec![1, 2, 3, 255, 4, 5, 6, 255],
            })
        );
        assert_eq!(
            Message::read(&mut reader).unwrap(),
            Some(Message::Event(Event::Title {
                title: "Example".into()
            }))
        );
        assert_eq!(
            Message::read(&mut reader).unwrap(),
            Some(Message::Request(r#"{"agent":{}}"#.into()))
        );
        assert_eq!(Message::read(&mut reader).unwrap(), None);
    }

    #[test]
    fn design_canvas_messages_are_requests_for_leaf_to_answer() {
        let stream = message(b'J', br#"{"design":{"load":{"since":null}}}"#);
        assert_eq!(
            Message::read(&mut stream.as_slice()).unwrap(),
            Some(Message::Request(
                r#"{"design":{"load":{"since":null}}}"#.into()
            ))
        );
    }

    #[test]
    fn a_frame_whose_pixels_dont_match_its_size_is_refused() {
        let stream = frame(4, 4, &[0; 12]);
        assert!(Message::read(&mut stream.as_slice()).is_err());
    }

    #[test]
    fn an_event_from_a_newer_helper_is_skipped_and_the_next_one_read() {
        let mut stream = message(b'J', br#"{"something_new":{"x":1}}"#);
        stream.extend(message(b'J', br#"{"closed":{}}"#));
        assert_eq!(
            Message::read(&mut stream.as_slice()).unwrap(),
            Some(Message::Event(Event::Closed {}))
        );
    }

    #[test]
    fn input_is_one_tagged_json_object_each() {
        let json = |command: &Command| serde_json::to_string(command).unwrap();
        assert_eq!(
            json(&Command::Mouse {
                action: MouseAction::Down,
                button: Button::Left,
                x: 10,
                y: 20,
                mods: vec!["shift"],
            }),
            r#"{"op":"mouse","action":"down","button":"left","x":10,"y":20,"mods":["shift"]}"#
        );
        assert_eq!(
            json(&Command::Text { text: "hi".into() }),
            r#"{"op":"text","text":"hi"}"#
        );
    }

    #[test]
    fn typed_keys_reach_the_browser_with_cmd_for_super() {
        let key = |code, mods| KeyEvent::new(code, mods);
        assert_eq!(
            page_key(&key(KeyCode::Char('a'), KeyModifiers::SUPER)),
            Some(Command::Key {
                key: String::new(),
                text: "a".into(),
                mods: vec!["cmd"],
            })
        );
        assert_eq!(
            page_key(&key(KeyCode::BackTab, KeyModifiers::NONE)),
            Some(Command::Key {
                key: "tab".into(),
                text: String::new(),
                mods: vec!["shift"],
            })
        );
        assert_eq!(page_key(&key(KeyCode::F(13), KeyModifiers::NONE)), None);
    }

    #[test]
    fn keys_a_terminal_keeps_stand_in_for_the_browsers_cmd_shortcuts() {
        assert_eq!(
            shortcut(BrowserAction::SelectAll),
            Some(Command::Key {
                key: String::new(),
                text: "a".into(),
                mods: vec!["cmd"],
            })
        );
        assert_eq!(
            shortcut(BrowserAction::Point),
            Some(Command::Key {
                key: String::new(),
                text: "c".into(),
                mods: vec!["shift", "cmd"],
            })
        );
        assert_eq!(shortcut(BrowserAction::Quit), None);
    }

    fn filled(grid: Grid, fill: u8) -> Frame {
        let (width, height) = grid.pixels();
        Frame {
            width,
            height,
            pixels: vec![fill; (width * height * 4) as usize],
        }
    }

    /// Sets row `row` of `frame` to `value`.
    fn paint(frame: &mut Frame, grid: Grid, row: usize, value: u8) {
        let size = frame.width as usize * 4 * usize::from(grid.cell.1);
        frame.pixels[row * size..(row + 1) * size].fill(value);
    }

    fn rows_of(update: Update) -> (Vec<RowKey>, HashMap<RowKey, Encoded>) {
        match update {
            Update::Rows { rows, pictures } => (rows, pictures),
            Update::Whole(_) => panic!("expected rows"),
        }
    }

    #[test]
    fn a_scroll_sends_only_the_rows_that_come_into_view() {
        let grid = Grid {
            cols: 4,
            rows: 5,
            cell: (2, 3),
            generation: 0,
        };
        let mut frame = filled(grid, 0);
        for row in 0..5 {
            paint(&mut frame, grid, row, row as u8 + 1);
        }
        let mut cut = Rows::default();
        let (first, pictures) = rows_of(cut.update(grid, &frame).unwrap());
        assert_eq!(pictures.len(), 5);
        // Scrolled one row: rows 2 to 5 move up, a new row 6 comes in.
        let mut scrolled = filled(grid, 0);
        for row in 0..5 {
            paint(&mut scrolled, grid, row, row as u8 + 2);
        }
        let (rows, pictures) = rows_of(cut.update(grid, &scrolled).unwrap());
        assert_eq!(&rows[..4], &first[1..]);
        assert_eq!(pictures.keys().copied().collect::<Vec<_>>(), vec![rows[4]]);
        // Nothing changed: nothing to send.
        let (_, pictures) = rows_of(cut.update(grid, &scrolled).unwrap());
        assert!(pictures.is_empty());
    }

    #[test]
    fn rows_named_on_every_core_get_the_keys_one_core_gives_in_order() {
        let pixels: Vec<u8> = (0..37 * 16).map(|i| (i * 31 % 251) as u8).collect();
        let rows: Vec<&[u8]> = pixels
            .as_chunks::<16>()
            .0
            .iter()
            .map(|row| row.as_slice())
            .collect();
        let one: Vec<RowKey> = rows.iter().map(|row| row_key(row)).collect();
        assert_eq!(keys_of(&rows), one);
        assert!(keys_of(&[]).is_empty());
    }

    #[test]
    fn rows_that_look_alike_share_one_picture() {
        let grid = Grid {
            cols: 3,
            rows: 4,
            cell: (1, 2),
            generation: 0,
        };
        let mut cut = Rows::default();
        let (rows, pictures) = rows_of(cut.update(grid, &filled(grid, 9)).unwrap());
        assert_eq!(rows.len(), 4);
        assert_eq!(pictures.len(), 1);
    }

    #[test]
    fn a_frame_for_another_size_is_shown_whole_and_the_next_one_starts_over() {
        let grid = Grid {
            cols: 4,
            rows: 2,
            cell: (1, 1),
            generation: 0,
        };
        let mut cut = Rows::default();
        cut.update(grid, &filled(grid, 1));
        let odd = Frame {
            width: 3,
            height: 3,
            pixels: vec![0; 36],
        };
        assert!(matches!(cut.update(grid, &odd), Some(Update::Whole(_))));
        let (_, pictures) = rows_of(cut.update(grid, &filled(grid, 1)).unwrap());
        assert_eq!(pictures.len(), 1);
    }

    #[test]
    fn a_grid_back_at_an_earlier_size_sends_every_row_again() {
        let grid = Grid {
            cols: 4,
            rows: 2,
            cell: (1, 1),
            generation: 0,
        };
        let mut cut = Rows::default();
        cut.update(grid, &filled(grid, 1));
        let again = Grid {
            generation: 2,
            ..grid
        };
        let (_, pictures) = rows_of(cut.update(again, &filled(again, 1)).unwrap());
        assert_eq!(pictures.len(), 1);
    }

    #[test]
    fn a_pane_too_big_for_one_frame_is_drawn_smaller() {
        assert_eq!(reduction(2109, 1634), 1);
        let d = reduction(15360, 8640);
        assert!(d > 1);
        assert!(u64::from(15360 / d) * u64::from(8640 / d) * 4 + 8 <= MAX_MESSAGE as u64);
    }

    #[test]
    fn a_newer_update_keeps_the_pictures_an_unshown_one_brought_that_it_still_shows() {
        let picture = || Encoded::bgra(1, 1, &[0, 0, 0, 255]).unwrap();
        let mut waiting = Update::Rows {
            rows: vec![1, 2],
            pictures: HashMap::from([(1, picture()), (2, picture())]),
        };
        waiting.merge(Update::Rows {
            rows: vec![2, 3],
            pictures: HashMap::from([(3, picture())]),
        });
        let (rows, pictures) = rows_of(waiting);
        assert_eq!(rows, vec![2, 3]);
        assert!(pictures.contains_key(&2) && pictures.contains_key(&3));
        // Row 1 left the layout, so its picture is dropped.
        assert!(!pictures.contains_key(&1));
        let mut whole = Update::Whole(picture());
        whole.merge(Update::Rows {
            rows: vec![5],
            pictures: HashMap::from([(5, picture())]),
        });
        assert!(matches!(whole, Update::Rows { .. }));
    }

    #[test]
    fn pixel_mouse_counts_as_supported_only_when_the_terminal_knows_the_mode() {
        assert!(decrpm_supported(b"\x1b[?1016;2$y", b"1016"));
        assert!(decrpm_supported(b"\x1b[?1016;1$y", b"1016"));
        assert!(!decrpm_supported(b"\x1b[?1016;0$y", b"1016"));
        assert!(!decrpm_supported(b"\x1b[?1016;4$y", b"1016"));
        assert!(!decrpm_supported(b"", b"1016"));
    }
}
