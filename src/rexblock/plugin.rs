//! Rex 1.1 external block protocol: JSON on the control pipes, one separate stream per view.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{CREATOR, SNAPSHOT, VIEWS, terminal};

const REVISION: u64 = 77;

fn creator() -> Value {
    let flavors: Vec<_> = VIEWS.iter().map(|(name, description)| json!({
        "name":name, "title":format!("Leaf: {name}"), "description":description, "ui":["terminal"],
        "options_schema":{
            "type":"object","additionalProperties":false,
            "properties":{
                "cwd":{"type":"string","description":"Working directory on the session host."},
                "args":{"type":"array","items":{"type":"string"},"description":"Arguments after the view name."},
                "live":{"type":"boolean","description":"Attach a foreground Leaf command."},
                "transient":{"type":"boolean","description":"Do not reopen this view on restore."}
            }
        }
    })).collect();
    json!({
        "name":CREATOR, "title":"Leaf", "description":"Read, review and edit in Leaf.",
        "flavors":flavors,
        "api":{"methods":{
            "leaf_context":{"description":"Identify the Leaf view and its working directory.",
                "input_schema":{"type":"object"},"output_schema":{"type":"object"}},
            "reader_command":{"description":"Control a document or diff: play, stop, faster, slower, next, previous, voices, voice NAME, ask [QUESTION] or quit.",
                "input_schema":{"type":"object","properties":{"command":{"type":"string"}},"required":["command"],"additionalProperties":false},
                "output_schema":{"type":"object"}}
        },"events":{}}
    })
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Options {
    args: Vec<String>,
    cwd: Option<PathBuf>,
    live: bool,
    transient: bool,
}

fn connect(listener: UnixListener, mut rex: UnixStream, size: terminal::Size) -> io::Result<()> {
    let deadline = std::time::Instant::now() + Duration::from_secs(6);
    let mut cli = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    && std::time::Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(e),
        }
    };
    drop(listener);
    cli.set_nonblocking(false)?;
    size.send(&cli)?;
    let mut from = cli.try_clone()?;
    let mut to = rex.try_clone()?;
    thread::spawn(move || {
        let _ = io::copy(&mut from, &mut to);
        let _ = to.shutdown(Shutdown::Both);
    });
    let _ = io::copy(&mut rex, &mut cli);
    let _ = cli.shutdown(Shutdown::Both);
    Ok(())
}

struct Block {
    name: String,
    args: Vec<String>,
    cwd: PathBuf,
    session: String,
    dir: tempfile::TempDir,
    pending: Option<UnixListener>,
    stream: Option<(u64, UnixStream)>,
}

impl Drop for Block {
    fn drop(&mut self) {
        if let Some((_, stream)) = self.stream.take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

fn field<'a>(m: &'a Value, key: &str) -> io::Result<&'a str> {
    m[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| io::Error::other(format!("missing {key}")))
}

impl Block {
    fn new(m: &Value) -> io::Result<Self> {
        let name = field(m, "flavor")?;
        let options: Options = if m["options"].is_null() {
            Options::default()
        } else {
            serde_json::from_value(m["options"].clone())?
        };
        let verb = match name {
            "preview" => "--rex-link-preview",
            "question" => "--browser-question",
            _ => name,
        };
        let mut args = vec![verb.to_owned()];
        args.extend(options.args);
        let restoring = m["type"] == "block.restore";
        let live = options.live && !restoring;
        if !VIEWS.iter().any(|(id, _)| *id == name)
            || !super::public_args(&args)
            || (!live && super::view(&args).is_none_or(|(id, _)| id != name))
        {
            return Err(io::Error::other("not an interactive Leaf view"));
        }
        if restoring && (options.transient || !super::resumable(&args)) {
            return Err(io::Error::other("this Leaf view doesn't resume"));
        }
        if restoring && let Some(dir) = m["dir"].as_str() {
            let path = Path::new(dir).join(SNAPSHOT);
            if path.is_file() {
                let saved: Vec<String> = serde_json::from_reader(File::open(path)?)?;
                if !matches!(name, "open" | "docs" | "board")
                    || !super::resumable(&saved)
                    || super::view(&saved).is_none_or(|(view, _)| view != name)
                {
                    return Err(io::Error::other("invalid Leaf snapshot"));
                }
                args = saved;
            }
        }
        let cwd = options.cwd.unwrap_or(std::env::current_dir()?);
        if !cwd.is_absolute() || !cwd.is_dir() {
            return Err(io::Error::other(
                "cwd must name a directory on the session host",
            ));
        }
        let dir = tempfile::Builder::new()
            .prefix("leaf-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")?;
        let pending = if live {
            let listener = UnixListener::bind(dir.path().join("view"))?;
            listener.set_nonblocking(true)?;
            Some(listener)
        } else {
            None
        };
        Ok(Self {
            name: name.to_owned(),
            args,
            cwd,
            session: field(m, "session_id")?.to_owned(),
            dir,
            pending,
            stream: None,
        })
    }

