//! Runs an installed extension and shows its text snapshots. The extension
//! owns neither the terminal nor its input. It is still a trusted local program.

use std::io::{self, BufRead, BufReader, IsTerminal, Read, Write};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
    MouseEventKind,
};
use ratatui::Frame;
use ratatui::layout::Margin;
use ratatui::style::{Style, Stylize};
use ratatui::text::Line;
use ratatui::widgets::{Block, BorderType, Padding};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const LIMIT: usize = 64 * 1024;
const STARTUP: Duration = Duration::from_secs(5);
const FRAME: Duration = Duration::from_millis(33);

#[derive(Debug, thiserror::Error)]
enum Failed {
    #[error("needs an absolute executable path.")]
    Path,
    #[error("needs a settings object.")]
    Settings,
    #[error("takes at most {LIMIT} bytes of arguments and settings. Shorten the request.")]
    Request,
    #[error("could not start ({0}). Check the installed executable.")]
    Start(io::Error),
    #[error("could not communicate with leaf ({0}).")]
    Io(#[from] io::Error),
    #[error("sent more than {LIMIT} bytes in one line.")]
    Line,
    #[error("sent invalid output. Each JSON line needs just one `text` or `error` string.")]
    Protocol,
    #[error("sent terminal controls. Send plain text instead.")]
    Controls,
    #[error("reported: {0}")]
    Reported(String),
    #[error("sent no text.")]
    Empty,
    #[error("timed out waiting for the first snapshot.")]
    Timeout,
    #[error("closed its output but did not exit.")]
    Hung,
    #[error("stopped unexpectedly ({0}).")]
    Exit(ExitStatus),
}

#[derive(Serialize)]
struct Request<'a> {
    api: u32,
    args: &'a [String],
    settings: &'a Value,
}

/// One output line: a `text` snapshot, optionally with how far along the
/// work is, or an `error`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    text: Option<String>,
    error: Option<String>,
    progress: Option<u8>,
}

/// A snapshot and the percentage of the work done, when the extension knows.
#[derive(Debug, PartialEq)]
struct Snapshot {
    text: String,
    progress: Option<u8>,
}

pub fn run(program: &Path, id: &str, args: &[String], settings: &Value) -> Result<(), String> {
    Extension::start(program, args, settings)
        .and_then(|extension| extension.display(id))
        .map_err(|error| format!("Extension `{id}` {error}"))
}

fn request(args: &[String], settings: &Value) -> Result<Vec<u8>, Failed> {
    if !settings.is_object() {
        return Err(Failed::Settings);
    }
    let mut bytes = vec![0; LIMIT + 1];
    let mut out = &mut bytes[..LIMIT];
    let request = Request {
        api: crate::extmanifest::API,
        args,
        settings,
    };
    serde_json::to_writer(&mut out, &request).map_err(|_| Failed::Request)?;
    let used = LIMIT - out.len();
    bytes[used] = b'\n';
    bytes.truncate(used + 1);
    Ok(bytes)
}

fn reply(reader: &mut impl BufRead) -> Result<Option<Snapshot>, Failed> {
    let mut line = Vec::new();
    if reader.take(LIMIT as u64 + 1).read_until(b'\n', &mut line)? == 0 {
        return Ok(None);
    }
    if line.last() == Some(&b'\n') {
        line.pop();
    }
    if line.len() > LIMIT {
        return Err(Failed::Line);
    }
    let reply = serde_json::from_slice::<Reply>(&line).map_err(|_| Failed::Protocol)?;
    let progress = reply.progress;
    let text = match reply {
        Reply {
            text: Some(text),
            error: None,
            ..
        } if progress.is_none_or(|p| p <= 100) => text.replace("\r\n", "\n"),
        Reply {
            text: None,
            error: Some(message),
            progress: None,
        } => {
            let reason: String = message
                .chars()
                .take(512)
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            let reason = reason.trim();
            if reason.is_empty() {
                return Err(Failed::Protocol);
            }
            return Err(Failed::Reported(reason.to_owned()));
        }
        _ => return Err(Failed::Protocol),
    };
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return Err(Failed::Controls);
    }
    if text.trim().is_empty() {
        return Err(Failed::Empty);
    }
    Ok(Some(Snapshot { text, progress }))
}

