//! Terminal Browser picks the element. In Rex, Leaf opens the question box
//! and uses the same agent delivery as the WebKit browser.

use std::fs::File;
use std::io::{self, BufRead, BufReader, IsTerminal, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use base64::Engine;
use crossterm::cursor::SetCursorStyle;
use crossterm::event::{self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyEventKind};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::{
    agent,
    browser::Ask,
    place,
    popover::{self, Edit},
    render::DIM,
    scheme::{Colors, Scheme},
    textbox::TextBox,
};

const MAX_HEADERS: u64 = 8192;
const MAX_SELECTION: usize = 256 * 1024;

#[derive(Deserialize, Serialize)]
struct Selection {
    text: String,
    screenshot: Option<String>,
}

pub struct Bridge {
    address: String,
    token: String,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    _directory: tempfile::TempDir,
}

pub fn start() -> Result<Option<Bridge>, String> {
    if !crate::Feature::Agents.enabled()
        || !io::stdin().is_terminal()
        || !io::stdout().is_terminal()
    {
        return Ok(None);
    }
    let Some(block) = agent::rex_block() else {
        return Ok(None);
    };
    let session = agent::rex_session_api_id()?;
    let directory = tempfile::Builder::new()
        .prefix("leaf-browser-")
        .rand_bytes(32)
        .tempdir()
        .map_err(|error| error.to_string())?;
    let token = directory
        .path()
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let listener =
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|error| error.to_string())?;
    let address = listener
        .local_addr()
        .map_err(|error| error.to_string())?
        .to_string();
    listener
        .set_nonblocking(true)
        .map_err(|error| error.to_string())?;
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop);
    let auth = format!("Bearer {token}");
    let mut browser = RexBrowser {
        session,
        block,
        folder: directory.path().to_owned(),
        executable: crate::executable().map_err(|error| error.to_string())?,
        cwd: std::env::current_dir().map_err(|error| error.to_string())?,
        question: None,
    };
    let worker = thread::Builder::new()
        .name("leaf-browser-agent".into())
        .spawn(move || {
            while !worker_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => serve(&mut stream, &auth, |selection| {
                        browser.open_question(selection)
                    }),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::park_timeout(Duration::from_millis(30));
                    }
                    Err(_) => break,
                }
            }
        })
        .map_err(|error| error.to_string())?;
    Ok(Some(Bridge {
        address,
        token,
        stop,
        worker: Some(worker),
        _directory: directory,
    }))
}

impl Bridge {
    pub fn attach<'a>(&self, command: &'a mut Command) -> &'a mut Command {
        command
            .env(
                "TERMINAL_BROWSER_AGENT_BRIDGE",
                format!("http://{}", self.address),
            )
            .env("TERMINAL_BROWSER_AGENT_TOKEN", &self.token)
            .env_remove("TERMINAL_BROWSER_INTEROP_TARGET")
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

fn serve(stream: &mut TcpStream, auth: &str, open: impl FnOnce(Selection) -> Result<(), String>) {
    let timeout = Some(Duration::from_secs(2));
    if stream.set_read_timeout(timeout).is_err() || stream.set_write_timeout(timeout).is_err() {
        return;
    }
    let status = match read_selection(BufReader::new(&mut *stream), auth) {
        Ok(selection) => {
            // A failed bridge request falls back to Terminal Browser's own
            // delivery. Claim authenticated selections even if Rex is gone.
            if let Some(selection) = selection
                && let Err(error) = open(selection)
            {
                eprintln!(
                    "leaf: couldn't open the browser question panel ({error}). The selection is on the clipboard."
                );
            }
            "204 No Content"
        }
        Err(status) => status,
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    );
}

