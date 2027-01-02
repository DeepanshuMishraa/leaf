//! Displays offscreen model frames through Kitty graphics and turns
//! terminal input into camera updates. The helper owns the scene and camera.

use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::AsRawFd;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Duration;

use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
    MouseButton, MouseEventKind,
};
use crossterm::style::Print;
use crossterm::terminal::{
    self, BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate, EnterAlternateScreen,
    LeaveAlternateScreen,
};
use crossterm::{execute, queue};
use image::RgbaImage;
use ratatui::layout::Rect;
use ratatui_image::picker::{Picker, ProtocolType};
use serde::{Deserialize, Serialize};
use unicode_width::UnicodeWidthChar;

use crate::kitty::{Image, Kitty};

pub struct TerminalView {
    cell: (u16, u16),
    light: bool,
    active: bool,
    kitty: Kitty,
    frame: Option<Image>,
}

impl TerminalView {
    pub fn enter() -> Result<Self, String> {
        const NEEDS_TERMINAL: &str = "Use a Kitty graphics terminal such as Ghostty outside tmux.";
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Err(NEEDS_TERMINAL.into());
        }
        terminal::enable_raw_mode().map_err(|e| e.to_string())?;
        let mut view = Self {
            cell: (1, 1),
            light: false,
            active: false,
            kitty: Kitty::default(),
            frame: None,
        };
        let picker = Picker::from_query_stdio().map_err(|e| e.to_string())?;
        if picker.protocol_type() != ProtocolType::Kitty || picker.tmux_detected() {
            return Err(NEEDS_TERMINAL.into());
        }
        let font = picker.font_size();
        view.cell = (font.width.max(1), font.height.max(1));
        view.light = crate::viewer::query_terminal_light().unwrap_or(false);
        view.active = true;
        execute!(io::stdout(), EnterAlternateScreen, Hide, EnableMouseCapture)
            .map_err(|e| e.to_string())?;
        Ok(view)
    }

    pub fn run(&mut self, command: &mut Command, title: &str) -> Result<Outcome, String> {
        let mut helper = Helper(
            command
                .arg("--terminal")
                .env("LEAF_MODEL_LIGHT", if self.light { "1" } else { "0" })
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| format!("Couldn't start the viewer ({e})."))?,
        );
        let diagnostics = helper
            .0
            .stderr
            .take()
            .map(|stderr| std::thread::spawn(move || last_line(stderr)));
        let mut input = helper
            .0
            .stdin
            .take()
            .ok_or("The viewer has no input stream.")?;
        let mut output = helper
            .0
            .stdout
            .take()
            .ok_or("The viewer has no output stream.")?;
        let mut events = ViewerInput {
            size: terminal::size().map_err(|e| e.to_string())?,
            controls: Controls::default(),
            update: Update::default(),
        };
        let mut ready = [0];
        match read_interruptibly(&mut output, &mut ready, || events.drain(self.cell)) {
            Ok(false) => return Ok(Outcome::Closed),
            Ok(true) if ready == [1] => {}
            Ok(true) => return Err("The viewer sent an invalid startup message.".into()),
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                let status = helper.0.wait().map_err(|e| e.to_string())?;
                // A close key pressed as the helper gave up ends the run
                // rather than reaching the fallback importer.
                if !events.drain(self.cell).map_err(|e| e.to_string())? {
                    return Ok(Outcome::Closed);
                }
                let reason = diagnostics
                    .and_then(|thread| thread.join().ok())
                    .unwrap_or_default();
                return match status.code() {
                    Some(65) => Ok(Outcome::Rejected(reason)),
                    Some(69) => Err("Couldn't start Metal to render the model.".into()),
                    _ if reason.is_empty() => {
                        Err(format!("The viewer exited unexpectedly ({status})."))
                    }
                    _ => Err(format!(
                        "The viewer exited unexpectedly ({status}): {reason}"
                    )),
                };
            }
            Err(error) => return Err(error.to_string()),
        }
        self.interact(&mut input, &mut output, title, events)
            .map_err(|e| format!("The model viewer stopped ({e})."))?;
        Ok(Outcome::Closed)
    }

    fn interact(
        &mut self,
        input: &mut ChildStdin,
        output: &mut ChildStdout,
        title: &str,
        mut events: ViewerInput,
    ) -> io::Result<()> {
        loop {
            let (cols, rows) = events.size;
            let rect = Rect::new(0, 1, cols, rows.saturating_sub(2));
            let shown = if !rect.is_empty() {
                let update = std::mem::take(&mut events.update);
                let (width, height) = pixel_size(rect, self.cell);
                let request = Request {
                    width,
                    height,
                    orbit: update.orbit,
                    pan: update.pan,
                    zoom: update.zoom,
                    fit: update.fit,
                    wireframe: events.controls.wireframe,
                };
                serde_json::to_writer(&mut *input, &request)?;
                input.write_all(b"\n")?;
                let mut pixels = RgbaImage::new(width, height);
                if !read_interruptibly(output, pixels.as_mut(), || events.drain(self.cell))? {
                    return Ok(());
                }
                if events.size == (cols, rows) {
                    self.kitty.upload(&pixels, rect.width, rect.height, 1)
                } else {
                    // A resize arrived during rendering. The next frame
                    // will use the new size, so skip the stale placement.
                    continue;
                }
            } else {
                // Keep camera input for when the pane is large enough to
                // render, and wait for the next event instead of looping.
                events.update.changed = false;
                None
            };
            self.present(title, (cols, rows), shown.map(|image| (image, rect)))?;
            while !events.update.changed {
                if !events.apply(event::read()?, self.cell) {
                    return Ok(());
                }
            }
            if !events.drain(self.cell)? {
                return Ok(());
            }
        }
    }

    fn present(
        &mut self,
        title: &str,
        (cols, rows): (u16, u16),
        placement: Option<(Image, Rect)>,
    ) -> io::Result<()> {
        let shown = placement.map(|(image, _)| image);
        if let Some(old) = std::mem::replace(&mut self.frame, shown) {
            self.kitty.free(old);
        }
        let mut stdout = io::stdout().lock();
        queue!(stdout, BeginSynchronizedUpdate, Clear(ClearType::All))?;
        if rows > 0 {
            queue!(stdout, MoveTo(0, 0), Print(fit_text(title, cols)))?;
        }
        if rows > 1 {
            let hint = if cols >= 63 {
                "Drag orbit  Shift-drag pan  Scroll zoom  0 fit  W wireframe  Q close"
            } else {
                "Arrows orbit  +/- zoom  0 fit  W wire  Q close"
            };
            queue!(stdout, MoveTo(0, rows - 1), Print(fit_text(hint, cols)))?;
        }
        let result = self.kitty.flush(&mut stdout, placement.as_slice());
        let end = execute!(stdout, EndSynchronizedUpdate);
        result.and(end)
    }
}