enum Update {
    Waiting,
    Text(Snapshot),
    Finished,
}

struct Extension {
    child: Child,
    status: Option<ExitStatus>,
    replies: Receiver<Result<Snapshot, Failed>>,
    deadline: Option<Instant>,
    closed: Option<Instant>,
}

impl Extension {
    fn start(program: &Path, args: &[String], settings: &Value) -> Result<Self, Failed> {
        let dir = program
            .parent()
            .filter(|_| program.is_absolute())
            .ok_or(Failed::Path)?;
        let input = request(args, settings)?;
        let mut command = Command::new(program);
        command
            .current_dir(dir)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(unix)]
        command.env("PATH", "/usr/bin:/bin").process_group(0);
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            command
                .env("SystemRoot", &root)
                .env("PATH", Path::new(&root).join("System32"));
        }

        let (send, replies) = mpsc::sync_channel(1);
        let mut extension = Self {
            child: command.spawn().map_err(Failed::Start)?,
            status: None,
            replies,
            deadline: Some(Instant::now() + STARTUP),
            closed: None,
        };
        let mut stdin = extension.child.stdin.take().expect("stdin is piped");
        let mut stdout = BufReader::new(extension.child.stdout.take().expect("stdout is piped"));
        thread::Builder::new().spawn(move || {
            let written = stdin.write_all(&input);
            drop(stdin);
            if let Err(error) = written
                && error.kind() != io::ErrorKind::BrokenPipe
            {
                let _ = send.send(Err(error.into()));
                return;
            }
            while let Some(result) = reply(&mut stdout).transpose() {
                let failed = result.is_err();
                if send.send(result).is_err() || failed {
                    break;
                }
            }
        })?;
        Ok(extension)
    }

    fn update(&mut self) -> Result<Update, Failed> {
        if self.status.is_none() {
            self.status = self.exited()?;
        }
        match self.replies.try_recv() {
            Ok(Err(error)) => return Err(error),
            Ok(Ok(snapshot)) => {
                if let Some(status) = self.status.filter(|s| !s.success()) {
                    return Err(Failed::Exit(status));
                }
                self.deadline = None;
                return Ok(Update::Text(snapshot));
            }
            Err(TryRecvError::Disconnected) => {
                if let Some(status) = self.status {
                    return if !status.success() {
                        Err(Failed::Exit(status))
                    } else if self.deadline.is_some() {
                        Err(Failed::Empty)
                    } else {
                        Ok(Update::Finished)
                    };
                }
                if self.closed.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(1) {
                    return Err(Failed::Hung);
                }
            }
            Err(TryRecvError::Empty) => {}
        }
        if self.deadline.is_some_and(|due| Instant::now() >= due) {
            return Err(Failed::Timeout);
        }
        Ok(Update::Waiting)
    }

    fn display(self, id: &str) -> Result<(), Failed> {
        if !io::stdout().is_terminal() || !io::stdin().is_terminal() {
            let text = self.first()?;
            let mut out = io::stdout().lock();
            out.write_all(text.as_bytes())?;
            if !text.ends_with('\n') {
                out.write_all(b"\n")?;
            }
            return Ok(());
        }
        let mut status = Status::new(id, crate::agent::inside_rex());
        let result = (|| {
            let mut terminal = ratatui::try_init()?;
            crossterm::execute!(io::stdout(), EnableMouseCapture)?;
            self.show(id, &mut terminal, &mut status)
        })();
        let _ = crossterm::execute!(io::stdout(), DisableMouseCapture);
        ratatui::restore();
        match &result {
            Err(error) => status.report(Phase::Error, &format!("{id} {error}"), None),
            Ok(()) if !status.finished => status.clear(),
            Ok(()) => {}
        }
        result
    }

    fn first(mut self) -> Result<String, Failed> {
        loop {
            if let Update::Text(snapshot) = self.update()? {
                return Ok(snapshot.text);
            }
            thread::sleep(FRAME);
        }
    }

    fn show(
        mut self,
        id: &str,
        terminal: &mut ratatui::DefaultTerminal,
        status: &mut Status,
    ) -> Result<(), Failed> {
        let mut view = View::default();
        let mut dirty = true;
        let mut next = Instant::now();
        status.report(Phase::Working, &format!("Starting {id}"), None);
        loop {
            if !view.finished && Instant::now() >= next {
                next = Instant::now() + FRAME;
                match self.update()? {
                    Update::Waiting => {}
                    Update::Text(snapshot) => {
                        view.text = snapshot.text.replace('\t', "    ");
                        status.report(Phase::Working, &view.text, snapshot.progress);
                        dirty = true;
                    }
                    Update::Finished => {
                        view.finished = true;
                        status.report(Phase::Done, &view.text, None);
                        dirty = true;
                    }
                }
            }
            if dirty {
                terminal.draw(|f| view.draw(f, id))?;
                dirty = false;
            }
            if view.finished || event::poll(next.saturating_duration_since(Instant::now()))? {
                let event = event::read()?;
                let resized = matches!(event, Event::Resize(..));
                let old = view.scroll;
                if !view.apply(event) {
                    return Ok(());
                }
                dirty = view.scroll != old || resized;
            }
        }
    }

    fn exited(&mut self) -> io::Result<Option<ExitStatus>> {
        #[cfg(unix)]
        {
            // Reserve the leader's PID while stopping helpers that may still
            // hold the pipes open. After wait(), that PID can be reused.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
            let result =
                unsafe { libc::waitid(libc::P_PID, self.child.id() as _, &mut info, flags) };
            if result == -1 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    return Ok(None);
                }
                return Err(error);
            }
            if unsafe { info.si_pid() } == 0 {
                return Ok(None);
            }
            self.stop_group();
        }
        self.child.try_wait()
    }

    #[cfg(unix)]
    fn stop_group(&self) {
        unsafe { libc::killpg(self.child.id() as libc::pid_t, libc::SIGKILL) };
    }
}