    fn context(&self) -> Value {
        let socket = self.dir.path().join("view");
        json!({"view":self.name, "cwd":self.cwd, "reader":self.reader(),
            "socket":socket.exists().then_some(socket)})
    }

    fn snapshot(&self, dir: &Path) -> io::Result<()> {
        let path = self.dir.path().join(SNAPSHOT);
        if path.exists() && matches!(self.name.as_str(), "open" | "docs" | "board") {
            std::fs::copy(path, dir.join(SNAPSHOT))?;
        }
        Ok(())
    }

    fn reader(&self) -> Option<&'static str> {
        ["document", "diff"]
            .into_iter()
            .find(|name| self.dir.path().join(name).exists())
    }

    fn call(&self, m: &Value) -> io::Result<Value> {
        match field(m, "method")? {
            "leaf_context" => Ok(self.context()),
            "reader_command" => {
                let name = self
                    .reader()
                    .ok_or(io::Error::other("no document or diff is open"))?;
                let line = field(&m["args"], "command")?;
                if line.len() > crate::remote::LONGEST || line.chars().any(char::is_control) {
                    return Err(io::Error::other("invalid reader command"));
                }
                let command = crate::remote::Command::parse(line).map_err(io::Error::other)?;
                if name == "diff"
                    && !matches!(
                        command,
                        crate::remote::Command::Ask(_) | crate::remote::Command::Quit
                    )
                {
                    return Err(io::Error::other("only ask and quit apply to a diff"));
                }
                let socket = UnixDatagram::unbound()?;
                socket.set_nonblocking(true)?;
                socket.send_to(line.as_bytes(), self.dir.path().join(name))?;
                Ok(json!({}))
            }
            _ => Err(io::Error::other("unknown Leaf method")),
        }
    }

    fn open(&mut self, m: &Value, endpoint: &str) -> io::Result<()> {
        if self.stream.is_some() {
            return Err(io::Error::other("Leaf already has a terminal surface"));
        }
        let id = field(m, "block_id")?.to_owned();
        let stream_id = m["stream_id"]
            .as_u64()
            .ok_or(io::Error::other("missing stream_id"))?;
        let token = URL_SAFE_NO_PAD
            .decode(field(m, "token")?)
            .map_err(io::Error::other)?;
        let size = terminal::Size::read(&m["size"])?;
        let mut stream = UnixStream::connect(endpoint)?;
        stream.write_all(&[1])?;
        stream.write_all(&token)?;
        let mut cmd =
            terminal::command(&id, &self.session, &self.args, &self.cwd, self.dir.path())?;
        if let Some(env) = m["env"].as_array() {
            for entry in env {
                if let Some((key @ ("TERM" | "COLORTERM"), value)) =
                    entry.as_str().and_then(|s| s.split_once('='))
                {
                    cmd.env(key, value);
                }
            }
        }
        self.stream = Some((stream_id, stream.try_clone()?));
        let pending = self.pending.take();
        thread::spawn(move || {
            if let Some(client) = pending {
                if connect(client, stream, size).is_err() {
                    super::close(&id);
                }
            } else if !matches!(terminal::run(cmd, stream, size), Ok(None)) {
                super::close(&id);
            }
        });
        Ok(())
    }
}

#[derive(Default)]
struct Plugin {
    endpoint: String,
    blocks: HashMap<String, Block>,
    resume: bool,
}

