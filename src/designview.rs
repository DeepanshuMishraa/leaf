//! `leaf design`: the design canvas pane and the commands around it.
//!
//! The canvas is a page of leaf's own (`src/design/canvas.html`) shown by the
//! WebKit helper in design mode, drawn into the pane by `browserview`. The
//! page asks this process for the design and gets the `.leaf` file's source
//! back. A request waits until the file changes, so an agent's edits show as
//! soon as they're written. Comments the person writes come back here to be
//! kept (`designnotes`) and, on `S`, sent to the agent in one message.
//!
//! Run by an agent (no terminal), `leaf design` opens the pane beside it and
//! returns at once, or says the design is already open there.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::design::{self, Design};
use crate::designnotes::{self, Comment, Notes};

const CANVAS: &str = include_str!("design/canvas.html");

/// How long a request for changes waits before answering that nothing changed.
const WAIT: Duration = Duration::from_secs(25);
/// How often the file is looked at while waiting.
const LOOK: Duration = Duration::from_millis(100);

pub const USAGE: &str = "Usage: leaf design <file.leaf>              open the design canvas
       leaf design new <file.leaf> [--title <name>]   start a design with tokens and two artboards
       leaf design check <file.leaf>        list the artboards and tokens, and what's wrong
       leaf design tree <file.leaf> [artboard]   outline an artboard's layers
       leaf design comments <file.leaf> [--json]   print the comments written on the canvas
       leaf design shot <file.leaf> [artboard] [-o out.png]   save artboards as PNG (macOS)
       leaf design shot <file.leaf> --canvas [--light | --dark] [-o out.png]   save the whole canvas

A .leaf file is HTML: tokens in <style data-leaf-tokens>, shared CSS in other
head styles, and one <leaf-artboard id width [height] [name] [group]> per
artboard. The canvas shows it live. Click a layer to inspect it, press c to
comment on it and S to send every comment to your agent.

Run by an agent inside Rex, tmux or Herdr, `leaf design <file>` opens beside
the agent and returns at once. Comments arrive as the agent's next message.";

/// `leaf design`.
pub fn command(args: &[String]) -> ExitCode {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return if args.is_empty() {
            ExitCode::from(2)
        } else {
            ExitCode::SUCCESS
        };
    }
    let (verb, rest) = match args[0].as_str() {
        verb @ ("new" | "check" | "tree" | "comments" | "shot") => (verb, &args[1..]),
        _ => ("open", args),
    };
    let result = match verb {
        "new" => new(rest),
        "check" => check(rest),
        "tree" => tree(rest),
        "comments" => comments(rest),
        "shot" => shot(rest),
        _ => open(rest),
    };
    match result {
        Ok(code) => code,
        Err(message) => {
            eprintln!("leaf: {message}");
            ExitCode::FAILURE
        }
    }
}

fn one_file(args: &[String], usage: &str) -> Result<PathBuf, String> {
    match args {
        [file] if !file.starts_with('-') => Ok(PathBuf::from(file)),
        _ => Err(format!("usage: {usage}")),
    }
}

/// `leaf design new <file> [--title <name>]`.
fn new(args: &[String]) -> Result<ExitCode, String> {
    let usage = "leaf design new <file.leaf> [--title <name>]";
    let mut file = None;
    let mut title = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--title" => title = Some(args.next().ok_or("--title needs a name")?.clone()),
            other if other.starts_with('-') => return Err(format!("usage: {usage}")),
            other => {
                if file.replace(PathBuf::from(other)).is_some() {
                    return Err(format!("usage: {usage}"));
                }
            }
        }
    }
    let mut file = file.ok_or(format!("usage: {usage}"))?;
    if file.extension().is_none() {
        file.set_extension("leaf");
    }
    if file.exists() {
        return Err(format!(
            "{} already exists, so it was left as it is. Open it with `leaf design {}`, or pick another name.",
            file.display(),
            file.display()
        ));
    }
    let title = title.unwrap_or_else(|| title_from(&file));
    if let Some(dir) = file.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("couldn't create {} ({e})", dir.display()))?;
    }
    std::fs::write(&file, design::starter(&title))
        .map_err(|e| format!("couldn't write {} ({e})", file.display()))?;
    println!(
        "Wrote {} with tokens and two artboards. Open it with `leaf design {}`.",
        file.display(),
        file.display()
    );
    Ok(ExitCode::SUCCESS)
}

