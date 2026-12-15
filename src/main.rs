mod agent;
mod agentpick;
mod aloud;
mod art;
mod article;
mod audio;
mod audiokeys;
mod audiolibrary;
mod audioview;
mod board;
mod boardkeys;
mod boardsvg;
mod boardview;
mod browser;
mod browser_agent;
mod browser_setup;
mod browserkeys;
mod browserlog;
mod browserview;
mod captions;
mod chart;
mod comment;
mod config;
mod csvfile;
mod database;
mod dbkeys;
mod design;
mod designchrome;
mod designnotes;
mod designview;
mod diff;
mod diffedit;
mod diffkeys;
mod diffreview;
mod diffview;
mod doc;
mod docindex;
mod docs;
mod drawing;
mod edge;
mod find;
mod follow;
mod font;
mod forgejo;
mod format;
mod gec;
mod git;
mod gitagent;
mod gitcommit;
mod gitgraph;
mod github;
mod gitkeys;
mod gitlist;
mod gitops;
mod gitpatch;
mod gitreview;
mod gitview;
mod grid;
mod helper;
mod highlight;
mod home;
mod hook;
mod host;
mod html;
mod hue;
mod keyboard;
mod keymap;
mod kitty;
mod linediff;
mod links;
mod look;
mod margin;
mod markdown;
mod math;
mod memory;
mod mermaid;
mod model;
#[cfg(any(target_os = "linux", all(test, target_os = "macos")))]
mod modelrender;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod modelview;
mod mono;
mod news;
mod office;
mod online;
mod ooxml;
mod outline;
mod palette;
mod pdf;
mod pg;
mod picker;
mod picture;
mod place;
mod planblocks;
mod plankeys;
mod planview;
mod player;
mod plugin;
mod popover;
mod pr;
#[cfg(target_os = "macos")]
mod prefs;
mod prkeys;
mod prmedia;
mod progress;
mod prstatus;
mod prview;
mod readerfont;
mod readerkeys;
mod readertext;
mod remote;
mod render;
mod review;
mod rextheme;
mod rst;
mod scheme;
mod shape;
mod sheet;
mod sheetkeys;
mod sheetview;
// Only macOS runs `leaf sim`; elsewhere these are compiled but unused.
#[cfg(target_os = "macos")]
mod androidgrpc;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod androidsim;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod simmodels;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod simsnap;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod simulator;
mod skills;
mod slides;
mod spectrum;
mod spinner;
mod sponsors;
mod sqlcomplete;
mod stream;
mod stroke;
mod syntax;
mod tempo;
mod text;
mod textbox;
mod theme;
mod translate;
mod typeset;
mod upgrade;
mod usage;
mod video;
mod viewer;
mod voicepick;
mod waveform;
mod word;

use std::cell::RefCell;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;

use doc::Doc;
use progress::Store;
use viewer::ViewerOptions;

/// The usage text, with `leaf sim` only on macOS, where simulators run.
macro_rules! usage {
    ($sim:expr) => {
        concat!("Usage: leaf [open] [file.pdf | file.epub | file.md | file.html | office file | picture | audio | 3D model | url]   (nothing named: pick one)
       leaf [open] --type <md | rst | html | txt | language> <file>   read a file in a format its name doesn't show
       leaf open --model <file>   open a local file as a 3D model on macOS or Linux
       leaf docs [--here] <name | url> [topic ...]   read documentation, F searches topics
       leaf diff [options] [path | revision | pull request or merge request url]
       leaf git [path]          stage, review and commit changes in a Git worktree
       leaf pr [number | owner/repo#number | url]   browse your queue or the current repository; a link opens a pull request or issue
       leaf play <file | link | words>   play an audio file, a song from YouTube, YouTube Music, SoundCloud, Bandcamp or a Spotify link, or the best match for the words
       leaf browser [--webkit | --overlay] [URL]   open Terminal Browser, with built-in WebKit modes on macOS
       leaf browser setup     offer to install Terminal Browser
       leaf browser bar [minimal | full | toggle]   set the built-in WebKit browser's address bar mode
", $sim, "       leaf plan [--wait | --print] <plan.md>   review a plan block by block and send the verdict
       leaf review [--wait | --print] [diff options] [source]   review changes file by file and send the verdict
       leaf agent setup [--yes] [--dry-run]   set up agents, skills and plan review hooks
       leaf design <file.leaf>   show an HTML/CSS design on a canvas, inspect layers and comment for the agent, on macOS
       leaf design new | check | tree | comments <file.leaf>   start, check, outline or print a design's comments
       leaf board [file.excalidraw]   draw on a whiteboard with the agent (default: a new board-<words>.excalidraw here)
       leaf board <file.excalidraw> --export <out.png | out.svg>   save the board as a picture
       leaf comments [--json]
       leaf ask --title <name> [--question <text>]   (selection on stdin)
       leaf rex install | uninstall   add leaf to Rex's command palette
       leaf rex links on | off  open Markdown cmd-clicked in Rex in a Leaf pane beside, on macOS
       leaf voice [name]        show or set the voice that reads aloud
       leaf voices              pick a voice from every voice there is
       leaf font list           list installed reader fonts
       leaf font select <font>  use an installed font by name or ID
       leaf font reset          use the terminal font
       leaf font --pick         pick a font, shown in open readers as you move
       leaf agents              pick the installed agent questions go to
       leaf ui [dither | classic | toggle]   show or switch the dithered look (classic: as before)
       leaf config [path | check | keys]   where settings live, whether they read, every key and its action
       leaf version             print the installed version
       leaf upgrade [--check]   install the newest release (--check: only say if there is one)
       leaf sponsor             open leaf's sponsor page in the browser
       leaf sponsors            everyone who sponsors leaf

Diff options:
  --staged           staged changes
  --branch           working tree (including untracked files) against the branch's merge base
  --base <ref>       like --branch, with <ref> as the base branch
  --range <spec>     any revision or range, such as main...HEAD
  --patch <file>     a .diff or .patch file
  --inline           one column, removed lines above added ones (i switches)

Diff keys: j/k move, e edit local line, V visual, c comment, m comments, / find (n/N next/previous),
f files, t/T outline, y copy, o other side, i split/inline, W wrap, r reload, ? keys, q quit

Pull request keys: tab summary/timeline, 3 code, m merge, x close/reopen, r ready/draft,
a approve, c comment, ] [ pick a comment, enter reply, o browser, y copy, R reload,
? keys, q back
Issue keys: tab summary/timeline, x close as completed/not planned or reopen, c comment,
] [ pick a comment, enter reply, o browser, y copy link, R reload, ? keys, q back

Comments: leaf comments lists every saved review comment with its diff key.
  --json prints them for tools and agents.

Reader keys: ←/→ page, j/k scroll, ctrl+d/u half, space/b screen, g/G ends, : go to page, t outline beside the text (T over it), m bookmark, ' bookmarks, f find (n/N next/previous), i painted images, drag select + copy, @ or ctrl+enter send the selection, with the lines around it, to an agent, y highlight, 1-6 color, d pen, e eraser, v move ink, ! guide, ? keys, q quit

Audio keys: space play/pause, ←/→ seek 5s, H/L seek 30s, g start, ] 1×/1.5×/2×, [ > slower/faster, = normal speed, ↑/↓ volume, c captions (macOS), click the waveform to seek, ? keys, q quit

Database connections: leaf open postgres://user@host/database or leaf open --database-url
Database keys: t show or hide sidebar, tab focus sidebar, [ ] switch, i columns, x SQL, ctrl+r run SQL, - + change row batch, r refresh, ? keys, q quit

Sheet keys: arrows/hjkl or click move, shift+arrows/HJKL or drag select, g/G first/last row, 0/$ first/last column, / find (n/N), : go to a cell, s sort, F filter, y copy, @ ask the agent about the cells, [ ] sheets, < > column width, e edit, x empty, o/O add a row, D delete rows, I add a column, X delete columns, u/U undo/redo, ctrl+s save (CSV and TSV), ? keys, q quit

Board keys: v select, h hand, r box, d diamond, o ellipse, a arrow, l line, p pen, t text,
F frame, e eraser, drag to draw, move or resize, the knob turns, double-click or enter writes text,
1-6 color, b fill, s dashes, w width, k hand-drawn, m arrowhead, n font, < > text size,
[ ] { } stack order, g/G group, ctrl+d duplicate, ctrl+c/x/v copy, cut, paste, x delete,
u/U undo/redo, arrows nudge or pan, ctrl+scroll or +/- zoom, f fit, i pictures or dots,
E export, @ ask the agent (it draws by editing the file), ? keys, q quit

Rex: leaf rex install puts Leaf in the command palette: open (with a picker), review diffs, ask the agent pane about a selection, read aloud and pick a voice. In a remote session, leaf is installed on the host with cargo the first time.")
    };
}
#[cfg(target_os = "macos")]
const USAGE: &str = usage!(
    "       leaf sim [install | list | open <udid> | tap | swipe | type | screenshot | …]   iOS and Android simulators in Rex (leaf sim help)\n"
);
#[cfg(not(target_os = "macos"))]
const USAGE: &str = usage!("");

const SPONSOR_URL: &str = "https://leaf.dipxsy.app/sponsor";

/// `leaf sponsor`: opens the sponsor page, or prints its address if no browser opens.
fn sponsor_command(rest: &[String]) -> ExitCode {
    if !rest.is_empty() {
        eprintln!("Usage: leaf sponsor");
        return ExitCode::from(2);
    }
    match prmedia::open(SPONSOR_URL) {
        Ok(()) => {
            println!("Opening {SPONSOR_URL}. Thank you for backing leaf.");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("leaf: couldn't open a browser ({e}). Visit {SPONSOR_URL} to sponsor leaf.");
            ExitCode::FAILURE
        }
    }
}

/// `leaf sponsors`: shows everyone who sponsors leaf.
fn sponsors_command(rest: &[String]) -> ExitCode {
    if !rest.is_empty() {
        eprintln!("Usage: leaf sponsors");
        return ExitCode::from(2);
    }
    match sponsors::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("leaf: {e}");
            ExitCode::FAILURE
        }
    }
}