impl Drop for Extension {
    fn drop(&mut self) {
        if self.status.is_none() {
            #[cfg(unix)]
            self.stop_group();
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Working,
    Done,
    Error,
}

/// The program status record (OSC 7501) the view keeps while it runs in a
/// Rex pane, so Rex's tab, sidebar and notifications show the extension
/// working, with its `progress` when it sends one, then done or failed. Its
/// message is the first nonblank line of the latest snapshot.
struct Status {
    title: String,
    enabled: bool,
    last: Option<String>,
    finished: bool,
}

impl Status {
    const RECORD: &'static str = "leaf/extension";

    fn new(id: &str, enabled: bool) -> Self {
        Self {
            title: crate::remote::encoded_text(id, 190),
            enabled,
            last: None,
            finished: false,
        }
    }

    fn sequence(&self, phase: Phase, text: &str, progress: Option<u8>) -> String {
        let (state, progress) = match phase {
            Phase::Working => (
                "working",
                progress
                    .map(|p| format!(":progress={p}"))
                    .unwrap_or_default(),
            ),
            Phase::Done => ("done", String::new()),
            Phase::Error => ("error", String::new()),
        };
        let line = text.lines().map(str::trim).find(|l| !l.is_empty());
        let msg = crate::remote::encoded_text(line.unwrap_or_default(), 2000);
        format!(
            "\x1b]7501;id={}:state={state}{progress}:app=leaf:title={}:msg={msg}\x1b\\",
            Self::RECORD,
            self.title
        )
    }

    fn report(&mut self, phase: Phase, text: &str, progress: Option<u8>) {
        self.finished = phase != Phase::Working;
        let sequence = self.sequence(phase, text, progress);
        if self.last.as_ref() != Some(&sequence) {
            self.send(&sequence);
            self.last = Some(sequence);
        }
    }

    fn clear(&mut self) {
        self.send(&format!("\x1b]7501;id={}:state=clear\x1b\\", Self::RECORD));
    }

    fn send(&self, sequence: &str) {
        if self.enabled {
            let mut out = io::stdout();
            let _ = out.write_all(sequence.as_bytes()).and_then(|_| out.flush());
        }
    }
}

#[derive(Default)]
struct View {
    text: String,
    finished: bool,
    scroll: usize,
    page: usize,
}

impl View {
    fn apply(&mut self, event: Event) -> bool {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => return false,
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return false;
                }
                KeyCode::Up | KeyCode::Char('k') => self.scroll = self.scroll.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => self.scroll = self.scroll.saturating_add(1),
                KeyCode::PageUp | KeyCode::Char('b') => {
                    self.scroll = self.scroll.saturating_sub(self.page);
                }
                KeyCode::PageDown | KeyCode::Char(' ') => {
                    self.scroll = self.scroll.saturating_add(self.page);
                }
                KeyCode::Home | KeyCode::Char('g') => self.scroll = 0,
                KeyCode::End | KeyCode::Char('G') => self.scroll = usize::MAX,
                _ => {}
            },
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp => self.scroll = self.scroll.saturating_sub(3),
                MouseEventKind::ScrollDown => self.scroll = self.scroll.saturating_add(3),
                _ => {}
            },
            _ => {}
        }
        true
    }

    fn draw(&mut self, f: &mut Frame, id: &str) {
        let area = f.area();
        let area = area.inner(Margin::new(
            u16::from(area.width > 42),
            u16::from(area.height > 10),
        ));
        let mut frame = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().dim())
            .title_style(Style::new().not_dim())
            .padding(Padding::horizontal(u16::from(area.width > 20)));
        let compact = area.height < 3 || area.width < 8;
        let body = if compact { area } else { frame.inner(area) };
        if body.is_empty() {
            return;
        }
        let rows = wrap(&self.text, body.width as usize);
        self.page = body.height as usize;
        self.scroll = self.scroll.min(rows.len().saturating_sub(self.page));
        if !compact {
            let status = if self.finished {
                " ✓ done ".cyan()
            } else if self.text.is_empty() {
                " ○ starting ".yellow()
            } else {
                " ● live ".green()
            };
            let room = (area.width as usize).saturating_sub(status.width() + 4);
            let title = if id.width() + 10 < room {
                Line::from(vec![
                    " leaf ".green().bold(),
                    "· ".dim(),
                    format!("{id} ").bold(),
                ])
            } else if room >= 4 && id.width() > room {
                let prefix: String = id.chars().take(room - 1).collect();
                Line::from(format!(" {prefix}… ").bold())
            } else {
                Line::from(format!(" {id} ").bold())
            };
            if title.width() + status.width() + 2 <= area.width as usize {
                frame = frame.title_top(Line::from(status).right_aligned());
            }
            let mut hint = " q close ";
            if area.width > 22 {
                hint = " q / esc close ";
            }
            if rows.len() > self.page && area.width > 44 {
                hint = " ↑↓ scroll · q / esc close ";
                frame = frame.title_bottom(
                    Line::from(format!(" {} / {} ", self.scroll + self.page, rows.len()))
                        .dim()
                        .right_aligned(),
                );
            }
            f.render_widget(frame.title_top(title).title_bottom(hint.dim()), area);
        }
        let width = rows.iter().map(|row| row.width()).max().unwrap_or(0);
        let x = (body.width as usize).saturating_sub(width) / 2;
        let y = self.page.saturating_sub(rows.len()) / 2;
        for (mut at, text) in body.rows().skip(y).zip(rows.into_iter().skip(self.scroll)) {
            at.x += x as u16;
            at.width -= x as u16;
            f.render_widget(text, at);
        }
    }
}