/// "landing-page.leaf" reads as "Landing page".
fn title_from(file: &Path) -> String {
    let stem = file
        .file_stem()
        .map(|s| s.to_string_lossy().replace(['-', '_'], " "))
        .unwrap_or_default();
    let mut chars = stem.trim().chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "Untitled design".into(),
    }
}

/// `leaf design check <file>`.
fn check(args: &[String]) -> Result<ExitCode, String> {
    let file = one_file(args, "leaf design check <file.leaf>")?;
    let design = Design::read(&file).map_err(|e| e.to_string())?;
    print!("{}", design.summary());
    for warning in &design.warnings {
        println!("warning: {warning}");
    }
    Ok(ExitCode::SUCCESS)
}

/// `leaf design tree <file> [artboard]`.
fn tree(args: &[String]) -> Result<ExitCode, String> {
    let (file, only) = match args {
        [file] => (PathBuf::from(file), None),
        [file, id] => (PathBuf::from(file), Some(id.as_str())),
        _ => return Err("usage: leaf design tree <file.leaf> [artboard]".into()),
    };
    let design = Design::read(&file).map_err(|e| e.to_string())?;
    let source = std::fs::read_to_string(&file)
        .map_err(|e| format!("couldn't read {} ({e})", file.display()))?;
    let ids: Vec<&str> = match only {
        Some(id) => {
            if design.artboard(id).is_none() {
                return Err(format!(
                    "{} has no artboard \"{id}\". Its artboards: {}.",
                    file.display(),
                    design
                        .artboards
                        .iter()
                        .map(|a| a.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            vec![id]
        }
        None => design.artboards.iter().map(|a| a.id.as_str()).collect(),
    };
    for (index, id) in ids.iter().enumerate() {
        let Some(artboard) = design.artboard(id) else {
            continue;
        };
        if index > 0 {
            println!();
        }
        println!("{} \"{}\"", artboard.id, artboard.name);
        let layers = design::outline(&source, id).unwrap_or_default();
        for line in design::render_outline(&layers).lines() {
            println!("  {line}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `leaf design comments <file> [--json]`.
fn comments(args: &[String]) -> Result<ExitCode, String> {
    let json = args.iter().any(|a| a == "--json");
    let rest: Vec<String> = args.iter().filter(|a| *a != "--json").cloned().collect();
    let file = one_file(&rest, "leaf design comments <file.leaf> [--json]")?;
    let saved = Notes::for_design(&file).load().map_err(|e| e.to_string())?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&saved).map_err(|e| e.to_string())?
        );
        return Ok(ExitCode::SUCCESS);
    }
    let shown = absolute(&file);
    match designnotes::message(&shown, &saved) {
        Some(message) => print!("{message}"),
        None if saved.is_empty() => println!(
            "No comments on {} yet. Open it with `leaf design {}`, select a layer and press c.",
            file.display(),
            file.display()
        ),
        None => println!(
            "All {} comment{} on {} were sent already.",
            saved.len(),
            if saved.len() == 1 { "" } else { "s" },
            file.display()
        ),
    }
    Ok(ExitCode::SUCCESS)
}

/// What `leaf design shot` saves.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Shot {
    /// One artboard at its own size.
    Artboard(String),
    /// The whole canvas with its panels, as the pane shows it.
    Canvas,
}

/// `leaf design shot <file> [artboard | --canvas] [-o out.png] [--light | --dark]`.
fn shot(args: &[String]) -> Result<ExitCode, String> {
    let usage =
        "usage: leaf design shot <file.leaf> [artboard | --canvas] [-o out.png] [--light | --dark]";
    let mut positional = Vec::new();
    let mut out = None;
    let mut canvas = false;
    let mut dark = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-o" | "--out" => out = Some(PathBuf::from(args.next().ok_or("-o needs a file")?)),
            "--canvas" => canvas = true,
            "--light" => dark = Some(false),
            "--dark" => dark = Some(true),
            other if other.starts_with('-') => return Err(usage.into()),
            other => positional.push(other.to_owned()),
        }
    }
    let (file, only) = match positional.as_slice() {
        [file] => (PathBuf::from(file), None),
        [file, id] if !canvas => (PathBuf::from(file), Some(id.clone())),
        _ => return Err(usage.into()),
    };
    if !cfg!(target_os = "macos") {
        return Err(
            "pictures of designs are drawn with WebKit, which leaf has on macOS only.".into(),
        );
    }
    let design = Design::read(&file).map_err(|e| e.to_string())?;
    let shots: Vec<Shot> = match (canvas, only) {
        (true, _) => vec![Shot::Canvas],
        (false, Some(id)) => {
            if design.artboard(&id).is_none() {
                return Err(format!(
                    "{} has no artboard \"{id}\". Its artboards: {}.",
                    file.display(),
                    design
                        .artboards
                        .iter()
                        .map(|a| a.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            vec![Shot::Artboard(id)]
        }
        (false, None) => design
            .artboards
            .iter()
            .map(|a| Shot::Artboard(a.id.clone()))
            .collect(),
    };
    if out.is_some() && shots.len() > 1 {
        return Err(format!(
            "-o names one picture, and {} has {} artboards. Name the artboard too, as in `leaf design shot {} {} -o out.png`, or leave out -o to save one picture per artboard.",
            file.display(),
            shots.len(),
            file.display(),
            design.artboards[0].id
        ));
    }
    let executable = crate::browser::helper()?;
    let source = std::fs::read_to_string(&file)
        .map_err(|e| format!("couldn't read {} ({e})", file.display()))?;
    let path = std::fs::canonicalize(&file).unwrap_or_else(|_| file.clone());
    for shot in shots {
        let target = out
            .clone()
            .unwrap_or_else(|| default_shot_path(&path, &shot));
        if same_file(&path, &target) {
            return Err(format!(
                "-o {} is the design itself, and the picture would replace it. The design is untouched. Name a PNG file, as in `-o {}`.",
                target.display(),
                default_shot_path(&path, &shot).display()
            ));
        }
        let page = executable.with_file_name(format!("design-shot-{}.html", std::process::id()));
        std::fs::write(&page, shot_page(&path, &source, &shot))
            .map_err(|e| format!("couldn't write {} ({e})", page.display()))?;
        let width = match &shot {
            Shot::Artboard(id) => design.artboard(id).map_or(1600, |a| a.width),
            Shot::Canvas => 1600,
        };
        let mut command = Command::new(&executable);
        command
            .env("LEAF_DESIGN_SHOT", &target)
            .env("LEAF_BROWSER_URL", format!("file://{}", page.display()))
            .env("LEAF_DESIGN_WIDTH", width.to_string())
            .env("LEAF_DESIGN_HEIGHT", "1000")
            .stdin(Stdio::null());
        if let Some(dark) = dark {
            command.env("LEAF_DESIGN_DARK", if dark { "1" } else { "0" });
        }
        let output = command.output();
        let _ = std::fs::remove_file(&page);
        let output = output.map_err(|e| format!("couldn't start the picture helper ({e})"))?;
        if !output.status.success() {
            let said = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            let said = said.strip_prefix("leaf: ").unwrap_or(&said).to_owned();
            return Err(if said.is_empty() {
                format!(
                    "the picture helper stopped ({}) without saying why. No picture was saved.",
                    output.status
                )
            } else {
                said
            });
        }
        let size = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        println!("Saved {} ({size} pixels).", target.display());
    }
    Ok(ExitCode::SUCCESS)
}

/// Whether `target` names the file at `design`, through any alias. A target
/// that doesn't exist yet is compared by its folder and name.
fn same_file(design: &Path, target: &Path) -> bool {
    let resolved = std::fs::canonicalize(target).ok().or_else(|| {
        let folder = match target.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        Some(
            std::fs::canonicalize(folder)
                .ok()?
                .join(target.file_name()?),
        )
    });
    let design = std::fs::canonicalize(design).unwrap_or_else(|_| design.to_path_buf());
    resolved.is_some_and(|t| t == design)
}

/// `landing.leaf` and artboard `hero` save beside it as `landing-hero.png`.
fn default_shot_path(design: &Path, shot: &Shot) -> PathBuf {
    let stem = design
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "design".into());
    let suffix = match shot {
        Shot::Artboard(id) => id.as_str(),
        Shot::Canvas => "canvas",
    };
    design.with_file_name(format!("{stem}-{suffix}.png"))
}

/// The canvas page with the design built in, for the picture helper.
fn shot_page(path: &Path, source: &str, shot: &Shot) -> String {
    let initial = json!({
        "stamp": "shot",
        "path": path.display().to_string(),
        "source": source,
        "comments": Notes::for_design(path).load().unwrap_or_default(),
    });
    let which = match shot {
        Shot::Artboard(id) => json!({"artboard": id}),
        Shot::Canvas => json!({"artboard": null}),
    };
    // `</` would end the script early; `<\/` means the same in a string.
    let script = format!(
        "<script>window.__leafDesignInitial = {};\nwindow.__leafDesignShot = {};</script>\n",
        initial.to_string().replace("</", "<\\/"),
        which.to_string().replace("</", "<\\/")
    );
    CANVAS.replacen(
        "<script>\n\"use strict\";",
        &format!("{script}<script>\n\"use strict\";"),
        1,
    )
}

fn absolute(file: &Path) -> String {
    std::fs::canonicalize(file)
        .unwrap_or_else(|_| file.to_path_buf())
        .display()
        .to_string()
}

/// `leaf design <file> [--reply-to <pane>]`.
fn open(args: &[String]) -> Result<ExitCode, String> {
    let mut file = None;
    let mut reply_to = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--reply-to" => {
                reply_to = Some(args.next().ok_or("--reply-to needs a pane id")?.clone());
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown option {other}. Run `leaf design --help` for usage."
                ));
            }
            other => {
                if file.replace(PathBuf::from(other)).is_some() {
                    return Err("leaf design opens one design at a time.".into());
                }
            }
        }
    }
    let file = file.ok_or("name the design: leaf design <file.leaf>")?;
    if !file.exists() {
        return Err(format!(
            "{} doesn't exist. Start it with `leaf design new {}`.",
            file.display(),
            file.display()
        ));
    }
    // A broken design still opens: the canvas shows what's wrong and
    // updates once it's fixed. Only an unreadable file stops here.
    if let Err(error @ design::DesignFailed::Read { .. }) = Design::read(&file) {
        return Err(error.to_string());
    }
    if !cfg!(target_os = "macos") {
        return Err(format!(
            "the design canvas runs on macOS only, because it draws with WebKit. `leaf design check {}` and `leaf design tree {}` work here.",
            file.display(),
            file.display()
        ));
    }
    let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    if interactive {
        return run(&file, reply_to).map(|()| ExitCode::SUCCESS);
    }
    beside(&file, reply_to)
}

