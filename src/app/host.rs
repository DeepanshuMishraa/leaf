//! The CLI and per-pane control socket for Leaf's native app helper.

use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, ChildStdout, Command, Stdio};
use std::time::Duration;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::helper::{self, Part};
use crate::simsnap::{self, Detail, Snapshot, Tree};

const HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/leaf-app-host"));
const SOCKET: &str = "control";
const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_REQUEST: u64 = 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
    #[error("{0}")]
    Message(String),
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("couldn't read the app preview's message ({0})")]
    Json(#[from] serde_json::Error),
}

impl From<String> for Error {
    fn from(message: String) -> Self {
        Self::Message(message)
    }
}

impl From<&str> for Error {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Serialize)]
struct Open {
    target: String,
    build: Option<String>,
    watch: Option<PathBuf>,
}

impl Open {
    fn parse(args: &[String]) -> Result<Self> {
        let mut target = None;
        let mut build = None;
        let mut watch = None;
        let mut args = args.iter();
        while let Some(word) = args.next() {
            match word.as_str() {
                "--build" if build.is_none() => build = Some(option_value(word, &mut args)?),
                "--watch" if watch.is_none() => watch = Some(option_value(word, &mut args)?),
                "--" if target.is_none() => {
                    target = args.next().cloned();
                    if args.next().is_some() {
                        return Err("pass one app path or bundle ID to `leaf app open`.".into());
                    }
                }
                word if !word.starts_with('-') && target.is_none() => {
                    target = Some(word.to_owned())
                }
                _ => {
                    return Err(
                        format!("unexpected argument {word:?}. Run `leaf app help`.").into(),
                    );
                }
            }
        }
        let target = target
            .filter(|target| !target.is_empty())
            .ok_or("pass an app path or bundle ID to `leaf app open`.")?;
        if watch.is_some() && build.is_none() {
            return Err("--watch requires --build. Run `leaf app help`.".into());
        }
        let watch = watch
            .map(|path| {
                fs::canonicalize(&path)
                    .ok()
                    .filter(|path| path.is_dir())
                    .ok_or_else(|| format!("watch directory {path:?} doesn't exist."))
            })
            .transpose()?;
        Ok(Self {
            target,
            build,
            watch,
        })
    }
}

fn option_value(flag: &str, args: &mut std::slice::Iter<'_, String>) -> Result<String> {
    args.next()
        .filter(|value| !value.is_empty())
        .cloned()
        .ok_or_else(|| Error::from(format!("{flag} needs a value. Run `leaf app help`.")))
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Drive {
    Snapshot { interactive: bool, diff: bool },
    Tap { reference: u32 },
    Fill { reference: u32, text: String },
    Screenshot,
    Relaunch,
}

impl Drive {
    fn parse(args: &[String]) -> Result<(Self, Option<String>, Option<PathBuf>)> {
        let (command, rest) = args.split_first().ok_or("run `leaf app help`.")?;
        let mut pane = None;
        let mut positional = Vec::new();
        let mut interactive = false;
        let mut diff = false;
        let mut flags = true;
        let mut rest = rest.iter();
        while let Some(word) = rest.next() {
            match (flags, word.as_str()) {
                (true, "--") => flags = false,
                (true, "--pane") if pane.is_none() => pane = Some(option_value(word, &mut rest)?),
                (true, "-i") if command == "snapshot" => interactive = true,
                (true, "--diff") if command == "snapshot" => diff = true,
                (true, word) if word.starts_with('-') => {
                    return Err(
                        format!("unexpected argument {word:?}. Run `leaf app help`.").into(),
                    );
                }
                _ => positional.push(word.as_str()),
            }
        }
        let reference = |text| {
            simsnap::parse_ref(text).ok_or("expected a ref like @e3 from `leaf app snapshot -i`.")
        };
        let (drive, path) = match (command.as_str(), positional.as_slice()) {
            ("snapshot", []) => (Self::Snapshot { interactive, diff }, None),
            ("tap", [target]) => (
                Self::Tap {
                    reference: reference(target)?,
                },
                None,
            ),
            ("fill", [target, text]) => (
                Self::Fill {
                    reference: reference(target)?,
                    text: (*text).to_owned(),
                },
                None,
            ),
            ("screenshot", []) => (Self::Screenshot, None),
            ("screenshot", [path]) => (Self::Screenshot, Some(PathBuf::from(path))),
            ("relaunch", []) => (Self::Relaunch, None),
            _ => return Err("run `leaf app help` for the preview commands.".into()),
        };
        Ok((drive, pane, path))
    }
}

#[derive(Serialize, Deserialize)]
struct Pane {
    id: String,
    session: String,
    target: String,
}

fn cache() -> Result<PathBuf> {
    Ok(PathBuf::from(env::var_os("HOME").ok_or("HOME is unset.")?).join("Library/Caches/leaf"))
}

fn private_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(path)
}