fn wrap(text: &str, width: usize) -> Vec<&str> {
    let mut rows = Vec::new();
    for line in text.lines() {
        let mut start = 0;
        let mut used = 0;
        for (index, grapheme) in line.grapheme_indices(true) {
            let cells = grapheme.width();
            if used > 0 && used + cells > width {
                rows.push(&line[start..index]);
                start = index;
                used = 0;
            }
            used += cells;
        }
        rows.push(&line[start..]);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use serde_json::json;

    #[test]
    fn limits_apply_to_the_encoded_request_and_to_each_output_line() {
        assert!(matches!(
            request(&["\n".repeat(LIMIT / 2)], &json!({})),
            Err(Failed::Request)
        ));
        assert!(matches!(request(&[], &json!([])), Err(Failed::Settings)));
        let mut endless = BufReader::new(io::repeat(b'x'));
        assert!(matches!(reply(&mut endless), Err(Failed::Line)));

        let text = "x".repeat(LIMIT - r#"{"text":""}"#.len());
        let lines = format!("{{\"text\":\"{text}\"}}\n{{\"text\":\"two\"}}\n");
        let mut stream = lines.as_bytes();
        let text_of = |s: Option<Snapshot>| s.map(|s| s.text);
        assert_eq!(text_of(reply(&mut stream).unwrap()), Some(text));
        assert_eq!(text_of(reply(&mut stream).unwrap()).as_deref(), Some("two"));
        assert_eq!(reply(&mut stream).unwrap(), None);
    }

    #[test]
    fn only_a_single_text_or_error_string_is_a_reply() {
        for line in [
            "not json",
            "{}",
            r#"{"text":1}"#,
            r#"{"text":"a","text":"b"}"#,
            r#"{"text":"a","error":"b"}"#,
            r#"{"text":"a","command":"b"}"#,
            r#"{"error":"bad"} {}"#,
            r#"{"error":""}"#,
            r#"{"text":"  "}"#,
            r#"{"progress":5}"#,
            r#"{"error":"bad","progress":5}"#,
            r#"{"text":"a","progress":101}"#,
            r#"{"text":"a","progress":-1}"#,
            r#"{"text":"a","progress":2.5}"#,
            r#"{"text":"a","progress":"5"}"#,
        ] {
            assert!(reply(&mut line.as_bytes()).is_err(), "{line}");
        }
        assert!(reply(&mut &b"\xff\n"[..]).is_err());
        assert_eq!(
            reply(&mut &br#"{"text":"half","progress":50}"#[..]).unwrap(),
            Some(Snapshot {
                text: "half".into(),
                progress: Some(50)
            })
        );
    }

    #[test]
    fn rex_sees_the_extension_working_with_its_progress_then_done() {
        let decode = |sequence: &str, key: &str| {
            let value = sequence
                .trim_start_matches("\x1b]7501;")
                .trim_end_matches("\x1b\\")
                .split(':')
                .find_map(|pair| pair.strip_prefix(&format!("{key}=")))
                .map(str::to_owned);
            value.map(|v| {
                use base64::Engine;
                let bytes = base64::engine::general_purpose::STANDARD.decode(v).unwrap();
                String::from_utf8(bytes).unwrap()
            })
        };
        let status = Status::new("ytdl", false);
        let working = status.sequence(Phase::Working, "\n  Downloading  \n42%", Some(42));
        assert!(
            working.starts_with("\x1b]7501;id=leaf/extension:state=working:progress=42:app=leaf:")
        );
        assert_eq!(decode(&working, "title").as_deref(), Some("ytdl"));
        assert_eq!(decode(&working, "msg").as_deref(), Some("Downloading"));
        let done = status.sequence(Phase::Done, "Saved", Some(100));
        assert!(done.contains(":state=done:app=leaf:"), "{done:?}");
        assert!(
            status
                .sequence(Phase::Error, "x", None)
                .contains(":state=error:")
        );
    }

    #[test]
    fn snapshots_and_diagnostics_cannot_send_terminal_commands() {
        for text in ["\x1b[2J", "\u{9b}2J", "hi\rbye", "\x07"] {
            let line = json!({"text": text}).to_string();
            assert!(matches!(reply(&mut line.as_bytes()), Err(Failed::Controls)));
        }
        let line = json!({"error": format!("\x1b[2J\n{}", "x".repeat(LIMIT / 2))}).to_string();
        let error = reply(&mut line.as_bytes()).unwrap_err().to_string();
        assert!(!error.chars().any(char::is_control));
        assert!(error.len() < 600);
    }

    #[test]
    fn the_view_rewraps_and_clamps_the_scroll_on_resize_or_a_shorter_snapshot() {
        assert_eq!(wrap("a界e\u{301}\nb", 3), ["a界", "e\u{301}", "b"]);
        let mut terminal = Terminal::new(TestBackend::new(60, 6)).unwrap();
        let mut view = View {
            text: "one\ntwo\nthree\nfour\nfive\nsix".into(),
            finished: true,
            ..View::default()
        };
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        view.apply(key(KeyCode::End));
        terminal.draw(|f| view.draw(f, "clock")).unwrap();
        assert_eq!(view.scroll, 2);
        let screen = terminal.backend().to_string();
        for word in ["clock", "done", "six", "scroll"] {
            assert!(screen.contains(word), "{screen}");
        }
        terminal.backend_mut().resize(24, 8);
        terminal.draw(|f| view.draw(f, "clock")).unwrap();
        assert_eq!(view.scroll, 0);
        assert!(terminal.backend().to_string().contains("one"));
        view.apply(key(KeyCode::Down));
        view.text = "one".into();
        terminal.draw(|f| view.draw(f, "clock")).unwrap();
        assert_eq!(view.scroll, 0);
        assert!(!terminal.backend().to_string().contains("six"));
        assert!(!view.apply(key(KeyCode::Char('q'))));
        assert!(!view.apply(key(KeyCode::Esc)));
        assert!(!view.apply(Event::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        ))));
    }

    #[cfg(unix)]
    fn script(body: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("my extension");
        std::fs::write(dir.path().join("body.sh"), body).unwrap();
        let launcher =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/extension.sh");
        std::os::unix::fs::symlink(launcher, &path).unwrap();
        (dir, path)
    }

    #[cfg(unix)]
    #[test]
    fn the_program_gets_one_line_then_eof_in_its_own_directory() {
        let (dir, path) = script(
            r#"test "$#" = 0 && test "$PATH" = /usr/bin:/bin || exit 2
test -z "${HOME+x}${USER+x}${SSH_AUTH_SOCK+x}" || exit 3
IFS= read -r input || exit 4
if IFS= read -r extra; then exit 5; fi
printf '%s' "$input" > request
printf '%s\n' '{"text":"first"}' '{"text":"second"}'
exec sleep 30"#,
        );
        let args = ["$(exit 1)".into(), "one\ntwo".into()];
        let settings = json!({"city":"東京"});
        let extension = Extension::start(&path, &args, &settings).unwrap();
        let started = Instant::now();
        assert_eq!(extension.first().unwrap(), "first");
        assert!(started.elapsed() < STARTUP);
        let bytes = std::fs::read(dir.path().join("request")).unwrap();
        let sent: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(sent, json!({"api":1,"args":args,"settings":settings}));
    }

    #[cfg(unix)]
    #[test]
    fn spawn_failures_bad_output_crashes_and_empty_runs_are_errors() {
        let settings = json!({});
        assert!(matches!(
            Extension::start(Path::new("sh"), &[], &settings),
            Err(Failed::Path)
        ));
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            Extension::start(&dir.path().join("missing"), &[], &settings),
            Err(Failed::Start(_))
        ));
        for (body, reason) in [
            ("exit 0", "no text"),
            ("exit 9", "exit status: 9"),
            ("echo invalid", "invalid output"),
            (r#"echo '{"error":"bad city"}'; exit 2"#, "bad city"),
        ] {
            let (_dir, path) = script(body);
            let result = Extension::start(&path, &[], &settings).unwrap().first();
            let error = result.unwrap_err().to_string();
            assert!(error.contains(reason), "{error}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_program_that_never_reads_or_replies_times_out_and_is_reaped() {
        let (_dir, path) = script("exec sleep 30");
        let mut extension =
            Extension::start(&path, &["x".repeat(LIMIT - 100)], &json!({})).unwrap();
        let pid = extension.child.id() as libc::pid_t;
        extension.deadline = Some(Instant::now() + Duration::from_millis(100));
        let started = Instant::now();
        assert!(matches!(extension.first(), Err(Failed::Timeout)));
        assert!(started.elapsed() < STARTUP);
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    }

    #[cfg(unix)]
    #[test]
    fn the_last_frame_survives_a_successful_exit_even_if_a_helper_inherits_stdout() {
        let (_dir, path) = script(
            r#"printf '%s\n' '{"text":"first"}' '{"text":"last"}'
sleep 30 &"#,
        );
        let mut extension = Extension::start(&path, &[], &json!({})).unwrap();
        let started = Instant::now();
        let mut frames = Vec::new();
        loop {
            assert!(started.elapsed() < STARTUP);
            match extension.update().unwrap() {
                Update::Waiting => thread::sleep(FRAME),
                Update::Text(snapshot) => frames.push(snapshot.text),
                Update::Finished => break,
            }
        }
        assert_eq!(frames, ["first", "last"]);
    }
}