/// Where the pane showing a design writes its pane id while it's open.
fn pane_file(file: &Path) -> PathBuf {
    let key = absolute(file);
    crate::progress::default_path()
        .with_file_name("design")
        .join(format!("{:016x}.pane", crate::plugin::fnv1a(&key)))
}

/// Opens the design in a pane beside the agent that ran this, unless a pane
/// already shows it.
fn beside(file: &Path, reply_to: Option<String>) -> Result<ExitCode, String> {
    let shown = file.display().to_string();
    let host = crate::host::Host::detect().ok_or_else(|| {
        format!(
            "there's nowhere to open the canvas: leaf opens it in a pane beside you, which needs Rex, tmux or Herdr. Ask the person to run `leaf design {shown}` in their terminal."
        )
    })?;
    if let Ok(pane) = std::fs::read_to_string(pane_file(file)) {
        let pane = pane.trim();
        if !pane.is_empty() && host.is_open(pane) {
            println!(
                "{shown} is already open in a pane beside you, and it shows your edits as you save them. Comments arrive as your next message: end your turn now."
            );
            return Ok(ExitCode::SUCCESS);
        }
    }
    let exe = std::env::current_exe()
        .map(|exe| exe.display().to_string())
        .unwrap_or_else(|_| "leaf".into());
    let asking = host.own_pane();
    let mut argv = vec![exe, "design".to_owned()];
    if let Some(pane) = reply_to.or_else(|| asking.clone()) {
        argv.extend(["--reply-to".to_owned(), pane]);
    }
    argv.push(absolute(file));
    let dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    host.split_beside(asking.as_deref(), &dir, "design", &argv)
        .map_err(|e| format!("opening the canvas beside you failed ({e}). Nothing was opened."))?;
    println!(
        "Opened {shown} in a design canvas beside you. It shows your edits to the file as you save them. The person's comments arrive as your next message: end your turn now and don't poll for them."
    );
    Ok(ExitCode::SUCCESS)
}

