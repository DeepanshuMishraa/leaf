//! `leaf browser` drawn by the terminal itself.
//!
//! The WebKit helper (src/browser/surface.swift) keeps the page in a window
//! off the Mac's screen and sends its pixels here; this view draws them into
//! the pane with Kitty graphics (`kitty`) and sends back the mouse, keys and
//! pastes the terminal reports. Because the pane itself holds the page, it
//! shows wherever the terminal does: in Rex on the Mac, on an iPhone or iPad
//! connected to the same session, or in any other terminal with Kitty
//! graphics. Nothing floats over the terminal, so nothing can drift away
//! from it or disappear when spaces change.
//!
//! The top row is the browser's own bar: back, forward, reload, point and
//! the address, or the address being typed, or a question about elements
//! picked in the page (`browser::Ask`). `<select>` menus are listed in the
//! pane, since the helper can't show native menus.

use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::process::{ChildStdin, Command as Process, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, KeyboardEnhancementFlags,
    MouseButton, MouseEvent, MouseEventKind, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate, SetTitle};
use crossterm::{execute, queue};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui_image::picker::{Picker, ProtocolType};
use serde::{Deserialize, Serialize};

use crate::browser::Ask;
use crate::browserkeys::BrowserAction;
use crate::keymap::Keymap;
use crate::kitty::{self, Encoded, Kitty};

/// The largest message the helper may send: a frame for a 6K pane.
const MAX_MESSAGE: usize = 8 + 6144 * 3456 * 4;
/// How long a notice stays in the bar.
const NOTICE_FOR: Duration = Duration::from_secs(6);
/// How often the loop looks for input and frames.
const POLL: Duration = Duration::from_millis(8);

#[derive(Debug, thiserror::Error)]
pub enum ViewFailed {
    #[error("this terminal doesn't show Kitty graphics")]
    NoGraphics,
    #[error("couldn't start the browser at {path} ({error})")]
    Start { path: String, error: io::Error },
    #[error("the terminal stopped responding ({0})")]
    Terminal(#[from] io::Error),
    #[error("the browser's page process stopped ({0}). Run `leaf browser` again to reopen it")]
    HelperStopped(String),
}

// MARK: The helper's protocol

/// A request for the helper, one JSON line on its stdin.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Command {
    /// The pane's size in pixels, and device pixels per CSS pixel.
    Resize {
        width: u32,
        height: u32,
        scale: u32,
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
    Text {
        text: String,
    },
    Navigate {
        address: String,
    },
    Back,
    Forward,
    Reload,
    Stop,
    Zoom {
        step: i8,
    },
    Point,
    Unpoint,
    /// `None` leaves the menu as it was.
    Choose {
        index: Option<usize>,
    },
    Copy,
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

/// What the page is showing, as the helper last said.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
struct PageState {
    url: String,
    title: String,
    loading: bool,
    progress: f64,
    back: bool,
    forward: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Choice {
    label: String,
    #[serde(default)]
    disabled: bool,
}

/// An event from the helper.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Event {
    State(PageState),
    Notice {
        text: String,
    },
    Pointing {
        on: bool,
    },
    Pick {
        element: String,
        #[serde(default)]
        comment: String,
        label: String,
        url: String,
        title: String,
    },
    Choose {
        options: Vec<Choice>,
        selected: i64,
    },
    Copied {
        text: String,
    },
}

/// One message from the helper's stdout.
#[derive(Debug, PartialEq)]
enum Message {
    Event(Event),
    Frame {
        width: u32,
        height: u32,
        pixels: Vec<u8>,
    },
    /// An event this leaf doesn't know, from a newer helper; it's skipped.
    Unknown,
}

impl Message {
    /// Reads one message: a kind byte, a little-endian u32 length, the body.
    /// `None` at the end of the stream.
    fn read(from: &mut impl Read) -> io::Result<Option<Message>> {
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
        let mut body = vec![0; length];
        from.read_exact(&mut body)?;
        Message::decode(header[0], body).map(Some)
    }

    fn decode(kind: u8, body: Vec<u8>) -> io::Result<Message> {
        let invalid = |why: String| io::Error::new(io::ErrorKind::InvalidData, why);
        match kind {
            b'J' => Ok(serde_json::from_slice(&body).map_or(Message::Unknown, Message::Event)),
            b'F' => {
                if body.len() < 8 {
                    return Err(invalid(format!("a frame of {} bytes", body.len())));
                }
                let width = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
                let height = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
                let expected = width as usize * height as usize * 4;
                if body.len() - 8 != expected {
                    return Err(invalid(format!(
                        "a {width}×{height} frame with {} bytes of pixels, not {expected}",
                        body.len() - 8
                    )));
                }
                let mut pixels = body;
                pixels.drain(..8);
                Ok(Message::Frame {
                    width,
                    height,
                    pixels,
                })
            }
            other => Err(invalid(format!("a message of unknown kind {other}"))),
        }
    }
}

/// What reaches the loop from other threads.
enum Incoming {
    Event(Event),
    /// A new frame is in the slot.
    Frame,
    /// The helper closed its output, with why when known.
    Gone(String),
    /// A question went to the agent (its name) or didn't (why).
    Delivered(Result<String, String>),
}

/// Reads the helper's messages on a thread of its own. Frames are encoded
/// there too, so compressing one never holds up input, and only the newest
/// waits in `slot`: a slow terminal skips frames rather than falling behind.
fn read_helper(
    from: impl Read + Send + 'static,
    to: Sender<Incoming>,
    slot: Arc<Mutex<Option<Encoded>>>,
) {
    std::thread::spawn(move || {
        let mut from = BufReader::with_capacity(1 << 20, from);
        loop {
            let incoming = match Message::read(&mut from) {
                Ok(Some(Message::Event(event))) => Incoming::Event(event),
                Ok(Some(Message::Frame {
                    width,
                    height,
                    pixels,
                })) => {
                    let Some(encoded) = Encoded::opaque(width, height, &pixels) else {
                        continue;
                    };
                    if let Ok(mut slot) = slot.lock() {
                        *slot = Some(encoded);
                    }
                    Incoming::Frame
                }
                Ok(Some(Message::Unknown)) => continue,
                Ok(None) => Incoming::Gone("it closed its output".into()),
                Err(error) => Incoming::Gone(error.to_string()),
            };
            let gone = matches!(incoming, Incoming::Gone(_));
            if to.send(incoming).is_err() || gone {
                break;
            }
        }
    });
}

// MARK: Typing in the bar

/// A line of text being typed, with a cursor counted in characters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct LineEdit {
    text: String,
    cursor: usize,
}

impl LineEdit {
    fn new(text: &str) -> LineEdit {
        LineEdit {
            text: text.to_owned(),
            cursor: text.chars().count(),
        }
    }