fn is_url(target: &str) -> bool {
    let lower = target.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn load(target: &str) -> Result<Doc, String> {
    if is_url(target) {
        return article::open(target).map_err(|e| e.to_string());
    }
    let progress =
        target.to_ascii_lowercase().ends_with(".epub") && std::io::stderr().is_terminal();
    if progress {
        eprint!("Laying out {target}…");
    }
    let doc = load_file(Path::new(target));
    if progress {
        eprint!("\r\x1b[K");
    }
    doc
}

fn load_file(path: &Path) -> Result<Doc, String> {
    let target = path.to_string_lossy();
    let lower = target.to_ascii_lowercase();
    if lower.ends_with(".pdf") || lower.ends_with(".epub") {
        return pdf::open(path).map_err(|e| e.to_string());
    }
    if markdown::is_markdown(path) {
        return markdown::open(path).map_err(|e| e.to_string());
    }
    if rst::is_rst(path) {
        return rst::open(path).map_err(|e| e.to_string());
    }
    if html::is_html(path) {
        return html::open(path).map_err(|e| e.to_string());
    }
    if picture::is_picture(path) {
        return picture::open(path).map_err(|e| e.to_string());
    }
    if office::Kind::of(path).is_some() {
        return office::open(path);
    }
    if let Some(advice) = office::older(path) {
        return Err(advice);
    }
    text::open(path).map_err(|e| e.to_string())
}

/// Remembers the image mode, each document's highlights and bookmarks, and where each
/// document (file or link) was left, so they come back next time. Progress that can't
/// be read or saved is reported after the reader closes; reading goes on.
fn resume(
    target: &str,
    page_count: Option<usize>,
    failure: &Rc<RefCell<Option<String>>>,
    engine: Option<translate::Engine>,
) -> ViewerOptions {
    let mut options = ViewerOptions {
        translate: engine,
        ..ViewerOptions::default()
    };
    let destination = options
        .translate
        .as_ref()
        .map(translate::Engine::notice_key);
    let store = match Store::open(&progress::default_path()) {
        Ok(store) => Rc::new(RefCell::new(store)),
        Err(e) => {
            eprintln!("leaf: {e}");
            return options;
        }
    };
    let record = {
        let failure = failure.clone();
        move |result: Result<(), progress::StoreFailed>| {
            if let Err(e) = result {
                *failure.borrow_mut() = Some(e.to_string());
            }
        }
    };
    let key = if is_url(target) || docs::recent_url(target).is_some() {
        target.to_owned()
    } else {
        std::fs::canonicalize(target)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| target.to_owned())
    };

    options.source = Some(key.clone());
    match store.borrow().load_image_mode() {
        Ok(mode) => options.image_mode = mode.unwrap_or(options.image_mode),
        Err(e) => record(Err(e)),
    }
    match store.borrow().load_voice() {
        Ok(voice) => options.voice = voice.unwrap_or(options.voice),
        Err(e) => record(Err(e)),
    }
    match store.borrow().load_speed() {
        Ok(speed) => options.speed = speed.unwrap_or(options.speed),
        Err(e) => record(Err(e)),
    }
    if let Some(destination) = &destination {
        match store.borrow().load_translate_noted(destination) {
            Ok(noted) => options.translate_noted = noted,
            Err(e) => record(Err(e)),
        }
    }
    match store.borrow().load_highlights(&key) {
        Ok(highlights) => options.highlights = highlights,
        Err(e) => record(Err(e)),
    }
    match store.borrow().load_strokes(&key) {
        // Like bookmarks, ink past the end was drawn on a longer copy of the file.
        Ok(strokes) => {
            options.strokes = strokes
                .into_iter()
                .filter(|s| page_count.is_none_or(|count| s.page < count))
                .collect()
        }
        Err(e) => record(Err(e)),
    }
    let paged = page_count.is_some();
    match store.borrow().load_bookmarks(&key, paged) {
        // A page past the end was marked in a longer copy of the file.
        Ok(bookmarks) => {
            options.bookmarks = bookmarks
                .into_iter()
                .filter(|b| page_count.is_none_or(|count| b.position < count))
                .collect()
        }
        Err(e) => record(Err(e)),
    }
    if page_count.is_some() {
        match store.borrow().load(&key) {
            Ok(saved) => options.start_page = saved.map(|p| p.page),
            Err(e) => record(Err(e)),
        }
    } else {
        match store.borrow().load_scroll(&key) {
            Ok(saved) => options.start_anchor = saved.map(|s| s.anchor),
            Err(e) => record(Err(e)),
        }
    }

    options.on_image_mode = {
        let (store, record) = (store.clone(), record.clone());
        Box::new(move |mode| record(store.borrow().save_image_mode(mode)))
    };
    options.on_voice = {
        let (store, record) = (store.clone(), record.clone());
        Box::new(move |voice| record(store.borrow().save_voice(voice)))
    };
    if let Some(destination) = destination {
        let (store, record) = (store.clone(), record.clone());
        options.on_translate_noted =
            Box::new(move || record(store.borrow().save_translate_noted(&destination)));
    }
    options.on_speed = {
        let (store, record) = (store.clone(), record.clone());
        Box::new(move |speed| record(store.borrow().save_speed(speed)))
    };
    options.on_highlights = {
        let (store, record, key) = (store.clone(), record.clone(), key.clone());
        Box::new(move |highlights| record(store.borrow_mut().save_highlights(&key, highlights)))
    };
    options.on_strokes = {
        let (store, record, key) = (store.clone(), record.clone(), key.clone());
        Box::new(move |strokes| record(store.borrow_mut().save_strokes(&key, strokes)))
    };
    options.on_bookmarks = {
        let (store, record, key) = (store.clone(), record.clone(), key.clone());
        Box::new(move |bookmarks| record(store.borrow_mut().save_bookmarks(&key, paged, bookmarks)))
    };
    match page_count {
        Some(_) => {
            options.on_page = Box::new(move |progress| record(store.borrow().save(&key, progress)))
        }
        None => {
            options.on_scroll =
                Box::new(move |scroll| record(store.borrow().save_scroll(&key, scroll)))
        }
    }
    options
}