/// Shows the canvas in this terminal until the person closes it.
fn run(file: &Path, reply_to: Option<String>) -> Result<(), String> {
    let executable = crate::browser::helper()?;
    let canvas = executable.with_file_name(format!(
        "design-canvas-{:016x}.html",
        crate::plugin::fnv1a(CANVAS)
    ));
    if !canvas.exists() {
        std::fs::write(&canvas, CANVAS).map_err(|e| {
            format!(
                "couldn't write the canvas page to {} ({e})",
                canvas.display()
            )
        })?;
    }
    let path = std::fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    let marker = pane_file(&path);
    if let Some(pane) = crate::host::Host::detect().and_then(|host| host.own_pane()) {
        if let Some(dir) = marker.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&marker, pane);
    }
    let title = match Design::read(&path) {
        Ok(design) if !design.title.is_empty() => format!("leaf design · {}", design.title),
        _ => format!(
            "leaf design · {}",
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        ),
    }
    .chars()
    .filter(|c| !c.is_control())
    .collect::<String>();
    let log = crate::browserlog::BrowserLog::from_variable("LEAF_DESIGN_LOG");
    let mut command = Command::new(&executable);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(log.helper_stderr().map_or_else(Stdio::null, Stdio::from))
        .env("LEAF_BROWSER_SURFACE", "terminal")
        .env("LEAF_DESIGN", "1")
        .env("LEAF_BROWSER_URL", format!("file://{}", canvas.display()))
        .env(
            "LEAF_AGENT",
            crate::agent::default_agent().unwrap_or_default(),
        );
    let session = Arc::new(Session {
        path: path.clone(),
        notes: Notes::for_design(&path),
        reply_to,
        applied: Mutex::new(0),
    });
    let asked = log.clone();
    let result = crate::browserview::run_helper(
        command,
        &title,
        None,
        Arc::new(move |line| {
            let reply = session.answer(line).map(|reply| reply.to_string());
            asked.line(&format!(
                "canvas asked {} → {}",
                line.chars().take(160).collect::<String>(),
                reply
                    .as_deref()
                    .unwrap_or("")
                    .chars()
                    .take(160)
                    .collect::<String>()
            ));
            reply
        }),
        |_| Ok(()),
        &log,
    );
    let _ = std::fs::remove_file(&marker);
    result.map_err(|error| match error {
        crate::browserview::ViewFailed::NoGraphics => "this terminal can't show the canvas. It needs Kitty graphics, as Rex, Ghostty, kitty and WezTerm have, outside tmux.".to_owned(),
        other => format!("the canvas stopped: {other}"),
    })
}