    fn byte(&self, at: usize) -> usize {
        self.text
            .char_indices()
            .nth(at)
            .map_or(self.text.len(), |(i, _)| i)
    }

    fn len(&self) -> usize {
        self.text.chars().count()
    }

    fn insert(&mut self, text: &str) {
        // One line: a pasted newline would submit nothing useful.
        let text: String = text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let at = self.byte(self.cursor);
        self.text.insert_str(at, &text);
        self.cursor += text.chars().count();
    }

    fn remove(&mut self, from: usize, to: usize) {
        let (start, end) = (self.byte(from), self.byte(to));
        self.text.replace_range(start..end, "");
        self.cursor = from;
    }

    /// The start of the word before the cursor, as Ctrl-W finds it.
    fn word_start(&self) -> usize {
        let chars: Vec<char> = self.text.chars().take(self.cursor).collect();
        let mut at = chars.len();
        while at > 0 && chars[at - 1].is_whitespace() {
            at -= 1;
        }
        while at > 0 && !chars[at - 1].is_whitespace() && chars[at - 1] != '/' {
            at -= 1;
        }
        if at == chars.len() && at > 0 {
            at -= 1;
        }
        at
    }

    /// Edits for a key; false when the key isn't an edit.
    fn key(&mut self, key: &KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('u') if ctrl => self.remove(0, self.cursor),
            KeyCode::Char('k') if ctrl => self.remove(self.cursor, self.len()),
            KeyCode::Char('w') if ctrl => self.remove(self.word_start(), self.cursor),
            KeyCode::Backspace if alt || ctrl => self.remove(self.word_start(), self.cursor),
            KeyCode::Char('a') if ctrl => self.cursor = 0,
            KeyCode::Char('e') if ctrl => self.cursor = self.len(),
            KeyCode::Char(c) if !ctrl && !alt => self.insert(&c.to_string()),
            KeyCode::Backspace if self.cursor > 0 => self.remove(self.cursor - 1, self.cursor),
            KeyCode::Delete if self.cursor < self.len() => {
                self.remove(self.cursor, self.cursor + 1)
            }
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.len()),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.len(),
            KeyCode::Backspace | KeyCode::Delete => {}
            _ => return false,
        }
        true
    }

    /// The part that fits in `width` cells with the cursor in view, and the
    /// cursor's column within it.
    fn view(&self, width: usize) -> (String, usize) {
        let width = width.max(1);
        let start = (self.cursor + 1).saturating_sub(width);
        let shown: String = self.text.chars().skip(start).take(width).collect();
        (shown, self.cursor - start)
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

/// The key the page gets for a key typed in the terminal.
fn page_key(key: &KeyEvent) -> Option<Command> {
    let mut modifiers = key.modifiers;
    let (name, text) = match key.code {
        KeyCode::Char(c) => (String::new(), c.to_string()),
        KeyCode::Enter => ("enter".into(), String::new()),
        KeyCode::Tab => ("tab".into(), String::new()),
        KeyCode::BackTab => {
            modifiers |= KeyModifiers::SHIFT;
            ("tab".into(), String::new())
        }
        KeyCode::Backspace => ("backspace".into(), String::new()),
        KeyCode::Esc => ("esc".into(), String::new()),
        KeyCode::Left => ("left".into(), String::new()),
        KeyCode::Right => ("right".into(), String::new()),
        KeyCode::Up => ("up".into(), String::new()),
        KeyCode::Down => ("down".into(), String::new()),
        KeyCode::Home => ("home".into(), String::new()),
        KeyCode::End => ("end".into(), String::new()),
        KeyCode::PageUp => ("pageup".into(), String::new()),
        KeyCode::PageDown => ("pagedown".into(), String::new()),
        KeyCode::Delete => ("delete".into(), String::new()),
        KeyCode::Insert => ("insert".into(), String::new()),
        KeyCode::F(n @ 1..=12) => (format!("f{n}"), String::new()),
        _ => return None,
    };
    Some(Command::Key {
        key: name,
        text,
        mods: mods(modifiers),
    })
}

// MARK: The bar

/// What a click in the bar lands on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BarHit {
    Back,
    Forward,
    Reload,
    Point,
    Address,
}