fn preview_dir() -> Result<PathBuf> {
    Ok(cache()?.join("app"))
}

fn app_panes() -> Result<Vec<(Pane, PathBuf)>> {
    let dir = preview_dir()?;
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut panes = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let socket = path.join(SOCKET);
        let Ok(data) = fs::read(path.join("pane.json")) else {
            continue;
        };
        let Ok(pane) = serde_json::from_slice::<Pane>(&data) else {
            continue;
        };
        if UnixStream::connect(&socket).is_ok() {
            panes.push((pane, socket));
        }
    }
    panes.sort_by(|(left, _), (right, _)| left.id.cmp(&right.id));
    Ok(panes)
}

fn select_pane(named: Option<String>) -> Result<(Pane, PathBuf)> {
    let session = env::var("REX_SESSION")
        .ok()
        .filter(|value| !value.is_empty());
    let mut panes = app_panes()?;
    if let Some(id) = named {
        return panes
            .into_iter()
            .find(|(pane, _)| pane.id == id)
            .ok_or_else(|| {
                format!("app pane {id:?} is closed. Run `leaf app list` for open panes.").into()
            });
    }
    if let Some(session) = session {
        panes.retain(|(pane, _)| pane.session == session);
    }
    if panes.len() == 1 {
        return Ok(panes.remove(0));
    }
    if panes.is_empty() {
        return Err(
            "no app preview is open here. Run `leaf app open <App.app>` in a Rex pane.".into(),
        );
    }
    Err("several app previews are open. Run `leaf app list`, then pass --pane <id>.".into())
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reply {
    Ok(Value),
    Failed { message: String },
}

impl Reply {
    fn value(self) -> Result<Value> {
        match self {
            Self::Ok(value) => Ok(value),
            Self::Failed { message } => Err(message.into()),
        }
    }
}

fn send<T: Serialize>(writer: &mut impl Write, request: &T) -> Result<()> {
    serde_json::to_writer(&mut *writer, request)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

fn read<T: for<'a> Deserialize<'a>>(reader: &mut impl BufRead, limit: u64) -> Result<T> {
    let mut line = Vec::new();
    reader.take(limit).read_until(b'\n', &mut line)?;
    if line.last() != Some(&b'\n') {
        return Err("the app preview connection closed before answering.".into());
    }
    Ok(serde_json::from_slice(&line)?)
}

struct Host {
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    snapshot: Snapshot,
    window: Option<u32>,
}

#[derive(Deserialize)]
struct Reading {
    token: u64,
    window: u32,
    #[serde(flatten)]
    tree: Tree,
}

impl Host {
    fn request(&mut self, command: &Value) -> Result<Value> {
        send(&mut self.input, command)?;
        read::<Reply>(&mut self.output, 32 * 1024 * 1024)?.value()
    }

    fn tree(&mut self) -> Result<Reading> {
        Ok(serde_json::from_value(
            self.request(&json!({"action": "snapshot"}))?,
        )?)
    }

    fn drive(&mut self, command: Drive) -> Result<Value> {
        match command {
            Drive::Snapshot { interactive, diff } => {
                let detail = if interactive {
                    Detail::Interactive
                } else {
                    Detail::Full
                };
                let reading = self.tree()?;
                if self.window != Some(reading.window) {
                    self.snapshot.entries.clear();
                }
                self.window = Some(reading.window);
                let new = reading.tree.snapshot(&self.snapshot, detail);
                let text = if diff && !self.snapshot.text.is_empty() {
                    new.diff(&self.snapshot)
                } else {
                    new.text.clone()
                };
                self.snapshot = new;
                Ok(json!(text))
            }
            Drive::Tap { reference } => self.act(reference, None),
            Drive::Fill { reference, text } => self.act(reference, Some(text)),
            Drive::Relaunch => self.request(&json!({"action": "relaunch"})),
            Drive::Screenshot => self.request(&json!({"action": "screenshot"})),
        }
    }

    fn act(&mut self, reference: u32, text: Option<String>) -> Result<Value> {
        let reading = self.tree()?;
        if self.window != Some(reading.window) {
            return Err(
                "the preview is showing a different app window. Run `leaf app snapshot -i` again."
                    .into(),
            );
        }
        let tree = &reading.tree;
        let element = tree.resolve(&self.snapshot, reference).map_err(|_| {
            format!("@e{reference} is no longer identifiable in this window. Run `leaf app snapshot -i` and try again.")
        })?;
        if element.disabled {
            return Err(format!("@e{reference} is disabled.").into());
        }
        let index = tree
            .elements
            .iter()
            .position(|entry| std::ptr::eq(entry, element))
            .ok_or("the app preview couldn't identify that element.")?;
        self.request(
            &json!({"action": "element", "token": reading.token, "index": index, "text": text}),
        )
    }

    fn serve(mut self, listener: UnixListener) {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
            let mut reader = BufReader::new(&stream);
            // Discovery connects without sending a command.
            if reader.fill_buf().map_or(true, |bytes| bytes.is_empty()) {
                continue;
            }
            let result = read(&mut reader, MAX_REQUEST).and_then(|request| self.drive(request));
            let reply = match result {
                Ok(value) => Reply::Ok(value),
                Err(error) => Reply::Failed {
                    message: error.to_string(),
                },
            };
            let _ = send(&mut stream, &reply);
        }
    }
}

fn helper() -> Result<PathBuf> {
    if HELPER.is_empty() {
        return Err("this build has no macOS app helper. Install Apple's Command Line Tools and rebuild Leaf.".into());
    }
    if helper::macos_version().is_some_and(|(major, _)| major < 13) {
        return Err("app previews need macOS 13 or later.".into());
    }
    let name = "leaf-app-host";
    Ok(helper::unpack(
        "app-host",
        "macOS app preview",
        &[Part {
            name,
            bytes: HELPER,
            mode: 0o755,
        }],
    )?
    .join(name))
}

fn open(options: Open) -> Result<()> {
    let block =
        crate::agent::rex_block().ok_or("open the macOS app preview in a local Rex pane.")?;
    let session = crate::agent::rex_session_api_id()
        .map_err(|error| format!("couldn't find this pane's Rex session: {error}"))?;
    let executable = helper()?;
    let rex = crate::agent::rex_program()?;
    let root = preview_dir()?;
    private_dir(&root)?;
    let folder = tempfile::Builder::new().prefix("p").tempdir_in(root)?;
    let id = folder
        .path()
        .file_name()
        .ok_or("couldn't name the preview pane.")?
        .to_string_lossy()
        .into_owned();
    let listener = UnixListener::bind(folder.path().join(SOCKET))?;
    let pane = Pane {
        id,
        session,
        target: options.target.clone(),
    };
    fs::write(folder.path().join("pane.json"), serde_json::to_vec(&pane)?)?;
    let mut child = Command::new(&executable)
        .arg(serde_json::to_string(&options)?)
        .env("REX_SESSION", &pane.session)
        .env("REX_BLOCK", block)
        .env("LEAF_REX", rex)
        .env("LEAF_APP_PANE", &pane.id)
        .env("LEAF_APP_LEAF", env::current_exe()?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| format!("couldn't start {} ({error}).", executable.display()))?;
    let input = child.stdin.take().expect("piped helper input");
    let output = BufReader::new(child.stdout.take().expect("piped helper output"));
    let host = Host {
        input,
        output,
        snapshot: Snapshot::default(),
        window: None,
    };
    std::thread::spawn(move || host.serve(listener));
    println!(
        "App preview {}. Agents can use `leaf app snapshot -i --pane {}`.",
        pane.target, pane.id
    );
    let status = child.wait()?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("the app preview stopped ({status}).").into())
    }
}

