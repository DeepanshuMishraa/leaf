//! Leaf's Rex block creator. A block has a view, never a shell or an executable supplied by a caller.

use std::io::{self, IsTerminal};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::ExitCode;

use serde_json::{Value, json};

use crate::{agent, builtin, place};

mod plugin;
mod terminal;

const CREATOR: &str = "app.dipxsy.leaf";
pub(crate) const WORKER: &str = "LEAF_REX_VIEW";
const SNAPSHOT: &str = "resume.json";

const VIEWS: &[(&str, &str)] = &[
    (
        "open",
        "Open a document, picture, table, database, audio file or model",
    ),
    ("docs", "Look up documentation"),
    ("board", "Draw on a whiteboard"),
    ("git", "Work with a Git checkout"),
    ("diff", "Review changes"),
    ("pr", "Browse pull requests and issues"),
    ("mr", "Browse merge requests"),
    ("review", "Review changes for an agent"),
    ("plan", "Review a plan"),
    ("design", "Inspect a design canvas"),
    ("browser", "Browse the web"),
    ("sim", "Open a simulator"),
    ("play", "Play audio"),
    ("sponsors", "Show Leaf's sponsors"),
    ("agents", "Choose an agent"),
    ("font", "Choose a reader font"),
    ("voices", "Choose a voice"),
    ("extension", "Manage or run an installed extension"),
    ("preview", "Preview a Markdown link"),
    ("question", "Ask about a browser selection"),
];

fn view(args: &[String]) -> Option<(&str, &[String])> {
    let Some((command, rest)) = args.split_first() else {
        return Some(("open", &[]));
    };
    let sub = rest.first().map(String::as_str);
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "-h" | "--help"))
    {
        return None;
    }
    match command.as_str() {
        "open" if sub != Some("--list") => Some(("open", rest)),
        "whiteboard" => view_for("board", rest),
        "simulator" => view_for("sim", rest),
        "--rex-link-preview" if rest.len() == 2 => Some(("preview", rest)),
        "--browser-question" if rest.len() == 2 => Some(("question", rest)),
        name if VIEWS.iter().any(|(id, _)| *id == name) => view_for(name, rest),
        name if builtin::reserved(name) => None,
        name if crate::is_reader_flag(name)
            || crate::is_viewer_flag(name)
            || rest
                .iter()
                .any(|a| crate::is_viewer_flag(a) || crate::is_reader_flag(a)) =>
        {
            Some(("open", args))
        }
        name if rest.is_empty() && !name.starts_with('-') => {
            if name.to_ascii_lowercase().ends_with(".excalidraw") && !crate::is_url(name) {
                Some(("board", args))
            } else {
                Some(("open", args))
            }
        }
        _ => None,
    }
}

fn view_for<'a>(name: &'a str, rest: &'a [String]) -> Option<(&'a str, &'a [String])> {
    let sub = rest.first().map(String::as_str);
    let allowed = match name {
        "docs" => matches!(sub, Some("--here" | "--docs-pane")),
        "board" => rest.len() <= 1 && !sub.is_some_and(|s| s.starts_with('-')),
        "git" => !matches!(
            sub,
            Some("status" | "handoff" | "propose" | "__todo" | "__message")
        ),
        "design" => !matches!(
            sub,
            None | Some("new" | "check" | "comments" | "tree" | "shot")
        ),
        "browser" => !matches!(sub, Some("bar" | "install" | "setup" | "--check")),
        "sim" => sub == Some("open"),
        "agents" | "sponsors" => rest.is_empty(),
        "font" => rest == ["--pick"],
        "voices" => rest.is_empty() || matches!(rest, [flag, _] if flag == "--reader"),
        "extension" => {
            matches!(rest, [op, ..] if op == "run" || op == "manage")
                || matches!(rest, [flag, op, ..] if flag == "--rex-pane" && (op == "run" || op == "manage"))
        }
        "diff" | "pr" | "mr" | "review" => true,
        "plan" | "play" => !rest.is_empty(),
        _ => false,
    };
    allowed.then_some((name, rest))
}