fn is_board(target: &str) -> bool {
    target.to_ascii_lowercase().ends_with(".excalidraw")
}

/// Writes the board at `path` as an SVG or PNG picture at `to`.
fn export_board(path: &Path, to: &Path) -> ExitCode {
    if let (Ok(board), Ok(picture)) = (std::fs::canonicalize(path), std::fs::canonicalize(to))
        && board == picture
    {
        eprintln!(
            "leaf: exporting to {} would write over the board itself. Name a different .png or .svg file.",
            to.display()
        );
        return ExitCode::from(2);
    }
    if !path.exists() {
        eprintln!(
            "leaf: there's no board at {}. Name an existing .excalidraw file.",
            path.display()
        );
        return ExitCode::FAILURE;
    }
    let board = match board::Board::load(path) {
        Ok(board) => board,
        Err(e) => {
            eprintln!("leaf: {e}");
            return ExitCode::FAILURE;
        }
    };
    match boardview::export_to(&board, to) {
        Ok(()) => {
            println!("{}", to.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("leaf: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `leaf config path` names the settings file, `check` reads it as leaf
/// would, and `keys` prints every key table at its defaults, ready to copy.
fn config_command(args: &[String]) -> ExitCode {
    let path = config::default_path();
    let shown = || {
        path.as_ref().map_or_else(
            || "no settings file: neither XDG_CONFIG_HOME nor HOME is set".to_owned(),
            |path| path.display().to_string(),
        )
    };
    match args {
        [what] if what == "path" => {
            println!("{}", shown());
            ExitCode::SUCCESS
        }
        [what] if what == "check" => match config::load() {
            Ok(_) if path.as_ref().is_some_and(|path| path.exists()) => {
                println!("{} reads cleanly.", shown());
                ExitCode::SUCCESS
            }
            Ok(_) => {
                println!("{} doesn't exist, so leaf uses its defaults.", shown());
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("leaf: {error}");
                ExitCode::FAILURE
            }
        },
        // For Rex's palette: whether `[simulator] enabled` is on, as leaf
        // reads it, so the palette and the CLI never disagree.
        [what] if what == "--simulator" => {
            let enabled = config::load().is_ok_and(|config| config.simulator.enabled);
            println!("{enabled}");
            ExitCode::SUCCESS
        }
        [what] if what == "keys" => {
            println!(
                "# Every key table leaf reads from {}, with each action at its\n\
                 # default keys. Copy the lines you want to change; actions left out\n\
                 # keep these keys, and `action = []` unbinds one.\n",
                shown()
            );
            print!("{}", config::KeysConfig::defaults_toml());
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("Usage: leaf config path | check | keys");
            ExitCode::from(2)
        }
    }
}

fn board_command(path: &Path) -> ExitCode {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        eprintln!("leaf: the board needs a terminal to draw in. Run leaf board in one.");
        return ExitCode::from(2);
    }
    let config = match config::load() {
        Ok(config) => config,
        Err(error) => {
            eprintln!("leaf: {error}");
            return ExitCode::FAILURE;
        }
    };
    let snapshot = match board::Board::open(path) {
        Ok(board) => board,
        Err(e) => {
            eprintln!("leaf: {e}");
            return ExitCode::FAILURE;
        }
    };
    match boardview::run(path.to_owned(), snapshot, config.keys.board, config.board) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!(
                "leaf: the board closed after a terminal error ({e}). Open {} with `leaf board` to see what's on disk.",
                path.display()
            );
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    // leaf keeps its config and data under HOME. Windows sets USERPROFILE
    // instead, and a shell such as PowerShell leaves HOME unset, which would
    // put them in whatever folder leaf started in.
    #[cfg(windows)]
    if std::env::var_os("HOME").is_none_or(|home| home.is_empty())
        && let Some(profile) = std::env::var_os("USERPROFILE").filter(|p| !p.is_empty())
    {
        // SAFETY: nothing else runs yet; leaf starts its threads later.
        unsafe { std::env::set_var("HOME", profile) };
    }
    memory::without_large_cache();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [mode, draft, browser_pane] = args.as_slice()
        && mode == "--browser-question"
    {
        return browser_agent::compose(Path::new(draft), browser_pane);
    }
    #[cfg(target_os = "macos")]
    if let [mode, path, signal] = args.as_slice()
        && mode == "--rex-link-preview"
    {
        let signal = Path::new(signal);
        let result = open_with_ready(
            path,
            Some(format::Format::Markdown),
            Some(signal.join("ready")),
            None,
        );
        let _ = std::fs::create_dir(signal.join("finished"));
        return result;
    }
    #[cfg(target_os = "linux")]
    if let [mode, path, terminal] = args.as_slice()
        && mode == "--model-render-helper"
        && terminal == "--terminal"
    {
        return modelrender::run(Path::new(path));
    }
    // A leaf updated with `cargo install` brings its Rex plugin up to date. A
    // plugin that can't be refreshed keeps working as it was, so this is quiet.
    let installing = matches!(
        (
            args.first().map(String::as_str),
            args.get(1).map(String::as_str)
        ),
        (Some("rex" | "plugin"), Some("install" | "uninstall")) | (Some("agent"), Some("setup"))
    ) || args
        .first()
        .is_some_and(|arg| arg == "hook" || arg == "hooks");
    if !installing {
        let _ = plugin::refresh();
        skills::refresh();
    }
    #[cfg(target_os = "macos")]
    if !matches!(
        args.first().map(String::as_str),
        Some("version" | "--version" | "-V" | "upgrade" | "update")
    ) && !matches!(args.as_slice(), [rex, links, ..] if matches!(rex.as_str(), "rex" | "plugin") && links == "links")
    {
        let _ = links::prepare(false);
    }
    let Some((command, rest)) = args.split_first() else {
        if std::io::stdout().is_terminal() {
            return pick_and_open(None);
        }
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    match command.as_str() {
        "open" => match rest {
            [] => pick_and_open(None),
            [flag] if flag == "--database-url" => match std::env::var("DATABASE_URL") {
                Ok(url) if pg::recognizes(&url) => open(&url, None),
                _ => {
                    eprintln!(
                        "leaf: Set DATABASE_URL to a PostgreSQL URL, then run leaf open --database-url."
                    );
                    ExitCode::FAILURE
                }
            },
            [flag, block] if flag == "--beside" => pick_and_open(Some(block)),
            [flag, path] if flag == "--model" => open_model(Path::new(path)),
            [flag, path] if flag == "--list" => list_documents(path, false),
            [flag, path, recent] if flag == "--list" && recent == "--recent" => {
                list_documents(path, true)
            }
            _ if rest.iter().any(|arg| is_type_flag(arg)) => typed_open_command(rest),
            [target] => open(target, None),
            _ => {
                eprintln!("{USAGE}");
                ExitCode::from(2)
            }
        },
        "docs" => docs::command(rest),
        "browser" => browser::run(rest),
        "font" => readerfont::command(rest),
        #[cfg(target_os = "macos")]
        "sim" | "simulator" => simulator::run(rest),
        #[cfg(windows)]
        "sim" | "simulator" => {
            eprintln!(
                "leaf: `leaf sim` runs on macOS only, where Xcode's simulators are. In Rex, open a session on a Mac host and use Leaf: Open Simulator… there."
            );
            ExitCode::from(1)
        }
        "voices" => match rest {
            [] => voices_command(None),
            [flag, block] if flag == "--reader" => voices_command(Some(block)),
            [flag] if flag == "--list" => list_voices(),
            _ => {
                eprintln!("{USAGE}");
                ExitCode::from(2)
            }
        },
        "agents" => agents_command(rest),
        "plan" => margin::plan_command(rest),
        "review" => margin::review_command(rest),
        "design" => designview::command(rest),
        "agent" => hook::agent_command(rest),
        "hook" | "hooks" => hook::command(rest),
        "skills" | "skill" => {
            eprintln!(
                "leaf: skills are installed with `leaf agent setup`; `leaf agent skill <name>` prints one."
            );
            ExitCode::from(2)
        }
        "ui" => ui_command(rest),
        "config" => config_command(rest),
        "board" | "whiteboard" => match rest {
            [] => match board::fresh_path(Path::new(".")) {
                Ok(path) => board_command(&path),
                Err(e) => {
                    eprintln!("leaf: {e}");
                    ExitCode::FAILURE
                }
            },
            [path] if !path.starts_with('-') => board_command(Path::new(path)),
            [path, flag, to] if flag == "--export" => export_board(Path::new(path), Path::new(to)),
            [flag, _] if flag == "--export" => {
                eprintln!(
                    "leaf: name the board to export, as in leaf board sketch.excalidraw --export sketch.png."
                );
                ExitCode::from(2)
            }
            _ => {
                eprintln!("{USAGE}");
                ExitCode::from(2)
            }
        },
        "git" => git::command_line(rest),
        "diff" => {
            if rest.iter().any(|arg| arg == "-h" || arg == "--help") {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            diff_command(rest)
        }
        "pr" => {
            if rest.iter().any(|arg| arg == "-h" || arg == "--help") {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            pr_command(rest)
        }
        "comments" => {
            if rest.iter().any(|arg| arg == "-h" || arg == "--help") {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            comments_command(rest)
        }
        "ask" => {
            if rest.iter().any(|arg| arg == "-h" || arg == "--help") {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            ask_command(rest)
        }
        "rex" | "plugin" => plugin_command(rest),
        "version" | "--version" | "-V" => {
            // Older macOS upgraders already run this hook on the new binary.
            let prepare_links =
                std::env::var_os("LEAF_PREPARE_REX_LINKS").is_some_and(|value| value == "1");
            if prepare_links
                || std::env::var_os("LEAF_OFFER_TERMINAL_BROWSER").is_some_and(|value| value == "1")
            {
                browser_setup::post_install();
            }
            #[cfg(target_os = "macos")]
            if prepare_links && let Err(error) = links::prepare(true) {
                eprintln!("leaf: {error}");
                return ExitCode::FAILURE;
            }
            println!("leaf {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        "upgrade" | "update" => {
            let check_only = match rest {
                [] => false,
                [flag] if flag == "--check" => true,
                _ => {
                    eprintln!("Usage: leaf upgrade [--check]");
                    return ExitCode::from(2);
                }
            };
            match upgrade::run(check_only) {
                Ok(outcome) => {
                    println!("{outcome}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("leaf: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        "voice" => voice_command(rest),
        "play" => play_command(rest),
        "sponsor" => sponsor_command(rest),
        "sponsors" => sponsors_command(rest),
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        _ if args.iter().any(|arg| is_type_flag(arg)) => typed_open_command(&args),
        target if rest.is_empty() && is_board(target) => board_command(Path::new(target)),
        // Anything else names a document: `leaf README.md` is `leaf open README.md`.
        target if rest.is_empty() && !target.starts_with('-') => open(target, None),
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// `leaf play <file | link | words>`: an audio file, or a song or talk from the web, or found by name.
fn play_command(rest: &[String]) -> ExitCode {
    let Some(request) = online::Request::parse(rest) else {
        eprintln!(
            "Usage: leaf play <file | link | words to search for>\n  leaf play song.mp3   an audio file\n  leaf play https://youtu.be/…   a YouTube, YouTube Music, SoundCloud, Bandcamp or Spotify song link\n  leaf play daft punk one more time   the best match on YouTube Music"
        );
        return ExitCode::from(2);
    };
    // A local audio file works too.
    let source = match &request {
        online::Request::Search(words) if Path::new(words).is_file() => {
            audioview::Source::File(PathBuf::from(words))
        }
        _ => audioview::Source::Web(request),
    };
    let keys = match config::load() {
        Ok(config) => config.keys,
        Err(error) => {
            eprintln!("leaf: {error}");
            return ExitCode::FAILURE;
        }
    };
    play(source, &keys)
}

fn play(source: audioview::Source, keys: &config::KeysConfig) -> ExitCode {
    match audioview::run(source, keys.audio.clone(), keys.audio_library.clone()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("leaf: {e}");
            ExitCode::from(1)
        }
    }
}

/// Shows the document picker over this folder, then reads what was picked.
/// Shows the document picker over this folder, then reads what was picked:
/// here, or (from Rex's popover) in a new pane beside `beside`.
fn pick_and_open(beside: Option<&str>) -> ExitCode {
    let root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let store = Store::open(&progress::default_path());
    let recent = store
        .as_ref()
        .map_err(|e| e.to_string())
        .and_then(|store| store.recent(30).map_err(|e| e.to_string()))
        .unwrap_or_else(|e| {
            eprintln!("leaf: {e} The home screen still lists files here.");
            Vec::new()
        });
    // A year of days, for the heat map; without it the map is just empty.
    let usage = store
        .as_ref()
        .ok()
        .and_then(|store| store.usage_since(&usage::Date::days_ago(371).key()).ok())
        .unwrap_or_default()
        .into_iter()
        .collect();
    let target = match picker::pick(&root, recent, usage) {
        Ok(Some(target)) => target,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("leaf: the terminal failed ({e}). Name a document instead: leaf open FILE");
            return ExitCode::from(1);
        }
    };
    let Some(block) = beside else {
        return open(&target, None);
    };
    let label = target.rsplit('/').next().unwrap_or(&target).to_owned();
    match place::run_in(block, &["open".into(), target.clone()], &label) {
        Ok(_) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("leaf: couldn't open {target} in that pane ({e}). Opening it here instead.");
            open(&target, None)
        }
    }
}

/// Prints `value` as one line of JSON for the Rex plugin.
fn print_json(value: &impl serde::Serialize) -> ExitCode {
    match serde_json::to_string(value) {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("leaf: couldn't write the list as JSON ({e}).");
            ExitCode::from(1)
        }
    }
}

/// `leaf open --list PATH [--recent]`: what Rex's palette offers in `PATH`.
fn list_documents(path: &str, with_recent: bool) -> ExitCode {
    let recent = with_recent
        .then(|| {
            Store::open(&progress::default_path())
                .and_then(|store| store.recent(30))
                .ok()
        })
        .flatten();
    match palette::documents(path, recent.as_deref()) {
        Ok(listing) => print_json(&listing),
        Err(e) => {
            eprintln!("leaf: {e}");
            ExitCode::from(1)
        }
    }
}

/// `leaf voices --list`: every voice for Rex's palette, or the built-in
/// ones when Microsoft's list doesn't come within a few seconds.
fn list_voices() -> ExitCode {
    let current = Store::open(&progress::default_path())
        .ok()
        .and_then(|s| s.load_voice().ok().flatten())
        .unwrap_or_else(|| edge::DEFAULT_VOICE.to_owned());
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(edge::voices());
    });
    let voices = match receive.recv_timeout(std::time::Duration::from_secs(6)) {
        Ok(Ok(voices)) if !voices.is_empty() => voices,
        _ => edge::built_in(),
    };
    print_json(&palette::voices(&voices, &current))
}

fn agents_command(args: &[String]) -> ExitCode {
    let installed = match agent::installed() {
        Ok(installed) => installed,
        Err(error) => {
            eprintln!("leaf: {error}");
            return ExitCode::FAILURE;
        }
    };
    let pick = match args {
        [] => match agentpick::pick(&installed, agent::default_agent().as_deref()) {
            Ok(Some(agentpick::Pick::Any)) => None,
            Ok(Some(agentpick::Pick::Agent(name))) => Some(name),
            Ok(None) => return ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("leaf: the terminal failed ({e}). The agent is unchanged.");
                return ExitCode::FAILURE;
            }
        },
        [flag] if flag == "--list" => {
            return print_json(&palette::agents(
                &installed,
                agent::default_agent().as_deref(),
            ));
        }
        [flag, name] if flag == "--set" => {
            if name == palette::ANY_AGENT {
                None
            } else if let Some(agent) = installed
                .iter()
                .find(|agent| agent.name == agent::agent_id(name))
            {
                Some(agent.name.clone())
            } else {
                let names: Vec<_> = installed.iter().map(|agent| agent.name.as_str()).collect();
                let found = if names.is_empty() {
                    "none".into()
                } else {
                    names.join(", ")
                };
                eprintln!(
                    "leaf: {name} isn't an installed agent here. Installed: {found}. The agent is unchanged."
                );
                return ExitCode::from(2);
            }
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match Store::open(&progress::default_path()).and_then(|store| store.save_agent(pick.as_deref()))
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("leaf: {e} Questions still go to the agent picked before.");
            ExitCode::FAILURE
        }
    }
}

/// Shows the voices; the one picked reads in the reader pane `reader`, or
/// else becomes the default.
fn voices_command(reader: Option<&str>) -> ExitCode {
    let store = Store::open(&progress::default_path());
    let current = store
        .as_ref()
        .ok()
        .and_then(|s| s.load_voice().ok().flatten())
        .unwrap_or_else(|| edge::DEFAULT_VOICE.to_owned());
    let name = match voicepick::pick(&current) {
        Ok(Some(name)) => name,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("leaf: the terminal failed ({e}). Set a voice with leaf voice NAME.");
            return ExitCode::from(1);
        }
    };
    if let Some(block) = reader {
        // The reader saves it as the default when it switches.
        let line = format!("{}voice {name}\r", "\x1b[24~");
        match agent::rex_write(block, &line) {
            Ok(()) => return ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("leaf: the reader didn't get the voice ({e}). Saving it for next time.")
            }
        }
    }
    match store.and_then(|s| s.save_voice(&name)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("leaf: {e}");
            ExitCode::from(1)
        }
    }
}

/// `leaf ui`: says which look is on, or switches it. Open readers, diffs and
/// pull requests pick the change up within a second, and Rex's palette is
/// refreshed so its Dither UI action shows the new state.
fn ui_command(args: &[String]) -> ExitCode {
    let store = match Store::open(&progress::default_path()) {
        Ok(store) => store,
        Err(e) => {
            eprintln!("leaf: {e}");
            return ExitCode::from(1);
        }
    };
    let current = match store.load_ui() {
        Ok(ui) => ui,
        Err(e) => {
            eprintln!("leaf: {e}");
            return ExitCode::from(1);
        }
    };
    let next = match args {
        [] => {
            println!("{}", current.as_str());
            return ExitCode::SUCCESS;
        }
        [word] if word == "toggle" => current.toggled(),
        [word] => match progress::Ui::parse(word) {
            Some(ui) => ui,
            None => {
                eprintln!("Usage: leaf ui [dither | classic | toggle]");
                return ExitCode::from(2);
            }
        },
        _ => {
            eprintln!("Usage: leaf ui [dither | classic | toggle]");
            return ExitCode::from(2);
        }
    };
    if let Err(e) = store.save_ui(next) {
        eprintln!("leaf: {e} The look is still {}.", current.as_str());
        return ExitCode::from(1);
    }
    // Without Rex there's no palette to refresh, which is fine.
    let _ = plugin::note_open(&remote::state());
    println!(
        "{}",
        match next {
            progress::Ui::Dither => "Dither UI on.",
            progress::Ui::Classic => "Classic UI on. `leaf ui dither` turns the dither on.",
        }
    );
    ExitCode::SUCCESS
}

fn is_type_flag(arg: &str) -> bool {
    arg == "--type" || arg.starts_with("--type=")
}

/// Parses `[--type FORMAT | --type=FORMAT] FILE`, in either order, into the
/// file and the format to read it in.
fn typed_open_args(args: &[String]) -> Result<(String, format::Format), String> {
    let mut format = None;
    let mut target = None;
    let mut at = 0;
    while at < args.len() {
        let arg = &args[at];
        at += 1;
        let name = if arg == "--type" {
            let name = args.get(at).filter(|name| !name.starts_with('-'));
            at += 1;
            name.cloned().ok_or(
                "--type needs a format, as in `leaf --type md NOTES`. Name md, rst, html, txt or a language such as py.",
            )?
        } else if let Some(name) = arg.strip_prefix("--type=") {
            name.to_owned()
        } else if arg.starts_with('-') {
            return Err(format!(
                "{arg} can't be used with --type. Open a file as in `leaf --type md NOTES`."
            ));
        } else if target.is_some() {
            let arg = if pg::recognizes(arg) {
                "a PostgreSQL URL"
            } else {
                arg
            };
            return Err(format!(
                "leaf opens one file at a time, and {arg} is a second one. Open them one by one."
            ));
        } else {
            target = Some(arg.clone());
            continue;
        };
        if pg::recognizes(&name) {
            return Err("--type needs a file format. Open PostgreSQL with leaf open.".into());
        }
        if format.is_some() {
            return Err("--type is given twice. Name one format.".to_owned());
        }
        format = Some(format::Format::parse(&name).map_err(|e| e.to_string())?);
    }
    let target = target.ok_or("--type needs a file to open, as in `leaf --type md NOTES`.")?;
    if pg::recognizes(&target) {
        return Err("Open PostgreSQL with leaf open and omit --type.".into());
    }
    if is_url(&target) {
        return Err(format!(
            "--type reads a file, and {target} is a web page. Drop --type to read it: `leaf open {target}`."
        ));
    }
    let format = format.ok_or("--type needs a format.")?;
    Ok((target, format))
}

/// `leaf [open] --type FORMAT FILE`: reads a file in a format its name
/// doesn't show, such as a markdown file called NOTES.
fn typed_open_command(args: &[String]) -> ExitCode {
    match typed_open_args(args) {
        Ok((target, format)) => open(&target, Some(format)),
        Err(message) => {
            eprintln!("leaf: {message}");
            ExitCode::from(2)
        }
    }
}

/// Reads `first`, in `format` when `--type` named one. Documents reached
/// from it (links, neighbouring pictures) go by their own extensions.
fn open(first: &str, format: Option<format::Format>) -> ExitCode {
    if format.is_none()
        && let Some(url) = docs::recent_url(first)
    {
        return docs::command(&["--here".into(), url.into()]);
    }
    open_with_ready(first, format, None, None)
}

fn open_docs(page: docs::Page) -> ExitCode {
    let url = page.guide.url.to_string();
    open_with_ready(&url, None, None, Some(page))
}

fn open_with_ready(
    first: &str,
    format: Option<format::Format>,
    mut ready: Option<PathBuf>,
    docs: Option<docs::Page>,
) -> ExitCode {
    let mut format = format;
    let config = match config::load() {
        Ok(config) => config,
        Err(error) => {
            eprintln!("leaf: {error}");
            return ExitCode::FAILURE;
        }
    };
    if format.is_none() && pg::recognizes(first) {
        return match pg::Target::parse(first) {
            Ok(target) => open_database(
                sheetview::dbview::Source::Postgres(Box::new(target)),
                config.keys.db,
                config.keys.db_input,
            ),
            Err(error) => {
                eprintln!("leaf: {error}");
                ExitCode::FAILURE
            }
        };
    }
    std::thread::spawn(syntax::warm);
    let mut target = first.to_owned();
    let mut path_override: Option<PathBuf> = None;
    let mut guide = None;
    let mut pending = docs.map(|page| {
        guide = Some(page.guide);
        (page.doc, None, None)
    });
    let mut history = viewer::ReaderHistory::default();
    let mut seen = std::collections::HashSet::new();
    // Moving along a folder of pictures opens the reader again on each one, so
    // every picture keeps its own place, ink and bookmarks. Set while moving:
    // the direction, and how many pictures may still be skipped if one won't open.
    let mut moving: Option<(i32, usize)> = None;
    loop {
        let source_path = path_override
            .clone()
            .unwrap_or_else(|| PathBuf::from(&target));
        if pending.is_none()
            && format.is_none()
            && !is_url(&target)
            && database::recognizes(&source_path)
        {
            return open_database(
                sheetview::dbview::Source::Sqlite(source_path),
                config.keys.db,
                config.keys.db_input,
            );
        }
        if pending.is_none()
            && format.is_none()
            && !is_url(&target)
            && model::recognizes(&source_path)
        {
            return open_model(&source_path);
        }
        // Audio files picked here play in the player. Music from the web
        // plays only with `leaf play`, so a YouTube link still reads as a page.
        if pending.is_none()
            && format.is_none()
            && !is_url(&target)
            && audio::is_audio(&source_path)
        {
            return play(audioview::Source::File(source_path.clone()), &config.keys);
        }
        // Spreadsheets open in their own grid, where cells can be picked.
        if pending.is_none()
            && format.is_none()
            && !is_url(&target)
            && office::Kind::of(&source_path) == Some(office::Kind::Sheets)
        {
            return match sheetview::run(&source_path, config.keys.sheet.clone()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("leaf: {e}");
                    ExitCode::from(1)
                }
            };
        }
        let watch = (!is_url(&target)).then(|| {
            let watch = doc::Watch::new(source_path.clone());
            match &format {
                Some(format) => watch.read_as(format.clone()),
                None => watch,
            }
        });
        let (doc, viewport, notice) = match pending.take().map(Ok).unwrap_or_else(|| {
            match (&format, path_override.as_deref()) {
                (Some(format), _) => format.open(&source_path),
                (None, Some(path)) => load_file(path),
                (None, None) => load(&target),
            }
            .map(|doc| (doc, None, None))
        }) {
            Ok(loaded) => loaded,
            Err(message) => {
                if let Some((step, left)) = moving.filter(|(_, left)| *left > 0)
                    && let Some(next) = picture::neighbour(&source_path, step)
                {
                    if seen.contains(&next) {
                        return ExitCode::SUCCESS;
                    }
                    seen.insert(source_path.clone());
                    target = next.to_string_lossy().into_owned();
                    path_override = Some(next);
                    moving = Some((step, left - 1));
                    continue;
                }
                eprintln!("leaf: {message}");
                return ExitCode::from(1);
            }
        };
        let failure = Rc::new(RefCell::new(None));
        seen.insert(source_path.clone());
        let docs_key = guide.as_ref().map(docs::Guide::key);
        let mut options = resume(
            docs_key.as_deref().unwrap_or(&target),
            doc.page_count,
            &failure,
            config.translate_engine().ok().flatten(),
        );
        options.max_text_width = config.reader.max_width;
        options.max_image_rows = config.reader.max_image_rows;
        options.colorful_markdown = config.reader.colorful_markdown;
        options.hide_link_urls = config.reader.hide_link_urls;
        options.keys = config.keys.clone();
        options.outline_width = config.outline.width;
        options.picture_path = watch.as_ref().map(|_| source_path);
        options.watch = watch;
        options.start_viewport = viewport;
        options.start_notice = notice;
        options.docs = guide.take();
        if let Some(ready) = ready.take() {
            options.on_first_draw = Some(Box::new(move || std::fs::create_dir(ready)));
        }
        let result = viewer::run(doc, options, &mut history);
        if let Some(message) = failure.borrow().as_ref() {
            eprintln!("leaf: {message}");
        }
        match result {
            Ok(None) => return ExitCode::SUCCESS,
            Ok(Some(viewer::Go::Docs { page, viewport })) => {
                target = page.guide.url.to_string();
                guide = Some(page.guide);
                pending = Some((page.doc, viewport, None));
            }
            Ok(Some(viewer::Go::Neighbour { path, step })) => {
                match picture::neighbour(&path, step) {
                    Some(next) => {
                        format = None;
                        moving = Some((step, picture::in_folder(&path).len()));
                        target = next.to_string_lossy().into_owned();
                        path_override = Some(next);
                    }
                    None => return ExitCode::SUCCESS,
                }
            }
            Ok(Some(viewer::Go::Open {
                path,
                doc,
                viewport,
                notice,
            })) => {
                format = None;
                moving = None;
                target = path.to_string_lossy().into_owned();
                path_override = Some(path);
                pending = Some((doc, viewport, notice));
            }
            Err(e) => {
                eprintln!(
                    "leaf: the terminal failed ({e}). Your place and highlights up to now are saved."
                );
                return ExitCode::from(1);
            }
        }
    }
}

fn open_model(path: &Path) -> ExitCode {
    match model::open(path) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("leaf: {error}");
            ExitCode::FAILURE
        }
    }
}

fn open_database(
    source: sheetview::dbview::Source,
    keys: keymap::Keymap<dbkeys::DbAction>,
    input: keymap::Keymap<dbkeys::DbInputAction>,
) -> ExitCode {
    match sheetview::dbview::run(source, keys, input) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("leaf: {error}");
            ExitCode::FAILURE
        }
    }
}

fn diff_command(args: &[String]) -> ExitCode {
    let (request, layout) = match diff_request(args) {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("leaf: {message}");
            return ExitCode::from(2);
        }
    };
    std::thread::spawn(syntax::warm);
    let loaded = match request.load() {
        Ok(loaded) => loaded,
        Err(e) => {
            eprintln!("leaf: {e}");
            return ExitCode::from(1);
        }
    };
    let failure = Rc::new(RefCell::new(None));
    let mut options = match diff_options(&loaded.key, failure.clone()) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("leaf: {error}");
            return ExitCode::FAILURE;
        }
    };
    if let Some(layout) = layout {
        options.layout = layout;
    }
    let result = diffview::run(loaded, options).map(|_| ());
    if let Some(message) = failure.borrow().as_ref() {
        eprintln!("leaf: {message}");
    }
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!(
                "leaf: the terminal failed ({e}). Comments written up to now are saved when the store is writable."
            );
            ExitCode::from(1)
        }
    }
}