fn screenshot(encoded: &str, path: Option<PathBuf>) -> Result<PathBuf> {
    let png = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|error| format!("the preview returned invalid screenshot data ({error})."))?;
    if let Some(path) = path {
        fs::write(&path, png)?;
        return Ok(fs::canonicalize(&path).unwrap_or(path));
    }
    let folder = cache()?.join("app-shots");
    private_dir(&folder)?;
    let mut file = tempfile::Builder::new()
        .prefix("app-")
        .suffix(".png")
        .tempfile_in(folder)?;
    file.write_all(&png)?;
    let (_, path) = file.keep().map_err(|error| error.error)?;
    Ok(path)
}

#[derive(Deserialize)]
struct Ask {
    pane: String,
    app: String,
    screenshot: PathBuf,
    region: Option<[u32; 4]>,
    question: String,
}

fn deliver(mut ask: Ask) -> Result<()> {
    if ask.question.trim().is_empty() {
        ask.question =
            "Explain what is on this part of the screen and where it comes from in the code."
                .into();
    }
    let mut prompt = format!(
        "From the macOS app {} open in Leaf. A screenshot of its window is at {}.\n",
        ask.app,
        ask.screenshot.display(),
    );
    if let Some([x, y, width, height]) = ask.region {
        prompt.push_str(&format!("The person marked x {x}, y {y}, width {width}, height {height}, in screenshot pixels from the top left.\n"));
    }
    prompt.push_str(&format!(
        "Use `leaf app snapshot -i --pane {}` to inspect the window.\n\n{}",
        ask.pane, ask.question
    ));
    let agent = crate::agent::deliver(&prompt)
        .map_err(|error| format!("{error} Screenshot saved at {}.", ask.screenshot.display()))?;
    println!("Sent to {}.", agent.command);
    Ok(())
}