impl Plugin {
    fn request(&mut self, m: &Value) -> io::Result<Value> {
        let block = m["block_id"].as_str().unwrap_or_default();
        match field(m, "type")? {
            "block.restore" if !self.resume => {
                return Err(io::Error::other("Leaf resume is disabled"));
            }
            "block.create" | "block.restore" => {
                self.blocks
                    .insert(field(m, "block_id")?.to_owned(), Block::new(m)?);
            }
            "block.close" => {
                self.blocks.remove(block);
            }
            "terminal.open" => {
                self.blocks
                    .get_mut(block)
                    .ok_or(io::Error::other("unknown Leaf block"))?
                    .open(m, &self.endpoint)?;
            }
            "block.call" => {
                return self
                    .blocks
                    .get(block)
                    .ok_or(io::Error::other("unknown Leaf block"))?
                    .call(m);
            }
            "data.cancel" => {
                if let Some(view) = self.blocks.get_mut(block)
                    && let Some((_, stream)) = view.stream.take_if(|(id, _)| m["stream_id"] == *id)
                {
                    let _ = stream.shutdown(Shutdown::Both);
                }
            }
            "block.snapshot" if self.resume => {
                self.blocks
                    .get(block)
                    .ok_or(io::Error::other("unknown Leaf block"))?
                    .snapshot(Path::new(field(m, "dir")?))?;
            }
            "ping" | "block.snapshot" => {}
            _ => return Err(io::Error::other("unsupported Leaf block request")),
        }
        Ok(Value::Null)
    }

    fn process(&mut self, m: Value) -> io::Result<Option<Value>> {
        match field(&m, "type")? {
            "hello" => {
                self.endpoint = field(&m, "data_endpoint")?.to_owned();
                let revision = m["api_revision"].as_u64().unwrap_or_default().min(REVISION);
                if revision < 72 || m["api_min_revision"].as_u64().unwrap_or_default() > revision {
                    return Err(io::Error::other("incompatible Rex plugin revision"));
                }
                Ok(Some(
                    json!({"type":"welcome","version":env!("CARGO_PKG_VERSION"),
                    "api_revision":revision, "creators":[creator()]}),
                ))
            }
            "block.event" => {
                if m["event"]["type"] == "session_attached"
                    && let Some(view) = self.blocks.get_mut(field(&m, "block_id")?)
                {
                    view.session = field(&m["event"]["payload"], "session_id")?.into();
                }
                Ok(Some(
                    json!({"type":"ack", "block_id":m["block_id"], "seq":m["seq"]}),
                ))
            }
            "shutdown" => Ok(Some(json!({"type":"bye","reason":"shutdown"}))),
            "reply" => Ok(None),
            _ => {
                let result = self.request(&m);
                if m["id"].is_null() {
                    return Ok(None);
                }
                let mut reply = json!({"type":"reply","id":m["id"]});
                match result {
                    Ok(Value::Null) => {}
                    Ok(value) => reply["result"] = value,
                    Err(error) => {
                        reply["error"] = json!({"code":"bad_request","message":error.to_string()})
                    }
                }
                Ok(Some(reply))
            }
        }
    }
}