/// `leaf pr`: lists the pull requests and issues that concern you, or opens the pull request named.
fn pr_command(args: &[String]) -> ExitCode {
    let here = pr::current_forge_repo();
    let start = match args {
        [] => {
            if let Some(pr::Checkout::GitLab(project)) = &here {
                let e = pr::PrFailed::GitLabRepo {
                    project: project.clone(),
                };
                eprintln!("leaf: {e}");
                return ExitCode::from(2);
            }
            prview::Start::List
        }
        [target] => match pr::PrRef::parse(target, here.as_ref()) {
            Ok((pr, kind)) => prview::Start::Item(pr, kind),
            Err(e) => {
                eprintln!("leaf: {e}");
                return ExitCode::from(2);
            }
        },
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    std::thread::spawn(syntax::warm);
    let keys = match config::load() {
        Ok(config) => config.keys,
        Err(error) => {
            eprintln!("leaf: {error}");
            return ExitCode::FAILURE;
        }
    };
    match prview::run(start, here, pr::current_branch(), keys) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("leaf: the terminal failed ({e}). Nothing was changed on GitHub after that.");
            ExitCode::from(1)
        }
    }
}

/// Pastes a selected passage, and an optional question, into an open agent pane.
fn ask_command(args: &[String]) -> ExitCode {
    let mut title = "this document".to_owned();
    let mut question = String::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--title" => {
                i += 1;
                title = args.get(i).cloned().unwrap_or_default();
            }
            "--question" => {
                i += 1;
                question = args.get(i).cloned().unwrap_or_default();
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("leaf: unknown option {other}. The selection is read from stdin.");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }
    let mut passage = String::new();
    if !std::io::stdin().is_terminal() {
        use std::io::Read;
        if std::io::stdin().read_to_string(&mut passage).is_err() {
            eprintln!("leaf: could not read the selection.");
            return ExitCode::from(1);
        }
    }
    if passage.trim().is_empty() {
        eprintln!("leaf: select some text in the document first.");
        return ExitCode::from(2);
    }
    let context = agent::recall(&passage).unwrap_or_else(|| {
        agent::prompt(
            &title,
            None,
            &[agent::Excerpt {
                page: None,
                text: passage.clone(),
                start: 0,
                end: passage.chars().count(),
            }],
            "",
        )
    });
    let prompt = agent::with_question(&context, &question);
    match agent::deliver(&prompt) {
        Ok(found) => {
            println!("Sent to {}.", found.command);
            println!("LEAF_AGENT_BLOCK={}", found.pane);
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("leaf: {e}");
            ExitCode::from(1)
        }
    }
}