fn read_selection(mut input: impl BufRead, auth: &str) -> Result<Option<Selection>, &'static str> {
    const BAD: &str = "400 Bad Request";
    let mut raw = Vec::new();
    {
        let mut limited = (&mut input).take(MAX_HEADERS);
        loop {
            let before = raw.len();
            limited.read_until(b'\n', &mut raw).map_err(|_| BAD)?;
            match &raw[before..] {
                b"" => return Err(BAD),
                b"\r\n" | b"\n" => break,
                _ => {}
            }
        }
    }
    let mut headers = [httparse::EMPTY_HEADER; 48];
    let mut request = httparse::Request::new(&mut headers);
    if !request.parse(&raw).map_err(|_| BAD)?.is_complete() {
        return Err(BAD);
    }
    if request.method != Some("POST") || request.path != Some("/agent-text") {
        return Err("404 Not Found");
    }
    let header = |name: &str| {
        request
            .headers
            .iter()
            .find(|header| header.name.eq_ignore_ascii_case(name))
            .map(|header| header.value)
    };
    if header("Authorization") != Some(auth.as_bytes()) {
        return Err("403 Forbidden");
    }
    if header("Transfer-Encoding").is_some() {
        return Ok(None);
    }
    let length = header("Content-Length")
        .and_then(|v| str::from_utf8(v).ok())
        .and_then(|v| v.parse::<usize>().ok());
    let Some(length) = length.filter(|length| *length <= MAX_SELECTION) else {
        return Ok(None);
    };
    let mut body = vec![0; length];
    if input.read_exact(&mut body).is_err() {
        return Ok(None);
    }
    let Ok(mut data) = serde_json::from_slice::<Selection>(&body) else {
        return Ok(None);
    };
    data.text
        .retain(|c| !c.is_control() || c == '\n' || c == '\t');
    if data.text.trim().is_empty() {
        return Ok(None);
    }
    data.screenshot = data.screenshot.filter(|name| {
        let path = Path::new(name);
        path.is_absolute()
            && path.extension().is_some_and(|ext| ext == "png")
            && !name.chars().any(char::is_control)
    });
    Ok(Some(data))
}

struct RexBrowser {
    session: String,
    block: String,
    folder: PathBuf,
    executable: PathBuf,
    cwd: PathBuf,
    question: Option<(String, tempfile::NamedTempFile)>,
}

impl RexBrowser {
    fn rex(&self, args: &[&str]) -> Result<String, String> {
        let mut command = vec!["--timeout".into(), "3s".into()];
        command.extend(args.iter().map(|arg| (*arg).to_owned()));
        agent::rex_output(&command)
    }

    fn open_question(&mut self, selection: Selection) -> Result<(), String> {
        let view = self.rex(&["session", "inspect", &self.session, "--json"])?;
        let view: Value = serde_json::from_str(&view).map_err(|error| error.to_string())?;
        if let Some((block, _)) = &self.question
            && place::locate(&view, block).is_some()
        {
            return self.rex(&["focus", "-s", &self.session, block]).map(|_| ());
        }
        let (window, [x, y, w, h]) =
            place::locate(&view, &self.block).ok_or("the browser pane closed")?;
        let height = (h * 0.28).max(0.17).min(h);
        let draft =
            tempfile::NamedTempFile::new_in(&self.folder).map_err(|error| error.to_string())?;
        serde_json::to_writer(draft.as_file(), &selection).map_err(|error| error.to_string())?;
        let env: std::collections::BTreeMap<_, _> = [
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "LEAF_AGENT_PANE",
            "LEAF_REX",
            "PATH",
        ]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok().map(|value| (key, value)))
        .collect();
        let mut request = json!({
            "window_id": window,
            "bounds": [x, y + (h - height), w, height],
            "focus": true,
            "layout": { "block": {
                "flavor": "com.superlogical.terminal.shell",
                "label": "Ask about element",
                "options": {
                    "command": [self.executable, "--browser-question", draft.path(), self.block],
                    "cwd": self.cwd,
                    "env": env,
                    "shell": "none",
                }
            }}
        });
        #[cfg(unix)]
        if let Some(layout) = crate::rexblock::for_view(
            &[
                "--browser-question".into(),
                draft.path().display().to_string(),
                self.block.clone(),
            ],
            "Ask about element",
            self.cwd.to_str(),
        ) {
            request["layout"] = layout;
        }
        let request = request.to_string();
        let opened = self.rex(&[
            "api",
            "call",
            "-s",
            &self.session,
            "session.new_layer",
            &request,
        ])?;
        let opened: Value = serde_json::from_str(&opened).map_err(|error| error.to_string())?;
        let block = opened["block_ids"][0]
            .as_str()
            .ok_or("Rex didn't report the question pane")?;
        self.question = Some((block.to_owned(), draft));
        Ok(())
    }
}

impl Drop for RexBrowser {
    fn drop(&mut self) {
        if let Some((block, _)) = &self.question {
            let _ = self.rex(&["block", "close", "-s", &self.session, block]);
        }
    }
}