/// A request from the canvas page.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Request {
    Design(DesignRequest),
    /// Which agent a question would go to; the helper asks on start.
    Agent {},
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum DesignRequest {
    /// The design, once its file differs from `since`.
    Load { since: Option<String> },
    /// Keep these comments. `seq` orders saves that race on their threads.
    Save { seq: u64, comments: Vec<Comment> },
    /// Keep these comments, then send the unsent ones to the agent.
    Send { seq: u64, comments: Vec<Comment> },
}

/// What one open canvas knows. Requests are answered on their own threads.
struct Session {
    path: PathBuf,
    notes: Notes,
    reply_to: Option<String>,
    /// The `seq` of the newest comments kept, so an older save that lands
    /// late doesn't undo a newer one.
    applied: Mutex<u64>,
}

impl Session {
    fn answer(&self, line: &str) -> Option<Value> {
        let request = match serde_json::from_str::<Request>(line) {
            Ok(request) => request,
            Err(error) => {
                return Some(json!({"design": {"failed": {
                    "message": format!("leaf couldn't read the canvas's request ({error}). Nothing changed."),
                }}}));
            }
        };
        match request {
            Request::Agent {} => Some(json!({"agent": {"name": crate::agent::current()}})),
            Request::Design(DesignRequest::Load { since }) => Some(self.load(since)),
            Request::Design(DesignRequest::Save { seq, comments }) => {
                Some(match self.keep(seq, comments) {
                    Ok(_) => json!({"design": {"saved": {}}}),
                    Err(message) => json!({"design": {"failed": {"message": message}}}),
                })
            }
            Request::Design(DesignRequest::Send { seq, comments }) => {
                Some(self.send(seq, comments))
            }
        }
    }