/// Shows the voice that reads aloud, or makes `name` the one from now on.
fn voice_command(args: &[String]) -> ExitCode {
    let store = match Store::open(&progress::default_path()) {
        Ok(store) => store,
        Err(e) => {
            eprintln!("leaf: {e}");
            return ExitCode::from(1);
        }
    };
    match args {
        [] => {
            let voice = store
                .load_voice()
                .ok()
                .flatten()
                .unwrap_or_else(|| edge::DEFAULT_VOICE.to_owned());
            println!("{voice}");
            ExitCode::SUCCESS
        }
        [name] if remote::is_voice_name(name) => match store.save_voice(name) {
            Ok(()) => {
                println!("leaf reads in {name} from now on.");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("leaf: {e}");
                ExitCode::from(1)
            }
        },
        _ => {
            eprintln!(
                "leaf: name one voice, such as en-GB-SoniaNeural. In a document, s searches every voice."
            );
            ExitCode::from(2)
        }
    }
}

fn plugin_command(args: &[String]) -> ExitCode {
    match args.first().map(String::as_str) {
        // The plugin asks at load which actions to offer: the kinds open,
        // such as "document diff", or "idle", then the look, "dither" or "classic".
        Some("state") => {
            println!("{}", remote::state());
            ExitCode::SUCCESS
        }
        // leaf rex place BLOCK LABEL -- ARGS: the palette's way to run leaf
        // in the pane it was called from.
        Some("place") => match args {
            [_, block, label, dash, rest @ ..] if dash == "--" && !rest.is_empty() => {
                match place::run_in(block, rest, label) {
                    Ok(place::Placed::InPane) => ExitCode::SUCCESS,
                    Ok(place::Placed::Beside) => {
                        println!("That pane was busy, so leaf opened beside it.");
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        eprintln!("leaf: {e}");
                        ExitCode::from(1)
                    }
                }
            }
            _ => {
                eprintln!("leaf: use leaf rex place BLOCK LABEL -- ARGS");
                ExitCode::from(2)
            }
        },
        // leaf rex links on|off: a Markdown path cmd-clicked in Rex opens
        // beside the focused pane.
        Some("links") => links::command(&args[1..]),
        Some("install") => match plugin::install() {
            Ok(message) => {
                println!("{message}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("leaf: {e}");
                ExitCode::from(1)
            }
        },
        Some("uninstall") => match plugin::uninstall() {
            Ok(message) => {
                println!("{message}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("leaf: {e}");
                ExitCode::from(1)
            }
        },
        Some("-h" | "--help") | None => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!(
                "leaf: unknown command {other}. Use leaf rex install, leaf rex uninstall or leaf rex links on."
            );
            ExitCode::from(2)
        }
    }
}

/// Lists saved review comments so an editor, script or agent can pick them up.
fn comments_command(args: &[String]) -> ExitCode {
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            other => {
                eprintln!("leaf: unknown option {other}. Run `leaf comments --help` for usage.");
                return ExitCode::from(2);
            }
        }
    }
    let store = match Store::open(&progress::default_path()) {
        Ok(store) => store,
        Err(e) => {
            eprintln!("leaf: {e}");
            return ExitCode::from(1);
        }
    };
    let comments = match store.load_all_diff_comments() {
        Ok(comments) => comments,
        Err(e) => {
            eprintln!("leaf: {e}");
            return ExitCode::from(1);
        }
    };
    if json {
        print!("{}", comments_json(&comments));
    } else if comments.is_empty() {
        println!("No comments.");
    } else {
        for keyed in &comments {
            let comment = &keyed.saved.comment;
            println!(
                "{}  {}  {}",
                comment.label(),
                comment.anchor.side.as_str(),
                comment.state.label()
            );
            println!("  {}", keyed.key);
            for line in comment.body.lines() {
                println!("  {line}");
            }
            println!();
        }
    }
    ExitCode::SUCCESS
}