/// Each button is three cells wide, the address takes the rest.
const BUTTONS: [BarHit; 4] = [BarHit::Back, BarHit::Forward, BarHit::Reload, BarHit::Point];
const BUTTON_WIDTH: u16 = 3;

fn bar_hit(column: u16) -> BarHit {
    BUTTONS
        .get(usize::from(column / BUTTON_WIDTH))
        .copied()
        .unwrap_or(BarHit::Address)
}

/// An address as the bar shows it: no scheme, no trailing slash.
fn short_address(url: &str) -> &str {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    match rest.strip_suffix('/') {
        Some(trimmed) if !trimmed.contains('/') => trimmed,
        _ => rest,
    }
}

/// An element picked in the page.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Pick {
    label: String,
    element: String,
}

#[derive(Debug, Clone, PartialEq)]
enum Mode {
    Browse,
    Address(LineEdit),
    Ask {
        picks: Vec<Pick>,
        url: String,
        title: String,
        question: LineEdit,
        sending: bool,
    },
    Choose {
        options: Vec<Choice>,
        cursor: usize,
        top: usize,
    },
}

// MARK: The view

struct App {
    helper: ChildStdin,
    keys: Keymap<BrowserAction>,
    page: PageState,
    mode: Mode,
    notice: Option<(String, Instant)>,
    pointing: bool,
    agent: Option<String>,
    /// Columns and rows of the terminal, and the pixels of one cell.
    size: (u16, u16),
    cell: (u16, u16),
    /// The button held since a press in the page, so its release goes there too.
    pressed: Option<MouseButton>,
    kitty: Kitty,
    shown: Option<kitty::Image>,
    layer: i32,
    title: String,
    /// Text to put on the clipboard with OSC 52 after the next draw.
    copy: Option<String>,
    sender: Sender<Incoming>,
    quit: bool,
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

    fn say(&mut self, text: impl Into<String>) {
        self.notice = Some((text.into(), Instant::now()));
    }

    fn page_area(&self) -> Rect {
        let (cols, rows) = self.size;
        Rect::new(0, 1, cols, rows.saturating_sub(1))
    }

    /// Device pixels per CSS pixel. A cell over 24 pixels tall comes from a
    /// Retina screen; terminals report device pixels.
    fn scale(&self) -> u32 {
        if self.cell.1 >= 24 { 2 } else { 1 }
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        self.size = (cols, rows);
        if let Ok(window) = crossterm::terminal::window_size()
            && window.width > 0
            && window.height > 0
            && window.columns > 0
            && window.rows > 0
        {
            self.cell = (window.width / window.columns, window.height / window.rows);
        }
        let area = self.page_area();
        let command = Command::Resize {
            width: u32::from(area.width) * u32::from(self.cell.0),
            height: u32::from(area.height) * u32::from(self.cell.1),
            scale: self.scale(),
        };
        self.send(&command);
    }

    fn act(&mut self, action: BrowserAction) {
        match action {
            BrowserAction::Quit => self.quit = true,
            BrowserAction::Address => self.mode = Mode::Address(LineEdit::new(&self.page.url)),
            BrowserAction::Back => self.send(&Command::Back),
            BrowserAction::Forward => self.send(&Command::Forward),
            BrowserAction::Reload if self.page.loading => self.send(&Command::Stop),
            BrowserAction::Reload => self.send(&Command::Reload),
            BrowserAction::Point => {
                self.agent = crate::agent::current();
                self.send(&Command::Point);
            }
            BrowserAction::Copy => self.send(&Command::Copy),
            BrowserAction::ZoomIn => self.send(&Command::Zoom { step: 1 }),
            BrowserAction::ZoomOut => self.send(&Command::Zoom { step: -1 }),
            BrowserAction::ZoomReset => self.send(&Command::Zoom { step: 0 }),
        }
    }