fn private(arg: &str) -> bool {
    arg == "--database-url"
        || arg.starts_with("--database-url=")
        || crate::pg::recognizes(arg)
        || (crate::is_url(arg)
            && arg.split_once("://").is_some_and(|(_, rest)| {
                rest.split('/')
                    .next()
                    .is_some_and(|authority| authority.contains('@'))
            }))
}

pub(crate) fn public_args(args: &[String]) -> bool {
    !args.iter().any(|arg| private(arg))
}

fn resumable(args: &[String]) -> bool {
    crate::resumes(args)
        && !args.iter().any(|arg| {
            private(arg) || arg == "--reply-to" || (crate::is_url(arg) && arg.contains('?'))
        })
        && !matches!(
            args.first().map(String::as_str),
            Some("--browser-question" | "--rex-link-preview" | "extension" | "voices")
        )
}

pub(crate) fn refine(args: &[String]) {
    if matches!(
        args.first().map(String::as_str),
        Some("open" | "docs" | "board")
    ) && resumable(args)
        && let Some(dir) = std::env::var_os(WORKER)
        && let Ok(mut file) = tempfile::NamedTempFile::new_in(&dir)
        && serde_json::to_writer(&mut file, args).is_ok()
    {
        let _ = file.persist(Path::new(&dir).join(SNAPSHOT));
    }
}

fn supports(types: &Value, view: &str) -> bool {
    types["creators"].as_array().is_some_and(|creators| {
        creators.iter().any(|c| {
            c["name"] == CREATOR
                && c["plugin"] == CREATOR
                && c["flavors"]
                    .as_array()
                    .is_some_and(|flavors| flavors.iter().any(|f| f["name"] == view))
        })
    })
}

fn query(args: &[&str]) -> Result<String, String> {
    agent::rex_output(&args.iter().map(|&arg| arg.to_owned()).collect::<Vec<_>>())
}

fn available(view: &str, rex: impl FnOnce(&[&str]) -> Result<String, String>) -> bool {
    rex(&["block", "types", "--json"])
        .ok()
        .and_then(|out| serde_json::from_str::<Value>(&out).ok())
        .is_some_and(|types| supports(&types, view))
}

fn layout(name: &str, args: &[String], label: &str, cwd: Option<&str>, live: bool) -> Value {
    let mut options = json!({"args": args});
    if let Some(dir) = cwd.filter(|s| !s.is_empty()) {
        options["cwd"] = dir.into();
    }
    if live {
        options["live"] = true.into();
    }
    json!({"block":{"flavor":format!("{CREATOR}.{name}"),"label":label,"options":options}})
}

pub(crate) fn for_view(args: &[String], label: &str, cwd: Option<&str>) -> Option<Value> {
    for_view_with(args, label, cwd, query)
}

pub(crate) fn for_view_with(
    args: &[String],
    label: &str,
    cwd: Option<&str>,
    rex: impl FnOnce(&[&str]) -> Result<String, String>,
) -> Option<Value> {
    let (name, tail) = view(args)?;
    if !public_args(args) || !available(name, rex) {
        return None;
    }
    Some(layout(name, tail, label, cwd, false))
}

pub(crate) fn split(session: &str, beside: Option<&str>, layout: Value) -> Result<String, String> {
    let mut request =
        json!({"layout":layout, "direction":"horizontal", "side":"after", "focus":true});
    if let Some(block) = beside {
        request["anchor_id"] = block.into();
    }
    create(session, "session.new_split", request)
}

fn create(session: &str, method: &str, request: Value) -> Result<String, String> {
    let result = agent::rex_output(&[
        "api".into(),
        "call".into(),
        "-s".into(),
        session.into(),
        method.into(),
        request.to_string(),
    ])?;
    serde_json::from_str::<Value>(&result)
        .ok()
        .and_then(|v| v["block_ids"][0].as_str().map(str::to_owned))
        .ok_or_else(|| format!("Rex didn't return a block ID for {method}"))
}

fn close(block: &str) {
    let _ = agent::rex_output(&["block".into(), "close".into(), block.into()]);
}

fn live_layout(name: &str, saved: Option<&[String]>, label: &str, cwd: &Path) -> Value {
    let mut layout = layout(name, saved.unwrap_or_default(), label, cwd.to_str(), true);
    if saved.is_none() {
        layout["block"]["options"]["transient"] = true.into();
    }
    layout
}