fn comments_json(comments: &[progress::KeyedComment]) -> String {
    use std::fmt::Write as _;

    if comments.is_empty() {
        return "[]\n".to_owned();
    }
    let mut out = String::from("[\n");
    for (index, keyed) in comments.iter().enumerate() {
        let comment = &keyed.saved.comment;
        let _ = writeln!(out, "  {{");
        let _ = writeln!(out, "    \"key\": \"{}\",", github::json_escape(&keyed.key));
        let _ = writeln!(out, "    \"id\": {},", keyed.saved.id);
        let _ = writeln!(
            out,
            "    \"file\": \"{}\",",
            github::json_escape(&comment.anchor.file)
        );
        let _ = writeln!(out, "    \"side\": \"{}\",", comment.anchor.side.as_str());
        let _ = writeln!(out, "    \"start_line\": {},", comment.anchor.start_line);
        let _ = writeln!(out, "    \"end_line\": {},", comment.anchor.end_line);
        let _ = writeln!(out, "    \"state\": \"{}\",", comment.state.as_str());
        let _ = writeln!(
            out,
            "    \"body\": \"{}\"",
            github::json_escape(&comment.body)
        );
        let comma = if index + 1 == comments.len() { "" } else { "," };
        let _ = writeln!(out, "  }}{comma}");
    }
    out.push_str("]\n");
    out
}