    fn key(&mut self, key: KeyEvent) {
        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            return;
        }
        let action = self.keys.actions(&key).first().copied();
        match &mut self.mode {
            Mode::Browse => {
                if let Some(action) = action {
                    self.act(action);
                } else if let Some(command) = page_key(&key) {
                    self.send(&command);
                }
            }
            Mode::Address(line) => match key.code {
                KeyCode::Enter => {
                    let address = line.text.trim().to_owned();
                    self.mode = Mode::Browse;
                    if !address.is_empty() {
                        self.send(&Command::Navigate { address });
                    }
                }
                KeyCode::Esc => self.mode = Mode::Browse,
                _ if line.key(&key) => {}
                _ => {
                    if action == Some(BrowserAction::Quit) {
                        self.quit = true;
                    }
                }
            },
            Mode::Ask {
                question, sending, ..
            } => match key.code {
                KeyCode::Enter if !*sending => self.deliver(),
                KeyCode::Esc => {
                    self.mode = Mode::Browse;
                    self.send(&Command::Unpoint);
                }
                _ if question.key(&key) => {}
                _ => match action {
                    Some(BrowserAction::Quit) => self.quit = true,
                    Some(BrowserAction::Point) => self.act(BrowserAction::Point),
                    _ => {}
                },
            },
            Mode::Choose {
                options,
                cursor,
                top,
            } => {
                let last = options.len().saturating_sub(1);
                let page = usize::from(self.size.1.saturating_sub(3)).max(1);
                match key.code {
                    KeyCode::Up | KeyCode::Char('k') => *cursor = cursor.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => *cursor = (*cursor + 1).min(last),
                    KeyCode::PageUp => *cursor = cursor.saturating_sub(page),
                    KeyCode::PageDown => *cursor = (*cursor + page).min(last),
                    KeyCode::Home => *cursor = 0,
                    KeyCode::End => *cursor = last,
                    KeyCode::Enter => {
                        let index = *cursor;
                        self.choose(Some(index));
                        return;
                    }
                    KeyCode::Esc => {
                        self.choose(None);
                        return;
                    }
                    _ => {
                        if action == Some(BrowserAction::Quit) {
                            self.quit = true;
                        }
                        return;
                    }
                }
                *top = keep_in_view(*cursor, *top, page);
            }
        }
    }

    fn choose(&mut self, index: Option<usize>) {
        if let (Mode::Choose { options, .. }, Some(at)) = (&self.mode, index)
            && options.get(at).is_some_and(|choice| choice.disabled)
        {
            return;
        }
        self.mode = Mode::Browse;
        self.send(&Command::Choose { index });
    }

    fn paste(&mut self, text: String) {
        match &mut self.mode {
            Mode::Address(line) => line.insert(&text),
            Mode::Ask { question, .. } => question.insert(&text),
            Mode::Choose { .. } => {}
            Mode::Browse => self.send(&Command::Text { text }),
        }
    }

    /// The pixel a mouse report points at, in the whole pane.
    fn pixel(&self, event: &MouseEvent) -> (u32, u32) {
        // Terminals report cells. SGR-Pixels (mode 1016) would be finer, but
        // Rex counts its pixels from 0, which crossterm can't read.
        let (w, h) = (u32::from(self.cell.0), u32::from(self.cell.1));
        (
            u32::from(event.column) * w + w / 2,
            u32::from(event.row) * h + h / 2,
        )
    }

    fn mouse(&mut self, event: MouseEvent) {
        let (px, py) = self.pixel(&event);
        let (w, h) = (u32::from(self.cell.0.max(1)), u32::from(self.cell.1.max(1)));
        let column = u16::try_from(px / w).unwrap_or(u16::MAX);
        let row = u16::try_from(py / h).unwrap_or(u16::MAX);
        if let Mode::Choose { .. } = self.mode {
            self.mouse_in_list(event.kind, row);
            return;
        }
        let in_bar = row == 0;
        let x = px;
        let y = py.saturating_sub(h);
        let held = mods(event.modifiers);
        let step = 3 * h as i32;
        let command = match event.kind {
            MouseEventKind::Down(MouseButton::Left) if in_bar => {
                self.click_bar(column);
                return;
            }
            MouseEventKind::Down(_) | MouseEventKind::Moved if in_bar => return,
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown if in_bar => return,
            MouseEventKind::Down(button) => {
                self.pressed = Some(button);
                if let Mode::Address(_) = self.mode {
                    self.mode = Mode::Browse;
                }
                Command::Mouse {
                    action: MouseAction::Down,
                    button: button.into(),
                    x,
                    y,
                    mods: held,
                }
            }
            MouseEventKind::Up(button) => {
                if self.pressed.take().is_none() {
                    return;
                }
                Command::Mouse {
                    action: MouseAction::Up,
                    button: button.into(),
                    x,
                    y,
                    mods: held,
                }
            }
            MouseEventKind::Drag(button) => Command::Mouse {
                action: MouseAction::Drag,
                button: button.into(),
                x,
                y,
                mods: held,
            },
            MouseEventKind::Moved => Command::Mouse {
                action: MouseAction::Move,
                button: Button::Left,
                x,
                y,
                mods: held,
            },
            MouseEventKind::ScrollDown => scroll(x, y, 0, step, held),
            MouseEventKind::ScrollUp => scroll(x, y, 0, -step, held),
            MouseEventKind::ScrollRight => scroll(x, y, step, 0, held),
            MouseEventKind::ScrollLeft => scroll(x, y, -step, 0, held),
        };
        self.send(&command);
    }

    fn mouse_in_list(&mut self, kind: MouseEventKind, row: u16) {
        let Mode::Choose {
            options,
            cursor,
            top,
        } = &mut self.mode
        else {
            return;
        };
        let page = usize::from(self.size.1.saturating_sub(3)).max(1);
        let last = options.len().saturating_sub(1);
        match kind {
            MouseEventKind::ScrollDown => *cursor = (*cursor + 3).min(last),
            MouseEventKind::ScrollUp => *cursor = cursor.saturating_sub(3),
            MouseEventKind::Moved => {
                // Rows start under the bar and the list's own heading.
                if let Some(at) = usize::from(row).checked_sub(2).map(|r| r + *top)
                    && at <= last
                {
                    *cursor = at;
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let at = usize::from(row).checked_sub(2).map(|r| r + *top);
                match at {
                    Some(at) if at <= last => self.choose(Some(at)),
                    _ => self.choose(None),
                }
                return;
            }
            _ => {}
        }
        *top = keep_in_view(*cursor, *top, page);
    }

    fn click_bar(&mut self, column: u16) {
        match bar_hit(column) {
            BarHit::Back => self.act(BrowserAction::Back),
            BarHit::Forward => self.act(BrowserAction::Forward),
            BarHit::Reload => self.act(BrowserAction::Reload),
            BarHit::Point => self.act(BrowserAction::Point),
            BarHit::Address => {
                if let Mode::Browse = self.mode {
                    self.act(BrowserAction::Address);
                }
            }
        }
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::State(state) => self.page = state,
            Event::Notice { text } => self.say(text),
            Event::Pointing { on } => self.pointing = on,
            Event::Pick {
                element,
                comment,
                label,
                url,
                title,
            } => {
                let pick = Pick { label, element };
                match &mut self.mode {
                    Mode::Ask {
                        picks,
                        sending: false,
                        ..
                    } => picks.push(pick),
                    _ => {
                        self.agent = crate::agent::current();
                        self.mode = Mode::Ask {
                            picks: vec![pick],
                            url,
                            title,
                            question: LineEdit::new(comment.trim()),
                            sending: false,
                        };
                    }
                }
            }
            Event::Choose { options, selected } => {
                if options.is_empty() {
                    return;
                }
                let cursor = usize::try_from(selected)
                    .unwrap_or(0)
                    .min(options.len() - 1);
                let page = usize::from(self.size.1.saturating_sub(3)).max(1);
                self.mode = Mode::Choose {
                    top: keep_in_view(cursor, 0, page),
                    options,
                    cursor,
                };
            }
            Event::Copied { text } if text.is_empty() => {
                self.say("Nothing is selected on the page. Select some text first.");
            }
            Event::Copied { text } => {
                self.say(format!("Copied {} characters.", text.chars().count()));
                self.copy = Some(text);
            }
        }
    }

    /// Sends the question to the agent on a thread, since finding the agent
    /// can take a moment; the answer arrives as `Incoming::Delivered`.
    fn deliver(&mut self) {
        let Mode::Ask {
            picks,
            url,
            title,
            question,
            sending,
        } = &mut self.mode
        else {
            return;
        };
        let ask = Ask {
            question: question.text.clone(),
            url: url.clone(),
            title: title.clone(),
            elements: picks.iter().map(|pick| pick.element.clone()).collect(),
        };
        *sending = true;
        let to = self.sender.clone();
        std::thread::spawn(move || {
            let result = crate::agent::deliver(&ask.prompt())
                .map(|agent| agent.command)
                .map_err(|error| error.to_string());
            let _ = to.send(Incoming::Delivered(result));
        });
        self.send(&Command::Unpoint);
    }

    fn delivered(&mut self, result: Result<String, String>) {
        match result {
            Ok(agent) => {
                self.mode = Mode::Browse;
                self.say(format!(
                    "Sent to {agent}. Its answer is in the {agent} pane."
                ));
            }
            Err(error) => {
                if let Mode::Ask { sending, .. } = &mut self.mode {
                    *sending = false;
                }
                self.say(format!(
                    "{error} The question is still here; press enter to try again."
                ));
            }
        }
    }

    fn take_frame(&mut self, slot: &Mutex<Option<Encoded>>) -> bool {
        let Some(encoded) = slot.lock().ok().and_then(|mut slot| slot.take()) else {
            return false;
        };
        let area = self.page_area();
        if area.is_empty() {
            return false;
        }
        // The old frame stays beneath until the new one shows, so the page
        // never blinks while the terminal takes it in.
        if let Some(old) = self.shown.take() {
            self.kitty.retire(old);
        }
        self.layer = self.layer.saturating_add(1);
        self.shown = Some(
            self.kitty
                .upload_encoded(&encoded, area.width, area.height, self.layer),
        );
        true
    }

    fn flush_pixels(&mut self) -> io::Result<()> {
        let wanted: Vec<(kitty::Image, Rect)> = match (&self.mode, self.shown) {
            (Mode::Choose { .. }, _) | (_, None) => Vec::new(),
            (_, Some(image)) => vec![(image, self.page_area())],
        };
        self.kitty.flush(&mut io::stdout(), &wanted)
    }

    fn draw(&self, f: &mut Frame) {
        let area = f.area();
        if area.height == 0 {
            return;
        }
        let bar = Rect::new(0, 0, area.width, 1);
        let dim = Style::new().fg(Color::DarkGray);
        let width = usize::from(area.width);
        match &self.mode {
            Mode::Address(line) => {
                let label = " Go to ";
                let used = label.chars().count() + 1;
                let (shown, cursor) = line.view(width.saturating_sub(used));
                f.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(label, Style::new().add_modifier(Modifier::REVERSED)),
                        Span::raw(" "),
                        Span::raw(shown),
                    ])),
                    bar,
                );
                f.set_cursor_position(Position::new((used + cursor) as u16, 0));
            }
            Mode::Ask {
                picks,
                question,
                sending,
                ..
            } => {
                let agent = self.agent.as_deref().unwrap_or("your agent");
                let what = match picks.as_slice() {
                    [one] => one.label.clone(),
                    [first, rest @ ..] => format!("{} and {} more", first.label, rest.len()),
                    [] => "the page".into(),
                };
                let label = if *sending {
                    format!(" Sending to {agent}… ")
                } else {
                    format!(" Ask {agent} about {what} ")
                };
                let used = label.chars().count() + 1;
                let (shown, cursor) = question.view(width.saturating_sub(used));
                f.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(
                            label,
                            Style::new()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::REVERSED),
                        ),
                        Span::raw(" "),
                        Span::raw(shown),
                    ])),
                    bar,
                );
                if !*sending {
                    f.set_cursor_position(Position::new((used + cursor) as u16, 0));
                }
            }
            Mode::Browse | Mode::Choose { .. } => {
                let button = |on: bool| if on { Style::new() } else { dim };
                let mut spans = vec![
                    Span::styled(" ‹ ", button(self.page.back)),
                    Span::styled(" › ", button(self.page.forward)),
                    Span::raw(if self.page.loading { " × " } else { " ↻ " }),
                    Span::styled(
                        " ◎ ",
                        if self.pointing {
                            Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)
                        } else {
                            Style::new()
                        },
                    ),
                    Span::raw(" "),
                ];
                let room = width.saturating_sub(13);
                match &self.notice {
                    Some((text, _)) => {
                        spans.push(Span::styled(
                            cut(text, room),
                            Style::new().fg(Color::Yellow),
                        ));
                    }
                    None => spans.extend(self.address_spans(room)),
                }
                f.render_widget(Paragraph::new(Line::from(spans)), bar);
            }
        }
        if let Mode::Choose {
            options,
            cursor,
            top,
        } = &self.mode
        {
            self.draw_choices(f, options, *cursor, *top);
        }
    }

    /// The address, then the title, dimmed. While loading, the part of the
    /// address loaded so far is underlined.
    fn address_spans(&self, room: usize) -> Vec<Span<'static>> {
        if self.page.url.is_empty() {
            let hint = format!(
                "New page · {} to type an address",
                self.keys.first(BrowserAction::Address)
            );
            return vec![Span::styled(
                cut(&hint, room),
                Style::new().fg(Color::DarkGray),
            )];
        }
        let address = cut(short_address(&self.page.url), room);
        let mut spans = Vec::new();
        if self.page.loading {
            let done =
                ((address.chars().count() as f64) * self.page.progress.clamp(0.0, 1.0)) as usize;
            let (loaded, rest): (String, String) = (
                address.chars().take(done).collect(),
                address.chars().skip(done).collect(),
            );
            spans.push(Span::styled(
                loaded,
                Style::new().add_modifier(Modifier::UNDERLINED),
            ));
            spans.push(Span::raw(rest));
        } else {
            spans.push(Span::raw(address.clone()));
        }
        let left = room.saturating_sub(address.chars().count() + 3);
        let title = self.page.title.trim();
        if left > 3 && !title.is_empty() {
            spans.push(Span::styled(
                format!(" · {}", cut(title, left)),
                Style::new().fg(Color::DarkGray),
            ));
        }
        spans
    }

    fn draw_choices(&self, f: &mut Frame, options: &[Choice], cursor: usize, top: usize) {
        let area = self.page_area();
        if area.height < 2 {
            return;
        }
        let heading = Rect::new(area.x, area.y, area.width, 1);
        f.render_widget(
            Paragraph::new(Span::styled(
                " Choose an option · enter picks it · esc keeps the current one",
                Style::new().fg(Color::DarkGray),
            )),
            heading,
        );
        let rows = usize::from(area.height - 1);
        for (n, (index, choice)) in options.iter().enumerate().skip(top).take(rows).enumerate() {
            let mut style = Style::new();
            if choice.disabled {
                style = style.fg(Color::DarkGray);
            }
            if index == cursor {
                style = style.add_modifier(Modifier::REVERSED);
            }
            let row = Rect::new(area.x, area.y + 1 + n as u16, area.width, 1);
            f.render_widget(
                Paragraph::new(Span::styled(
                    format!(
                        "  {}",
                        cut(&choice.label, usize::from(area.width).saturating_sub(3))
                    ),
                    style,
                )),
                row,
            );
        }
    }
}