pub(super) fn run(resume: bool) -> io::Result<()> {
    let pipes = std::env::var("REX_PLUGIN_PIPES").map_err(io::Error::other)?;
    let (input, output) = pipes
        .split_once(',')
        .ok_or(io::Error::other("missing Rex control pipes"))?;
    let pipe = |fd: &str, write: bool| {
        let fd: i32 = fd.parse().map_err(io::Error::other)?;
        if fd < 3 || unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::other("bad Rex control pipe"));
        }
        File::options()
            .read(!write)
            .write(write)
            .open(format!("/dev/fd/{fd}"))
    };
    let input = pipe(input, false)?;
    let mut output = pipe(output, true)?;
    let mut plugin = Plugin {
        resume,
        ..Plugin::default()
    };
    for line in BufReader::new(input).lines() {
        if let Some(msg) = plugin.process(serde_json::from_str(&line?)?)? {
            writeln!(output, "{msg}")?;
            if msg["type"] == "bye" {
                break;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create(name: &str, args: &[&str]) -> Value {
        json!({"type":"block.create", "block_id":"b", "session_id":"s",
            "flavor":name, "options":{"args":args}})
    }

    #[test]
    fn protocol_negotiates_and_cleans_up_each_block() {
        let mut plugin = Plugin::default();
        let mut hello = json!({"type":"hello","api_revision":80,"api_min_revision":72,"data_endpoint":"socket"});
        let welcome = plugin.process(hello.clone()).unwrap().unwrap();
        assert_eq!(welcome["api_revision"], REVISION);
        assert_eq!(
            welcome["creators"][0]["flavors"].as_array().unwrap().len(),
            VIEWS.len()
        );
        hello["api_min_revision"] = (REVISION + 1).into();
        assert!(plugin.process(hello).is_err());
        let mut request = create("open", &[]);
        request["options"]["live"] = true.into();
        plugin.request(&request).unwrap();
        let block = &plugin.blocks["b"];
        let dir = block.dir.path().to_owned();
        assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o077, 0);
        assert!(dir.join("view").exists());
        let event = json!({"type":"block.event","block_id":"b","seq":8,
            "event":{"type":"session_attached","payload":{"session_id":"s2"}}});
        assert_eq!(plugin.process(event).unwrap().unwrap()["seq"], 8);
        assert_eq!(plugin.blocks["b"].session, "s2");
        plugin
            .request(&json!({"type":"block.close","block_id":"b"}))
            .unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn the_question_panel_attaches_privately_and_cannot_be_restored() {
        let cwd = std::env::current_dir().unwrap();
        let layout = crate::rexblock::live_layout("question", None, "Ask about element", &cwd);
        let mut request = create("question", &[]);
        request["options"] = layout["block"]["options"].clone();
        assert_eq!(
            request["options"],
            json!({"args":[], "cwd":cwd, "live":true, "transient":true})
        );
        let block = Block::new(&request).unwrap();
        let context = block.context();
        let _client = UnixStream::connect(context["socket"].as_str().unwrap()).unwrap();
        let _connection = block.pending.as_ref().unwrap().accept().unwrap();
        request["type"] = "block.restore".into();
        assert!(Block::new(&request).is_err());
    }

    #[test]
    fn method_delivery_is_scoped_to_the_open_reader() {
        let block = Block::new(&create("diff", &[])).unwrap();
        let call =
            |line: &str| block.call(&json!({"method":"reader_command","args":{"command":line}}));
        assert!(call("quit").is_err());
        let inbox = UnixDatagram::bind(block.dir.path().join("diff")).unwrap();
        inbox.set_nonblocking(true).unwrap();
        assert_eq!(block.context()["reader"], "diff");
        for bad in [
            "stop",
            "quit\n",
            "type",
            "ask \x1b[24~",
            &"a".repeat(crate::remote::LONGEST + 1),
        ] {
            assert!(call(bad).is_err());
        }
        call("ask why?").unwrap();
        let mut bytes = [0; 64];
        let count = inbox.recv(&mut bytes).unwrap();
        assert_eq!(&bytes[..count], b"ask why?");
    }

    #[test]
    fn restores_a_refined_view_but_not_side_effects_or_credentials() {
        let mut request = create("board", &[]);
        let block = Block::new(&request).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            block.dir.path().join(SNAPSHOT),
            br#"["board","saved.excalidraw"]"#,
        )
        .unwrap();
        block.snapshot(dir.path()).unwrap();
        request["type"] = "block.restore".into();
        request["dir"] = json!(dir.path());
        assert!(Plugin::default().request(&request).is_err());
        assert_eq!(
            Block::new(&request).unwrap().args,
            ["board", "saved.excalidraw"]
        );
        for args in [
            json!(["board", "a", "--export", "b"]),
            json!(["open", "other"]),
            json!(["board", "postgres://localhost/db"]),
        ] {
            std::fs::write(dir.path().join(SNAPSHOT), args.to_string()).unwrap();
            assert!(Block::new(&request).is_err());
        }
        for (name, args) in [
            ("git", &["status"][..]),
            ("extension", &["install", "clock"]),
            ("open", &["--database-url"]),
            ("unknown", &[]),
        ] {
            assert!(Block::new(&create(name, args)).is_err());
        }
        let mut plan = create("plan", &["sample.md"]);
        plan["type"] = "block.restore".into();
        assert!(Block::new(&plan).is_err());
    }
}