pub fn compose(draft: &Path, browser_pane: &str) -> ExitCode {
    let result = File::open(draft)
        .and_then(|file| {
            serde_json::from_reader(file.take(MAX_SELECTION as u64)).map_err(io::Error::other)
        })
        .and_then(|selection| question_panel(selection, browser_pane));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("leaf: couldn't open the browser question ({error}).");
            ExitCode::FAILURE
        }
    }
}

fn question_panel(selection: Selection, browser_pane: &str) -> io::Result<()> {
    let mut panel = Panel {
        agent: agent::current().unwrap_or_else(|| "agent".to_owned()),
        element: selection
            .text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
        typed: TextBox::default(),
        failed: None,
    };
    let mut elements = vec![selection.text];
    if let Some(screenshot) = selection.screenshot {
        elements.push(format!("Screenshot: {screenshot}"));
    }
    let mut ask = Ask {
        question: String::new(),
        url: String::new(),
        title: String::new(),
        elements,
    };
    let mut terminal = ratatui::try_init()?;
    let result = crossterm::execute!(
        io::stdout(),
        EnableBracketedPaste,
        SetCursorStyle::SteadyBar
    )
    .and_then(|_| {
        // Asks the terminal, so only once it's in raw mode.
        let (mut scheme, colors) = Scheme::detect();
        let mut ink = Ink::of(colors);
        loop {
            terminal.draw(|frame| panel.draw(frame, ink))?;
            if let Some(due) = scheme.due()
                && !event::poll(due)?
            {
                if let Some(colors) = scheme.refresh() {
                    ink = Ink::of(colors);
                }
                continue;
            }
            match event::read()? {
                Event::Paste(text) => panel.typed.insert(
                    &text
                        .chars()
                        .map(|c| if c.is_control() { ' ' } else { c })
                        .collect::<String>(),
                ),
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    match popover::edit(key.code, key.modifiers, &mut panel.typed, &mut 0, 0) {
                        Edit::Quit => return Ok(()),
                        Edit::Choose => {
                            ask.question = panel.typed.text();
                            let prompt = ask.prompt();
                            match agent::deliver_rex(&prompt, Some(browser_pane)) {
                                Ok(found) => {
                                    if let Ok(session) = agent::rex_session_api_id() {
                                        let _ = agent::rex_output(&[
                                            "focus".into(),
                                            "-s".into(),
                                            session,
                                            found.pane,
                                        ]);
                                    }
                                    return Ok(());
                                }
                                Err(error) => {
                                    let encoded =
                                        base64::engine::general_purpose::STANDARD.encode(prompt);
                                    write!(io::stdout(), "\x1b]52;c;{encoded}\x07")?;
                                    io::stdout().flush()?;
                                    panel.failed = Some(error.to_string());
                                }
                            }
                        }
                        Edit::Typed => panel.failed = None,
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    });
    let _ = crossterm::execute!(
        io::stdout(),
        DisableBracketedPaste,
        SetCursorStyle::DefaultUserShape
    );
    ratatui::restore();
    result
}

/// The question box. It draws on the pane's own background, with no fills,
/// so it sits in any theme: the agent and the prompt in the theme's accent,
/// the element and the keys dimmed, and the terminal's own cursor.
struct Panel {
    agent: String,
    /// The element's text on one line.
    element: String,
    typed: TextBox,
    /// Why the last send failed, shown in place of the keys.
    failed: Option<String>,
}

/// The theme's colors the panel draws with.
#[derive(Clone, Copy)]
struct Ink {
    accent: Color,
    error: Color,
}

impl Ink {
    fn of(colors: Colors) -> Self {
        Ink {
            accent: colors.readable(|theme| theme.accent, Color::Blue, Color::LightBlue),
            error: colors.readable(|theme| theme.red, Color::Red, Color::LightRed),
        }
    }
}

const PROMPT: &str = "› ";

impl Panel {
    fn draw(&self, frame: &mut Frame, ink: Ink) {
        let area = frame.area();
        let roomy = area.height >= 10;
        let pad = u16::from(area.height >= 7);
        let inner = Rect::new(
            area.x + 2,
            area.y + pad,
            area.width.saturating_sub(4),
            area.height.saturating_sub(2 * pad),
        );
        let width = usize::from(inner.width);
        if width < 8 || inner.height < 3 {
            return;
        }
        let dim = Style::default().fg(DIM);

        let footer: Vec<Line> = match &self.failed {
            Some(error) => wrap(error, width)
                .into_iter()
                .take(3)
                .map(|row| Line::styled(row, Style::default().fg(ink.error)))
                .collect(),
            None => vec![Line::from(vec![
                Span::raw("enter"),
                Span::styled(" send   ", dim),
                Span::raw("esc"),
                Span::styled(" cancel", dim),
            ])],
        };
        let mut element = wrap(&self.element, width);
        let shown = if roomy { 2 } else { 1 };
        if element.len() > shown {
            element.truncate(shown);
            if let Some(last) = element.last_mut() {
                *last = format!("{}…", truncate(last, width - 1));
            }
        }
        let gap = u16::from(inner.height >= 4 + element.len() as u16 + footer.len() as u16);

        let mut y = inner.y;
        let header = Line::from(vec![
            Span::styled("Ask ", dim),
            Span::styled(
                self.agent.as_str(),
                Style::default().fg(ink.accent).add_modifier(Modifier::BOLD),
            ),
        ]);
        frame.render_widget(
            Paragraph::new(header),
            Rect::new(inner.x, y, inner.width, 1),
        );
        y += 1;
        for row in element {
            frame.render_widget(
                Paragraph::new(Line::styled(row, dim)),
                Rect::new(inner.x, y, inner.width, 1),
            );
            y += 1;
        }
        y += gap;

        let bottom = inner.y + inner.height;
        let footer_y = bottom.saturating_sub(footer.len() as u16);
        let room = usize::from(footer_y.saturating_sub(gap).saturating_sub(y)).max(1);
        let field = width - PROMPT.width();
        let mut rows = wrap(&self.typed.text(), field);
        // A full last row puts the cursor at the start of the next one.
        if rows.last().is_some_and(|row| row.width() == field) {
            rows.push(String::new());
        }
        let (cursor_at, cursor_col) = caret(&self.typed.text(), field, self.typed.cursor());
        let first = (cursor_at + 1).saturating_sub(room);
        let mut lines: Vec<Line> = Vec::new();
        for (index, row) in rows.iter().enumerate().skip(first) {
            let lead = if index == 0 {
                Span::styled(PROMPT, Style::default().fg(ink.accent))
            } else {
                Span::raw(" ".repeat(PROMPT.width()))
            };
            lines.push(Line::from(vec![lead, Span::raw(row.as_str())]));
        }
        if self.typed.is_empty()
            && let Some(line) = lines.first_mut()
        {
            line.push_span(Span::styled("Ask about this element", dim));
        }
        let cursor_row = (cursor_at - first) as u16;
        let cursor_col = cursor_col + PROMPT.width();
        frame.render_widget(
            Paragraph::new(lines),
            Rect::new(inner.x, y, inner.width, room as u16),
        );
        frame.set_cursor_position((inner.x + cursor_col as u16, y + cursor_row));

        frame.render_widget(
            Paragraph::new(footer),
            Rect::new(inner.x, footer_y, inner.width, bottom - footer_y),
        );
    }
}

/// `text` in rows of at most `width` columns, broken between any two
/// grapheme clusters, as a text field wraps. Always at least one row.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut rows = vec![String::new()];
    let mut used = 0;
    for cluster in text.graphemes(true) {
        // Measured whole, as ratatui draws it: a joined emoji takes two cells.
        let size = cluster.width();
        if used + size > width && used > 0 {
            rows.push(String::new());
            used = 0;
        }
        if let Some(row) = rows.last_mut() {
            row.push_str(cluster);
        }
        used += size;
    }
    rows
}

/// The row and column of the caret before character `cursor` in
/// `wrap(text, width)`. Before a cluster that doesn't fit on its row the
/// caret starts the next row, and after a full last row it starts a new one.
/// A cursor inside a cluster sits before it.
fn caret(text: &str, width: usize, cursor: usize) -> (usize, usize) {
    let (mut row, mut used, mut at) = (0, 0, 0);
    for cluster in text.graphemes(true) {
        let size = cluster.width();
        if used + size > width && used > 0 {
            row += 1;
            used = 0;
        }
        let len = cluster.chars().count();
        if cursor < at + len {
            return (row, used);
        }
        used += size;
        at += len;
    }
    if used >= width && used > 0 {
        (row + 1, 0)
    } else {
        (row, used)
    }
}

/// The start of `text` that fits in `width` columns.
fn truncate(text: &str, width: usize) -> String {
    let mut used = 0;
    text.chars()
        .take_while(|c| {
            used += c.width().unwrap_or(0);
            used <= width
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapping_breaks_rows_at_the_width_and_keeps_every_character() {
        assert_eq!(wrap("", 4), vec![""]);
        assert_eq!(wrap("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
        assert_eq!(wrap("界界界", 4), vec!["界界", "界"]);
    }

    #[test]
    fn the_caret_follows_the_wrap_of_the_whole_text() {
        let text = format!("{}界", "a".repeat(17));
        assert_eq!(caret(&text, 18, 17), (1, 0), "界 starts the next row");
        assert_eq!(caret(&"a".repeat(18), 18, 17), (0, 17), "a fits");
        assert_eq!(caret(&"a".repeat(18), 18, 18), (1, 0), "a full row");
        assert_eq!(caret("ab", 18, 1), (0, 1));
        assert_eq!(caret("", 18, 0), (0, 0));
    }

    #[test]
    fn a_joined_emoji_takes_the_cells_ratatui_draws_it_in() {
        let scientist = "\u{1F469}\u{200D}\u{1F52C}";
        let text = format!("{scientist}x");
        assert_eq!(caret(&text, 18, 3), (0, 2), "before x");
        assert_eq!(caret(&text, 18, 4), (0, 3), "at the end");
        assert_eq!(caret(&text, 18, 1), (0, 0), "inside the emoji");
        assert_eq!(wrap(&format!("ab{scientist}"), 3), vec!["ab", scientist]);
    }

    #[test]
    fn truncating_keeps_the_start_that_fits() {
        assert_eq!(truncate("abcdef", 3), "abc");
        assert_eq!(truncate("界界", 3), "界");
    }

    fn rendered(panel: &Panel, width: u16, height: u16) -> (Vec<String>, (u16, u16)) {
        let backend = ratatui::backend::TestBackend::new(width, height);
        let mut terminal = ratatui::Terminal::new(backend).expect("a test terminal");
        let ink = Ink::of(Colors::DARK);
        terminal
            .draw(|frame| panel.draw(frame, ink))
            .expect("the panel draws");
        let cursor = terminal.get_cursor_position().expect("a cursor");
        let buffer = terminal.backend().buffer();
        let rows = (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect();
        (rows, (cursor.x, cursor.y))
    }

    fn panel(typed: &str) -> Panel {
        Panel {
            agent: "claude".into(),
            element: "<button class=\"btn\">Sign in</button> in LoginForm".into(),
            typed: typed.into(),
            failed: None,
        }
    }

    #[test]
    fn the_panel_names_the_agent_and_element_above_the_question_and_keys() {
        let (rows, cursor) = rendered(&panel(""), 40, 9);
        assert_eq!(rows[1], "  Ask claude");
        assert_eq!(rows[2], "  <button class=\"btn\">Sign in</button…");
        assert_eq!(rows[4], "  › Ask about this element");
        assert_eq!(rows[7], "  enter send   esc cancel");
        assert_eq!(cursor, (4, 4));
    }

    #[test]
    fn a_long_question_wraps_under_the_prompt_with_the_cursor_at_its_end() {
        let (rows, cursor) = rendered(&panel("make this button full width please"), 24, 9);
        assert_eq!(rows[4], "  › make this button f");
        assert_eq!(rows[5], "    ull width please");
        assert_eq!(cursor, (20, 5));
    }

    #[test]
    fn the_cursor_sits_where_the_arrows_left_it() {
        let mut moved = panel("make this big");
        for _ in 0..4 {
            moved.typed.left();
        }
        let (rows, cursor) = rendered(&moved, 40, 9);
        assert_eq!(rows[4], "  › make this big");
        assert_eq!(cursor, (4 + 9, 4));
        moved.typed.home();
        assert_eq!(rendered(&moved, 40, 9).1, (4, 4));
    }

    #[test]
    fn a_failed_send_shows_why_in_place_of_the_keys() {
        let mut failed = panel("hi");
        failed.failed = Some("No agent pane is open here.".into());
        let (rows, _) = rendered(&failed, 40, 9);
        assert_eq!(rows[7], "  No agent pane is open here.");
        assert!(!rows.iter().any(|row| row.contains("esc cancel")));
    }
}