fn layer(session: &str, window: &str, bounds: [f64; 4], layout: Value) -> Result<String, String> {
    create(
        session,
        "session.new_layer",
        json!({"window_id":window, "focus":true, "bounds":bounds, "layout":layout}),
    )
}

pub(crate) fn question(
    session: &str,
    window: &str,
    bounds: [f64; 4],
    cwd: &Path,
    draft: &Path,
    browser: &str,
) -> Result<Option<String>, String> {
    if !available("question", query) {
        return Ok(None);
    }
    let layout = live_layout("question", None, "Ask about element", cwd);
    let block = layer(session, window, bounds, layout)?;
    let args = [
        "--browser-question".to_owned(),
        draft.display().to_string(),
        browser.to_owned(),
    ];
    let (id, session, cwd) = (block.clone(), session.to_owned(), cwd.to_owned());
    if let Err(error) = std::thread::Builder::new()
        .name("leaf-browser-question".into())
        .spawn(move || {
            if let Err(error) = attach(&id, &session, &args, &cwd) {
                eprintln!(
                    "leaf: couldn't attach the browser question panel ({error}). The selection is on the clipboard."
                );
            }
        })
    {
        close(&block);
        return Err(error.to_string());
    }
    Ok(Some(block))
}

pub(crate) fn interactive(args: &[String]) -> Option<ExitCode> {
    let anchor = agent::rex_block()?;
    if std::env::var_os(WORKER).is_some()
        || !io::stdin().is_terminal()
        || !io::stdout().is_terminal()
    {
        return None;
    }
    let direct = args
        .first()
        .is_some_and(|name| !builtin::reserved(name) && crate::extension::is_direct(name));
    let (name, tail) = if direct {
        ("extension", &[][..])
    } else {
        view(args)?
    };
    if !available(name, query) {
        return None;
    }
    let session = agent::rex_session_api_id().ok()?;
    let view = agent::rex_output(&[
        "session".into(),
        "inspect".into(),
        session.clone(),
        "--json".into(),
    ])
    .ok()?;
    let (window, bounds) = place::locate(&serde_json::from_str(&view).ok()?, &anchor)?;
    let cwd = std::env::current_dir().ok()?;
    let saved = (!direct && resumable(args)).then_some(tail);
    let layout = live_layout(name, saved, name, &cwd);
    let block = layer(&session, &window, bounds, layout).ok()?;
    match attach(&block, &session, args, &cwd) {
        Ok(code) => Some(code.unwrap_or(ExitCode::FAILURE)),
        Err(error) => {
            eprintln!("leaf: couldn't attach the Rex block ({error}). Opening in this terminal.");
            None
        }
    }
}

fn attach(
    block: &str,
    session: &str,
    args: &[String],
    cwd: &Path,
) -> Result<Option<ExitCode>, String> {
    let result = run_attached(block, session, args, cwd);
    if !matches!(result, Ok(None)) {
        close(block);
    }
    result
}