    /// The design when its file differs from `since`, waiting up to `WAIT`
    /// for that to happen.
    fn load(&self, since: Option<String>) -> Value {
        let first = since.is_none();
        let started = Instant::now();
        loop {
            match stamp(&self.path) {
                Some(now) if Some(&now) != since.as_ref() => return self.doc(now, first),
                Some(_) => {}
                None if since.as_deref() != Some("missing") => {
                    return json!({"design": {"missing": {"message": format!(
                        "{} is gone. The canvas shows it again once the file is back.",
                        self.path.display()
                    )}}});
                }
                None => {}
            }
            if started.elapsed() >= WAIT {
                return json!({"design": {"same": {}}});
            }
            std::thread::sleep(LOOK);
        }
    }

    fn doc(&self, stamp: String, first: bool) -> Value {
        let source = std::fs::read_to_string(&self.path).unwrap_or_default();
        let (problem, warnings) = match Design::parse(&source, &self.path.display().to_string()) {
            Ok(design) => (None, design.warnings),
            Err(error) => (Some(format!("{error}.")), Vec::new()),
        };
        let mut doc = json!({
            "stamp": stamp,
            "path": self.path.display().to_string(),
            "source": source,
            "problem": problem,
            "warnings": warnings,
        });
        // Comments and the agent come once. After that the canvas holds the
        // comments, and a reload of the file must not undo an edit in flight.
        if first {
            // A reloaded page carries on from `seq`, so its saves aren't taken
            // for ones older than its last page's. Read it with the comments
            // under one lock, or a save landing between the two would give
            // the page old comments with a new `seq`, and its next save would
            // drop that save's comments.
            let (comments, seq) = {
                let applied = self.applied.lock();
                let comments = self.notes.load().unwrap_or_else(|error| {
                    eprintln!("leaf: {error}");
                    Vec::new()
                });
                (comments, applied.map_or(0, |applied| *applied))
            };
            doc["comments"] = json!(comments);
            doc["seq"] = json!(seq);
            doc["agent"] = json!(self.agent_name());
        }
        json!({"design": {"doc": doc}})
    }

    fn agent_name(&self) -> Option<String> {
        match &self.reply_to {
            Some(_) => crate::agent::current().or_else(|| Some("your agent".into())),
            None => crate::agent::current(),
        }
    }

    /// Keeps `comments` unless newer ones were kept already.
    ///
    /// A comment already stored as sent stays sent while its note is the
    /// same. A save the page made before a send finished still has those
    /// comments unsent, and would otherwise undo the send's marks.
    fn keep(&self, seq: u64, comments: Vec<Comment>) -> Result<Vec<Comment>, String> {
        let mut applied = self
            .applied
            .lock()
            .map_err(|_| "the comment store is unavailable after an earlier failure".to_owned())?;
        let stored = self.notes.load().map_err(|e| e.to_string())?;
        if seq < *applied {
            return Ok(stored);
        }
        *applied = seq;
        let sent: Vec<Comment> = stored.into_iter().filter(|c| c.sent).collect();
        self.notes
            .save(designnotes::mark_delivered(comments, &sent))
            .map_err(|e| e.to_string())
    }