/// Opens the comment store and the comments saved for this diff. A store that
/// can't be opened only means comments last for this run. Settings that can't
/// be read stop the diff before it opens, as they stop the reader.
fn diff_options(
    key: &str,
    failure: Rc<RefCell<Option<String>>>,
) -> Result<diffview::Options, config::ConfigFailed> {
    let config = config::load()?;
    let mut options = diffview::Options {
        comments: Vec::new(),
        store: None,
        failure: failure.clone(),
        tabs: false,
        layout: diffview::Layout::Split,
        wrap: config.diff.wrap,
        auto_refresh: config.diff.auto_refresh,
        keys: config.keys,
        outline_width: config.outline.width,
        margin: margin::diff_margin(key, failure.clone()),
    };
    match Store::open(&progress::default_path()) {
        Ok(store) => {
            match store.load_diff_comments(key) {
                Ok(comments) => options.comments = comments,
                Err(e) => *failure.borrow_mut() = Some(e.to_string()),
            }
            match store.load_diff_layout() {
                Ok(layout) => options.layout = layout.unwrap_or_default(),
                Err(e) => *failure.borrow_mut() = Some(e.to_string()),
            }
            options.store = Some(store);
        }
        Err(e) => *failure.borrow_mut() = Some(e.to_string()),
    }
    // `[diff] layout` wins over the layout last used.
    if let Some(layout) = config.diff.layout {
        options.layout = layout;
    }
    Ok(options)
}

fn is_patch(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("diff") || extension.eq_ignore_ascii_case("patch")
        })
}

fn looks_like_range(spec: &str) -> bool {
    spec.contains("..") || spec.contains('~') || spec.contains('^') || spec == "@"
}