fn run_attached(
    block: &str,
    session: &str,
    args: &[String],
    cwd: &Path,
) -> Result<Option<ExitCode>, String> {
    let call = |method: &str, args: Value| {
        agent::rex_output(&[
            "block".into(),
            "call".into(),
            "-s".into(),
            session.into(),
            "-b".into(),
            block.into(),
            method.into(),
            args.to_string(),
        ])
    };
    let info = call("leaf_context", json!({}))?;
    let info: Value = serde_json::from_str(&info).map_err(|e| e.to_string())?;
    let path = info["socket"].as_str().ok_or("no view connection")?;
    let mut stream = UnixStream::connect(path).map_err(|e| e.to_string())?;
    if !matches!(args.first(), Some(mode) if mode == "--browser-question") {
        let size = crossterm::terminal::window_size().map_err(|e| e.to_string())?;
        call("resize", json!({"columns":size.columns, "rows":size.rows}))?;
    }
    let mut ready = libc::pollfd {
        fd: stream.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    if unsafe { libc::poll(&mut ready, 1, 6000) } <= 0 {
        return Err("Rex didn't open the view".into());
    }
    let initial = terminal::initial(&mut stream).map_err(|e| format!("reading view size: {e}"))?;
    let dir = Path::new(path).parent().ok_or("no block directory")?;
    let cmd = terminal::command(block, session, args, cwd, dir).map_err(|e| e.to_string())?;
    let result = terminal::run(cmd, stream, initial).map_err(|e| format!("starting view: {e}"))?;
    if matches!(args.first().map(String::as_str), Some("plan" | "review"))
        && let Ok(outcome) = std::fs::read_to_string(dir.join("outcome"))
    {
        print!("{outcome}");
    }
    Ok(result)
}

pub(crate) fn serve(resume: bool) -> ExitCode {
    match plugin::run(resume) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("leaf: Rex block plugin stopped ({e}). Run `rex config check`.");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn interactive_invocations_choose_their_own_flavor() {
        for (line, flavor) in [
            ("", "open"),
            ("events.csv", "open"),
            ("--heading start README.md", "open"),
            ("open --model cube.obj", "open"),
            ("story.excalidraw", "board"),
            ("whiteboard", "board"),
            ("docs --docs-pane rust", "docs"),
            ("git .", "git"),
            ("diff --staged", "diff"),
            ("pr 12", "pr"),
            ("mr 3", "mr"),
            ("plan --print plan.md", "plan"),
            ("review --unstaged", "review"),
            ("design landing.leaf", "design"),
            ("browser https://example.org", "browser"),
            ("simulator open", "sim"),
            ("play recording.wav", "play"),
            ("sponsors", "sponsors"),
            ("agents", "agents"),
            ("font --pick", "font"),
            ("voices --reader block:1", "voices"),
            ("extension --rex-pane run clock", "extension"),
            ("--rex-link-preview docs.md signal", "preview"),
            ("--browser-question draft block:2", "question"),
        ] {
            assert_eq!(view(&words(line)).map(|v| v.0), Some(flavor), "{line}");
        }
    }

    #[test]
    fn headless_and_mutating_commands_never_open_blocks() {
        for line in [
            "rex install",
            "config check",
            "open --list .",
            "git status --json",
            "git propose",
            "diff --help",
            "comments --json",
            "docs rust",
            "agent setup",
            "agents --set shell",
            "voices --list",
            "font reset",
            "board a --export b",
            "extension install clock",
            "design shot page.leaf",
            "sim list --json",
            "browser setup",
            "ui toggle",
            "version",
        ] {
            assert!(view(&words(line)).is_none(), "{line}");
        }
    }

    #[test]
    fn only_the_installed_plugin_can_supply_the_requested_flavor() {
        let mut types =
            json!({"creators":[{"name":CREATOR,"plugin":CREATOR,"flavors":[{"name":"git"}]}]});
        assert!(supports(&types, "git"));
        assert!(!supports(&types, "docs"));
        types["creators"][0]["plugin"] = "other".into();
        assert!(!supports(&types, "git"));
        assert!(!supports(&Value::Null, "git"));
    }

    #[test]
    fn a_timed_out_creator_check_leaves_link_previews_to_the_terminal() {
        let args = words("--rex-link-preview notes.md signal");
        let mut checked = false;
        let layout = for_view_with(&args, "preview", None, |args| {
            assert_eq!(args, ["block", "types", "--json"]);
            checked = true;
            Err("rex block types timed out".into())
        });
        assert!(checked);
        assert!(layout.is_none());
    }

    #[test]
    fn only_public_arguments_can_be_saved_in_a_block() {
        assert!(public_args(&words("--docs-pane rust")));
        for arg in [
            "--database-url",
            "--database-url=postgres://localhost/db",
            "postgresql://localhost/db",
            "https://user@example.org",
        ] {
            let args = words(&format!("open {arg}"));
            assert!(!public_args(&args), "{arg}");
            assert!(for_view_with(&args, "open", None, |_| panic!("queried Rex")).is_none());
        }
    }

    #[test]
    fn ephemeral_arguments_never_go_in_a_foreground_layout() {
        for line in [
            "postgres://localhost/data",
            "open --database-url",
            "open https://example.org/?q=a",
            "browser https://user@example.org",
            "review --reply-to block:1",
            "plan plan.md",
            "extension run job",
            "--browser-question draft block:1",
        ] {
            assert!(!resumable(&words(line)), "{line}");
        }
        assert!(resumable(&words("open examples/code.md")));
    }
}