pub(super) fn run(args: &[String]) -> Result<()> {
    match args {
        [open_command, rest @ ..] if open_command == "open" => return open(Open::parse(rest)?),
        [list] if list == "list" => {
            for (pane, _) in app_panes()? {
                println!("{}\t{}", pane.id, pane.target);
            }
            return Ok(());
        }
        [targets] if targets == "--targets" => {
            let status = Command::new(helper()?).arg("--targets").status()?;
            return if status.success() {
                Ok(())
            } else {
                Err("couldn't list running Mac apps.".into())
            };
        }
        [deliver_command] if deliver_command == "--deliver" => {
            let ask = read(&mut io::stdin().lock(), MAX_REQUEST)?;
            return deliver(ask);
        }
        _ => {}
    }
    let (command, pane, path) = Drive::parse(args)?;
    let (_, socket) = select_pane(pane)?;
    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    send(&mut stream, &command)?;
    let reply = read::<Reply>(&mut BufReader::new(stream), 32 * 1024 * 1024)?.value()?;
    match command {
        Drive::Screenshot => {
            let encoded = reply
                .as_str()
                .ok_or("the app preview didn't return a screenshot.")?;
            println!("{}", screenshot(encoded, path)?.display());
        }
        _ => {
            if let Some(text) = reply.as_str() {
                print!("{text}");
            }
        }
    }
    Ok(())
}