impl Drop for TerminalView {
    fn drop(&mut self) {
        if self.active {
            if let Some(frame) = self.frame.take() {
                self.kitty.free(frame);
            }
            let _ = self.kitty.flush(&mut io::stdout(), &[]);
            let _ = execute!(
                io::stdout(),
                EndSynchronizedUpdate,
                DisableMouseCapture,
                Show,
                LeaveAlternateScreen
            );
        }
        let _ = terminal::disable_raw_mode();
    }
}

/// How a viewer run ended.
pub enum Outcome {
    /// The person closed the viewer.
    Closed,
    /// The helper rejected the file before showing it, with its reason if it
    /// gave one. The caller can try another importer or report the reason.
    Rejected(String),
}

struct Helper(Child);

// Reads the helper's diagnostics to the end, so a chatty helper never blocks
// on a full pipe, and keeps the last line, which carries the reason.
fn last_line(mut stderr: impl Read) -> String {
    let mut bytes = Vec::new();
    let _ = stderr.read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes)
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .to_owned()
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// The pipe may stall during scene loading or rendering. Read only
// when it has data, and service terminal input even between partial reads.
fn read_interruptibly(
    reader: &mut (impl Read + AsRawFd),
    mut bytes: &mut [u8],
    mut keep_going: impl FnMut() -> io::Result<bool>,
) -> io::Result<bool> {
    let mut pipe = libc::pollfd {
        fd: reader.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    while !bytes.is_empty() {
        if !keep_going()? {
            return Ok(false);
        }
        match unsafe { libc::poll(&mut pipe, 1, 20) } {
            0 => continue,
            -1 => {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            _ => match reader.read(bytes) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(count) => bytes = &mut bytes[count..],
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            },
        }
    }
    Ok(true)
}

struct ViewerInput {
    size: (u16, u16),
    controls: Controls,
    update: Update,
}

impl ViewerInput {
    fn apply(&mut self, event: Event, cell: (u16, u16)) -> bool {
        if let Event::Resize(cols, rows) = event {
            self.size = (cols, rows);
            self.controls.drag = None;
            self.update.changed = true;
            return true;
        }
        self.controls
            .apply(event, &mut self.update, cell, self.size.1)
    }

    fn drain(&mut self, cell: (u16, u16)) -> io::Result<bool> {
        // Batch motion without letting a stream of input starve the renderer.
        for _ in 0..32 {
            if !event::poll(Duration::ZERO)? {
                break;
            }
            if !self.apply(event::read()?, cell) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Request {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) orbit: [f32; 2],
    pub(crate) pan: [f32; 2],
    pub(crate) zoom: f32,
    pub(crate) fit: bool,
    pub(crate) wireframe: bool,
}

struct Update {
    orbit: [f32; 2],
    pan: [f32; 2],
    zoom: f32,
    fit: bool,
    changed: bool,
}

impl Default for Update {
    fn default() -> Self {
        Self {
            orbit: [0.; 2],
            pan: [0.; 2],
            zoom: 1.,
            fit: false,
            changed: false,
        }
    }
}

#[derive(Default)]
struct Controls {
    drag: Option<(MouseButton, u16, u16)>,
    wireframe: bool,
}

impl Controls {
    fn apply(&mut self, event: Event, update: &mut Update, cell: (u16, u16), rows: u16) -> bool {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Esc | KeyCode::Char('q' | 'Q') => return false,
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return false;
                }
                KeyCode::Char('0') => {
                    *update = Update {
                        fit: true,
                        ..Update::default()
                    };
                }
                KeyCode::Char('w' | 'W') => self.wireframe = !self.wireframe,
                KeyCode::Char('=' | '+') => update.zoom *= 0.85,
                KeyCode::Char('-') => update.zoom *= 1.18,
                KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down => {
                    let (x, y) = match key.code {
                        KeyCode::Left => (-1., 0.),
                        KeyCode::Right => (1., 0.),
                        KeyCode::Up => (0., 1.),
                        _ => (0., -1.),
                    };
                    if key.modifiers.contains(KeyModifiers::SHIFT) {
                        update.pan[0] += x * 0.04;
                        update.pan[1] -= y * 0.04;
                    } else {
                        update.orbit[0] += x * 0.09;
                        update.orbit[1] += y * 0.09;
                    }
                }
                _ => return true,
            },
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::Down(button)
                    if mouse.row > 0 && mouse.row < rows.saturating_sub(1) =>
                {
                    self.drag = Some((button, mouse.column, mouse.row));
                    return true;
                }
                MouseEventKind::Up(_) => {
                    self.drag = None;
                    return true;
                }
                MouseEventKind::Drag(button) => {
                    let Some((pressed, col, row)) = self.drag.filter(|(b, _, _)| *b == button)
                    else {
                        return true;
                    };
                    self.drag = Some((pressed, mouse.column, mouse.row));
                    let x = (f32::from(mouse.column) - f32::from(col)) * f32::from(cell.0);
                    let y = (f32::from(mouse.row) - f32::from(row)) * f32::from(cell.1);
                    if button != MouseButton::Left || mouse.modifiers.contains(KeyModifiers::SHIFT)
                    {
                        let height = f32::from(rows.saturating_sub(2).max(1)) * f32::from(cell.1);
                        update.pan[0] += x / height;
                        update.pan[1] += y / height;
                    } else {
                        update.orbit[0] -= x * 0.005;
                        update.orbit[1] += y * 0.005;
                    }
                }
                MouseEventKind::ScrollUp => update.zoom *= 0.91,
                MouseEventKind::ScrollDown => update.zoom *= 1.10,
                _ => return true,
            },
            _ => return true,
        }
        update.changed = true;
        true
    }
}