    fn send(&self, seq: u64, comments: Vec<Comment>) -> Value {
        let comments = match self.keep(seq, comments) {
            Ok(comments) => comments,
            Err(message) => return json!({"design": {"failed": {"message": message}}}),
        };
        let shown = self.path.display().to_string();
        let Some(message) = designnotes::message(&shown, &comments) else {
            return json!({"design": {"failed": {
                "message": "There are no unsent comments. Select a layer and press c to write one.",
            }}});
        };
        let count = comments
            .iter()
            .filter(|c| !c.sent && !c.note.trim().is_empty())
            .count();
        let delivered = match &self.reply_to {
            Some(pane) => crate::agent::deliver_to_pane(pane, &message),
            None => crate::agent::deliver(&message),
        };
        let delivered_comments: Vec<Comment> = comments
            .into_iter()
            .filter(|c| !c.sent && !c.note.trim().is_empty())
            .collect();
        // The canvas marks these itself, by id and note, so a comment
        // written or edited while this one was sending stays as it is.
        let marks: Vec<Value> = delivered_comments
            .iter()
            .map(|c| json!({"id": c.id, "note": c.note}))
            .collect();
        match delivered {
            Ok(agent) => {
                let mut sent = json!({"count": count, "agent": agent.command, "delivered": marks});
                if let Err(message) = self.mark_delivered(&delivered_comments) {
                    sent["unsaved"] = json!(format!(
                        "Sent to {}, but leaf couldn't record them as sent ({message}). The canvas shows them as sent and records it with your next comment; until then reopening the design shows them unsent.",
                        agent.command
                    ));
                }
                json!({"design": {"sent": sent}})
            }
            Err(error) => json!({"design": {"failed": {
                "message": format!("{error} The comments are kept: send them again, or run `leaf design comments {shown}` to print them."),
            }}}),
        }
    }