fn set_origin(
    slot: &mut Option<diff::Origin>,
    origin: diff::Origin,
    what: &str,
) -> Result<(), String> {
    if slot.is_some() {
        return Err(format!(
            "{what} can't be combined with another diff source. Use one of a path, a range, a patch file or a GitHub link."
        ));
    }
    *slot = Some(origin);
    Ok(())
}

/// Parses `leaf diff` arguments into a request, discovering the repository and
/// making paths relative to its root, and the layout to open it in.
fn diff_request(args: &[String]) -> Result<(diff::Request, Option<diffview::Layout>), String> {
    let mut origin: Option<diff::Origin> = None;
    let mut layout = None;
    let mut base: Option<String> = None;
    let mut paths: Vec<String> = Vec::new();
    let mut options = true;
    let mut at = 0;
    while at < args.len() {
        let arg = &args[at];
        at += 1;
        if options && arg == "--" {
            options = false;
            continue;
        }
        if options && arg.starts_with('-') {
            let (flag, inline) = match arg.split_once('=') {
                Some((flag, value)) => (flag, Some(value.to_owned())),
                None => (arg.as_str(), None),
            };
            let value = |at: &mut usize| -> Result<String, String> {
                if let Some(value) = inline.clone() {
                    return Ok(value);
                }
                let value = args.get(*at).cloned().ok_or_else(|| {
                    format!("{flag} needs a value, such as `{flag} main`. See `leaf diff --help`.")
                })?;
                *at += 1;
                Ok(value)
            };
            match flag {
                "--staged" | "-s" => {
                    set_origin(&mut origin, diff::Origin::Staged, "--staged")?;
                }
                "--branch" | "-b" => {
                    set_origin(&mut origin, diff::Origin::Branch { base: None }, "--branch")?;
                }
                "--inline" | "-i" => layout = Some(diffview::Layout::Inline),
                "--base" => base = Some(value(&mut at)?),
                "--range" | "-r" => {
                    let spec = value(&mut at)?;
                    set_origin(&mut origin, diff::Origin::Range { spec }, "--range")?;
                }
                "--patch" => {
                    let path = value(&mut at)?;
                    set_origin(
                        &mut origin,
                        diff::Origin::Patch {
                            path: PathBuf::from(path),
                        },
                        "--patch",
                    )?;
                }
                other => {
                    return Err(format!(
                        "Unknown option {other}. Run `leaf diff --help` for the options."
                    ));
                }
            }
            continue;
        }
        let lower = arg.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            if github::Resource::parse_url(arg).is_none() {
                return Err(github::GithubFailed::NotForge { url: arg.clone() }.to_string());
            }
            set_origin(&mut origin, diff::Origin::Github { url: arg.clone() }, arg)?;
            continue;
        }
        let path = Path::new(arg);
        if path.is_file() && is_patch(path) {
            set_origin(
                &mut origin,
                diff::Origin::Patch {
                    path: path.to_owned(),
                },
                arg,
            )?;
            continue;
        }
        if looks_like_range(arg) {
            set_origin(&mut origin, diff::Origin::Range { spec: arg.clone() }, arg)?;
            continue;
        }
        paths.push(arg.clone());
    }

    if let Some(base) = base {
        match origin {
            None => origin = Some(diff::Origin::Branch { base: Some(base) }),
            Some(diff::Origin::Branch { base: None }) => {
                origin = Some(diff::Origin::Branch { base: Some(base) })
            }
            Some(_) => {
                return Err(format!(
                    "--base {base} compares a branch with a base, so it can't be combined with a staged, ranged, patch or GitHub diff."
                ));
            }
        }
    }

    let cwd = std::env::current_dir().unwrap_or_default();
    let discover = |start: &Path| diff::Repo::discover(start).ok();
    let repo = paths
        .first()
        .map(Path::new)
        .and_then(discover)
        .or_else(|| discover(&cwd));

    // A name that isn't on disk may still be a branch or commit.
    let mut files = Vec::new();
    for path in paths {
        if Path::new(&path).exists() {
            let repo = repo.as_ref().ok_or_else(|| {
                diff::DiffFailed::NotRepo {
                    path: Path::new(&path).to_owned(),
                }
                .to_string()
            })?;
            let canonical = std::fs::canonicalize(&path).map_err(|e| {
                format!(
                    "Could not read {path} ({e}). Check that it exists and is readable, then try again."
                )
            })?;
            let inside = canonical.strip_prefix(&repo.root).map_err(|_| {
                format!(
                    "{path} is outside the repository at {}. Run leaf diff from inside the repository, or point it at a path in the same repository.",
                    repo.root.display()
                )
            })?;
            let relative = inside.to_string_lossy().replace('\\', "/");
            if !relative.is_empty() {
                files.push(relative);
            }
            continue;
        }
        if let Some(repo) = &repo
            && repo.has_rev(&path)
        {
            set_origin(
                &mut origin,
                diff::Origin::Range { spec: path.clone() },
                &path,
            )?;
            continue;
        }
        return Err(format!(
            "{path} is not a file, a directory, a revision in this repository, or a GitHub link. Check the path, or pass a revision with `--range {path}`."
        ));
    }

    let origin = origin.unwrap_or(diff::Origin::Working);
    let local = matches!(
        origin,
        diff::Origin::Working
            | diff::Origin::Staged
            | diff::Origin::Branch { .. }
            | diff::Origin::Range { .. }
    );
    if local && repo.is_none() {
        return Err(diff::DiffFailed::NotRepo { path: cwd }.to_string());
    }
    Ok((
        diff::Request {
            origin,
            repo,
            paths: files,
        },
        layout,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::comment::{Anchor, Comment, Side, State};
    use crate::progress::{KeyedComment, SavedComment};

    fn keyed(body: &str) -> KeyedComment {
        KeyedComment {
            key: "diff:git:/repo:working".to_owned(),
            saved: SavedComment {
                id: 7,
                comment: Comment {
                    anchor: Anchor {
                        file: "src/main.rs".to_owned(),
                        side: Side::New,
                        start_line: 11,
                        end_line: 12,
                    },
                    body: body.to_owned(),
                    state: State::Draft,
                },
            },
        }
    }

    #[test]
    fn comments_json_carries_the_key_and_anchor() {
        let json = comments_json(&[keyed("why?\nreally")]);
        assert!(json.starts_with("[\n  {\n"));
        assert!(json.contains("\"key\": \"diff:git:/repo:working\""));
        assert!(json.contains("\"id\": 7"));
        assert!(json.contains("\"file\": \"src/main.rs\""));
        assert!(json.contains("\"side\": \"new\""));
        assert!(json.contains("\"start_line\": 11"));
        assert!(json.contains("\"end_line\": 12"));
        assert!(json.contains("\"state\": \"draft\""));
        assert!(json.contains("\"body\": \"why?\\nreally\""));
        assert!(json.ends_with("\n  }\n]\n"));
    }

    #[test]
    fn no_comments_is_an_empty_json_list() {
        assert_eq!(comments_json(&[]), "[]\n");
    }

    fn words(args: &str) -> Vec<String> {
        args.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn type_goes_before_or_after_the_file_with_or_without_an_equals_sign() {
        let expected = Ok(("NOTES".to_owned(), format::Format::Markdown));
        assert_eq!(typed_open_args(&words("--type md NOTES")), expected);
        assert_eq!(typed_open_args(&words("NOTES --type md")), expected);
        assert_eq!(typed_open_args(&words("--type=md NOTES")), expected);
    }

    #[test]
    fn type_without_a_format_a_file_or_with_a_web_page_is_refused() {
        for args in [
            "--type",
            "NOTES --type",
            "--type md",
            "--type md a b",
            "--type nope NOTES",
        ] {
            assert!(typed_open_args(&words(args)).is_err(), "{args}");
        }
        let refused = typed_open_args(&words("--type html https://example.com")).unwrap_err();
        assert!(refused.contains("Drop --type"), "{refused}");
    }
}