fn scroll(x: u32, y: u32, dx: i32, dy: i32, mods: Vec<&'static str>) -> Command {
    Command::Scroll { x, y, dx, dy, mods }
}

/// The first row to show so `cursor` stays among `rows` rows.
fn keep_in_view(cursor: usize, top: usize, rows: usize) -> usize {
    if cursor < top {
        cursor
    } else if cursor >= top + rows {
        cursor + 1 - rows
    } else {
        top
    }
}

/// `text` cut to `limit` characters, marked with … when cut.
fn cut(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(limit.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Opens the page (or the start page) in this terminal until the person
/// closes it. `executable` is the unpacked WebKit helper.
pub fn run(
    executable: &Path,
    url: Option<&str>,
    keys: Keymap<BrowserAction>,
) -> Result<(), ViewFailed> {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(
            io::stdout(),
            DisableMouseCapture,
            DisableBracketedPaste,
            PopKeyboardEnhancementFlags
        );
        previous(info);
    }));
    let mut terminal = ratatui::init();
    let picker = Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks());
    if picker.protocol_type() != ProtocolType::Kitty || picker.tmux_detected() {
        ratatui::restore();
        return Err(ViewFailed::NoGraphics);
    }
    let enhanced = crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false);
    let mut command = Process::new(executable);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env("LEAF_BROWSER_SURFACE", "terminal")
        .env(
            "LEAF_AGENT",
            crate::agent::default_agent().unwrap_or_default(),
        );
    if let Some(url) = url {
        command.env("LEAF_BROWSER_URL", url);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            ratatui::restore();
            return Err(ViewFailed::Start {
                path: executable.display().to_string(),
                error,
            });
        }
    };
    let (Some(to_helper), Some(from_helper)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        ratatui::restore();
        return Err(ViewFailed::Start {
            path: executable.display().to_string(),
            error: io::Error::other("its input and output weren't connected"),
        });
    };
    let (sender, receiver) = mpsc::channel();
    let slot = Arc::new(Mutex::new(None));
    read_helper(from_helper, sender.clone(), Arc::clone(&slot));
    let font = picker.font_size();
    let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
    let mut app = App {
        helper: to_helper,
        keys,
        page: PageState::default(),
        mode: Mode::Browse,
        notice: None,
        pointing: false,
        agent: crate::agent::current(),
        size: (cols, rows),
        cell: (font.width.max(1), font.height.max(1)),
        pressed: None,
        kitty: Kitty::default(),
        shown: None,
        layer: 0,
        title: String::new(),
        copy: None,
        sender,
        quit: false,
    };
    let setup = execute!(
        io::stdout(),
        EnableMouseCapture,
        EnableBracketedPaste,
        SetTitle("leaf browser")
    )
    .and_then(|()| {
        if enhanced {
            execute!(
                io::stdout(),
                PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
            )?;
        }
        Ok(())
    });
    app.resize(cols, rows);
    let result = setup
        .map_err(ViewFailed::from)
        .and_then(|()| event_loop(&mut app, &mut terminal, &receiver, &slot));
    let _ = app.kitty.flush(&mut io::stdout(), &[]);
    if enhanced {
        let _ = execute!(io::stdout(), PopKeyboardEnhancementFlags);
    }
    let _ = execute!(io::stdout(), DisableMouseCapture, DisableBracketedPaste);
    ratatui::restore();
    drop(app);
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn event_loop(
    app: &mut App,
    terminal: &mut ratatui::DefaultTerminal,
    receiver: &Receiver<Incoming>,
    slot: &Mutex<Option<Encoded>>,
) -> Result<(), ViewFailed> {
    let mut dirty = true;
    while !app.quit {
        if event::poll(POLL)? {
            // Everything already waiting is taken before drawing, so a burst
            // of mouse moves costs one frame.
            loop {
                match event::read()? {
                    TermEvent::Key(key) => app.key(key),
                    TermEvent::Mouse(mouse) => app.mouse(mouse),
                    TermEvent::Paste(text) => app.paste(text),
                    TermEvent::Resize(cols, rows) => {
                        app.resize(cols, rows);
                        terminal
                            .autoresize()
                            .map_err(|e| io::Error::other(e.to_string()))?;
                    }
                    TermEvent::FocusGained | TermEvent::FocusLost => {}
                }
                dirty = true;
                if !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }
        while let Ok(incoming) = receiver.try_recv() {
            match incoming {
                Incoming::Event(event) => app.event(event),
                Incoming::Frame => {}
                Incoming::Gone(why) => return Err(ViewFailed::HelperStopped(why)),
                Incoming::Delivered(result) => app.delivered(result),
            }
            dirty = true;
        }
        dirty |= app.take_frame(slot);
        if app
            .notice
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() >= NOTICE_FOR)
        {
            app.notice = None;
            dirty = true;
        }
        let title = match app.page.title.trim() {
            "" => "leaf browser".to_owned(),
            title => title.to_owned(),
        };
        if title != app.title {
            queue!(io::stdout(), SetTitle(&title))?;
            app.title = title;
        }
        if dirty {
            dirty = false;
            // One synchronized update covers the bar and the page, so the
            // terminal never shows half of a change.
            queue!(io::stdout(), BeginSynchronizedUpdate)?;
            let drawn = terminal
                .draw(|f| app.draw(f))
                .map(drop)
                .and_then(|()| app.flush_pixels());
            let ended = execute!(io::stdout(), EndSynchronizedUpdate);
            drawn.and(ended)?;
        } else {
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

    fn frame_bytes(kind: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![kind];
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn frames_and_events_are_read_in_order_and_the_stream_ends_cleanly() {
        let mut body = Vec::new();
        body.extend_from_slice(&2u32.to_le_bytes());
        body.extend_from_slice(&1u32.to_le_bytes());
        body.extend_from_slice(&[1, 2, 3, 255, 4, 5, 6, 255]);
        let mut stream = frame_bytes(b'F', &body);
        stream.extend(frame_bytes(
            b'J',
            br#"{"event":"state","url":"https://example.com/","title":"Example","loading":false,"progress":1,"back":true,"forward":false,"zoom":1}"#,
        ));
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
            Some(Message::Event(Event::State(PageState {
                url: "https://example.com/".into(),
                title: "Example".into(),
                loading: false,
                progress: 1.0,
                back: true,
                forward: false,
            })))
        );
        assert_eq!(Message::read(&mut reader).unwrap(), None);
    }

    #[test]
    fn a_frame_whose_pixels_dont_match_its_size_is_refused() {
        let mut body = Vec::new();
        body.extend_from_slice(&4u32.to_le_bytes());
        body.extend_from_slice(&4u32.to_le_bytes());
        body.extend_from_slice(&[0; 12]);
        let stream = frame_bytes(b'F', &body);
        assert!(Message::read(&mut stream.as_slice()).is_err());
    }

    #[test]
    fn an_event_from_a_newer_helper_is_skipped_not_fatal() {
        let stream = frame_bytes(b'J', br#"{"event":"something_new","x":1}"#);
        assert_eq!(
            Message::read(&mut stream.as_slice()).unwrap(),
            Some(Message::Unknown)
        );
    }

    #[test]
    fn commands_are_one_tagged_json_object_each() {
        let json = |command: &Command| serde_json::to_string(command).unwrap();
        assert_eq!(json(&Command::Back), r#"{"op":"back"}"#);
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
            json(&Command::Choose { index: None }),
            r#"{"op":"choose","index":null}"#
        );
    }

    #[test]
    fn typed_characters_reach_the_page_as_text_and_named_keys_by_name() {
        let key = |code, mods| KeyEvent::new(code, mods);
        assert_eq!(
            page_key(&key(KeyCode::Char('A'), KeyModifiers::SHIFT)),
            Some(Command::Key {
                key: String::new(),
                text: "A".into(),
                mods: vec!["shift"],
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
        assert_eq!(
            page_key(&key(KeyCode::F(5), KeyModifiers::CONTROL)),
            Some(Command::Key {
                key: "f5".into(),
                text: String::new(),
                mods: vec!["ctrl"],
            })
        );
        assert_eq!(page_key(&key(KeyCode::F(13), KeyModifiers::NONE)), None);
    }

    #[test]
    fn the_bar_has_four_buttons_then_the_address() {
        assert_eq!(bar_hit(0), BarHit::Back);
        assert_eq!(bar_hit(4), BarHit::Forward);
        assert_eq!(bar_hit(8), BarHit::Reload);
        assert_eq!(bar_hit(11), BarHit::Point);
        assert_eq!(bar_hit(12), BarHit::Address);
        assert_eq!(bar_hit(400), BarHit::Address);
    }

    #[test]
    fn addresses_drop_the_scheme_and_a_bare_trailing_slash() {
        assert_eq!(short_address("https://example.com/"), "example.com");
        assert_eq!(
            short_address("http://localhost:3000/a/"),
            "localhost:3000/a/"
        );
        assert_eq!(short_address("file:///tmp/a.html"), "file:///tmp/a.html");
    }

    #[test]
    fn typing_in_the_bar_edits_at_the_cursor_and_keeps_one_line() {
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        let mut line = LineEdit::new("exmple.com");
        line.cursor = 2;
        assert!(line.key(&key(KeyCode::Char('a'))));
        assert_eq!(line.text, "example.com");
        assert!(line.key(&ctrl('e')));
        assert!(line.key(&key(KeyCode::Backspace)));
        assert_eq!(line.text, "example.co");
        line.insert("m/a\nb");
        assert_eq!(line.text, "example.com/a b");
        assert!(line.key(&ctrl('w')));
        assert_eq!(line.text, "example.com/a ");
        assert!(line.key(&ctrl('u')));
        assert_eq!((line.text.as_str(), line.cursor), ("", 0));
        assert!(!line.key(&key(KeyCode::Up)));
    }

    #[test]
    fn a_long_line_scrolls_to_keep_the_cursor_in_view() {
        let line = LineEdit::new("abcdefghij");
        assert_eq!(line.view(4), ("hij".into(), 3));
        let mut start = line.clone();
        start.cursor = 0;
        assert_eq!(start.view(4), ("abcd".into(), 0));
    }

    #[test]
    fn the_list_scrolls_only_when_the_cursor_leaves_it() {
        assert_eq!(keep_in_view(3, 0, 10), 0);
        assert_eq!(keep_in_view(12, 0, 10), 3);
        assert_eq!(keep_in_view(1, 5, 10), 1);
    }
}