    /// Marks `delivered` sent in the newest stored comments, which may hold
    /// saves that landed while the message was on its way.
    fn mark_delivered(&self, delivered: &[Comment]) -> Result<(), String> {
        let _applied = self
            .applied
            .lock()
            .map_err(|_| "the comment store is unavailable after an earlier failure".to_owned())?;
        let stored = self.notes.load().map_err(|e| e.to_string())?;
        self.notes
            .save(designnotes::mark_delivered(stored, delivered))
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

/// What the file looks like from outside: its size and when it last
/// changed. `None` when it's gone.
fn stamp(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some(format!("{modified}-{}", meta.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(dir: &Path) -> Session {
        let path = dir.join("d.leaf");
        std::fs::write(&path, design::starter("D")).expect("writes");
        let notes = Notes::for_design(&dir.join("unique-not-shared.leaf"));
        Session {
            path,
            notes,
            reply_to: None,
            applied: Mutex::new(0),
        }
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("leaf-design-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        dir
    }

    #[test]
    fn the_first_load_brings_the_source_and_a_reload_waits_for_a_change() {
        let dir = temp("load");
        let session = session(&dir);
        let first = session
            .answer(r#"{"design":{"load":{"since":null}}}"#)
            .expect("answers");
        let doc = &first["design"]["doc"];
        assert!(
            doc["source"]
                .as_str()
                .is_some_and(|s| s.contains("leaf-artboard"))
        );
        assert!(doc["comments"].is_array());
        assert_eq!(doc["problem"], Value::Null);
        let since = doc["stamp"].as_str().expect("stamp").to_owned();
        let path = session.path.clone();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            std::fs::write(
                &path,
                "<leaf-artboard id=\"x\" width=\"10\"></leaf-artboard><!-- longer -->",
            )
            .expect("rewrites");
        });
        let started = Instant::now();
        let next = session.load(Some(since));
        writer.join().expect("writer");
        assert!(started.elapsed() >= Duration::from_millis(200));
        let doc = &next["design"]["doc"];
        assert!(
            doc["source"]
                .as_str()
                .is_some_and(|s| s.contains("id=\"x\""))
        );
        assert!(doc.get("comments").is_none(), "comments only come first");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_broken_design_still_loads_with_the_problem_named() {
        let dir = temp("broken");
        let session = session(&dir);
        std::fs::write(&session.path, "<p>no artboards</p>").expect("writes");
        let answer = session.load(None);
        let problem = answer["design"]["doc"]["problem"]
            .as_str()
            .expect("problem");
        assert!(problem.contains("has no artboards"), "{problem}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_missing_file_says_so_once_then_waits() {
        let dir = temp("missing");
        let session = session(&dir);
        std::fs::remove_file(&session.path).expect("removes");
        let answer = session.load(Some("x".into()));
        assert!(answer["design"]["missing"]["message"].is_string());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_older_save_landing_late_keeps_the_newer_comments() {
        let dir = temp("seq");
        let session = session(&dir);
        let comment = |note: &str| Comment {
            id: "1".into(),
            artboard: "hero-a".into(),
            artboard_name: String::new(),
            path: String::new(),
            layer: String::new(),
            html: String::new(),
            styles: String::new(),
            note: note.into(),
            sent: false,
            created: 0,
        };
        session.keep(2, vec![comment("newer")]).expect("keeps");
        let kept = session.keep(1, vec![comment("older")]).expect("answers");
        assert_eq!(kept[0].note, "newer");
        assert_eq!(session.notes.load().expect("loads")[0].note, "newer");
        let _ = session.notes.save(Vec::new());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn note(id: &str, text: &str) -> Comment {
        Comment {
            id: id.into(),
            artboard: "hero-a".into(),
            artboard_name: String::new(),
            path: String::new(),
            layer: String::new(),
            html: String::new(),
            styles: String::new(),
            note: text.into(),
            sent: false,
            created: 0,
        }
    }

    #[test]
    fn a_comment_saved_while_sending_stays_unsent_and_the_sent_one_is_marked() {
        let dir = temp("race");
        let session = session(&dir);
        let first = session.keep(1, vec![note("a", "Bigger")]).expect("keeps");
        // B lands while the message with A is on its way.
        session
            .keep(2, vec![note("a", "Bigger"), note("b", "Bluer")])
            .expect("keeps");
        session.mark_delivered(&first).expect("marks");
        let stored = session.notes.load().expect("loads");
        let sent: Vec<(&str, bool)> = stored.iter().map(|c| (c.id.as_str(), c.sent)).collect();
        assert_eq!(sent, [("a", true), ("b", false)]);
        let _ = session.notes.save(Vec::new());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_save_made_before_a_send_finished_keeps_its_sent_marks_until_the_note_changes() {
        let dir = temp("late");
        let session = session(&dir);
        let first = session.keep(1, vec![note("a", "Bigger")]).expect("keeps");
        session.mark_delivered(&first).expect("marks");
        // The page saved B before the send's reply reached it, so A is unsent here.
        session
            .keep(2, vec![note("a", "Bigger"), note("b", "Bluer")])
            .expect("keeps");
        let stored = session.notes.load().expect("loads");
        let sent: Vec<(&str, bool)> = stored.iter().map(|c| (c.id.as_str(), c.sent)).collect();
        assert_eq!(sent, [("a", true), ("b", false)]);
        // An edit makes it a new note, to send again.
        session
            .keep(3, vec![note("a", "Smaller"), note("b", "Bluer")])
            .expect("keeps");
        let stored = session.notes.load().expect("loads");
        assert!(!stored[0].sent);
        let _ = session.notes.save(Vec::new());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_reloaded_page_starts_from_the_last_kept_save() {
        let dir = temp("baseline");
        let session = session(&dir);
        session.keep(10, vec![note("a", "Bigger")]).expect("keeps");
        let doc = session.load(None);
        assert_eq!(doc["design"]["doc"]["seq"], 10);
        let _ = session.notes.save(Vec::new());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_shot_cannot_be_written_over_its_design() {
        let dir = temp("over");
        let session = session(&dir);
        let alias = dir.join(".").join("d.leaf");
        assert!(same_file(&session.path, &alias));
        assert!(!same_file(&session.path, &dir.join("d.png")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_request_leaf_cannot_read_is_answered_with_a_failure() {
        let dir = temp("bad");
        let session = session(&dir);
        let answer = session
            .answer("{\"design\":{\"dance\":{}}}")
            .expect("answers");
        assert!(
            answer["design"]["failed"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("Nothing changed"))
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn titles_come_from_file_names() {
        assert_eq!(
            title_from(Path::new("designs/landing-page.leaf")),
            "Landing page"
        );
        assert_eq!(title_from(Path::new("x_y.leaf")), "X y");
    }
}