fn pixel_size(rect: Rect, cell: (u16, u16)) -> (u32, u32) {
    let width = u32::from(rect.width) * u32::from(cell.0);
    let height = u32::from(rect.height) * u32::from(cell.1);
    let divisor = u64::from(width.max(height).max(1280));
    let limit = |pixels| (u64::from(pixels) * 1280 / divisor).max(1) as u32;
    (limit(width), limit(height))
}

fn fit_text(text: &str, cols: u16) -> String {
    let mut width = 0;
    text.chars()
        .filter(|ch| !ch.is_control())
        .take_while(|ch| {
            width += ch.width().unwrap_or(0);
            width < usize::from(cols)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stalled_helper_can_be_cancelled_even_after_a_partial_frame() {
        use std::os::unix::net::UnixStream;

        let (mut output, mut helper) = UnixStream::pair().unwrap();
        helper.write_all(b"x").unwrap();
        let mut frame = [0; 2];
        let mut polls = 0;
        let completed = read_interruptibly(&mut output, &mut frame, || {
            polls += 1;
            Ok(polls < 3)
        })
        .unwrap();
        assert!(!completed);
        assert_eq!(frame, [b'x', 0]);
    }

    #[test]
    fn helper_diagnostics_keep_the_last_reason_line() {
        let stderr: &[u8] = b"warning: slow import\nThe importer couldn't read the file.\n\n";
        assert_eq!(last_line(stderr), "The importer couldn't read the file.");
        assert_eq!(last_line(&b""[..]), "");
    }

    #[test]
    fn render_size_keeps_pixel_aspect_and_limits_large_panes() {
        assert_eq!(pixel_size(Rect::new(0, 1, 80, 30), (8, 16)), (640, 480));
        assert_eq!(pixel_size(Rect::new(0, 1, 160, 90), (16, 32)), (1137, 1280));
    }
}
