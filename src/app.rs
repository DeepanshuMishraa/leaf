//! Leaf's host and shared services for linked and separately installed views.

#[path = "../extensions/builtin/agents/command.rs"]
mod agents_command;
#[path = "../extensions/builtin/aloud/command.rs"]
mod aloud_command;
#[path = "../extensions/builtin/audio/command.rs"]
mod audio_command;
#[path = "../extensions/builtin/board/command.rs"]
mod board_command;
#[path = "../extensions/builtin/mod.rs"]
mod builtin;
#[path = "../extensions/builtin/diff/command.rs"]
mod diff_command;
mod extcatalog;
mod extension;
mod extmanifest;
mod extstore;
mod extview;
pub mod native;
#[path = "../extensions/builtin/pr/command.rs"]
mod pr_command;
#[path = "../extensions/builtin/reader/command.rs"]
mod reader_command;
#[path = "../extensions/builtin/sponsors/command.rs"]
mod sponsors_command;
pub use builtin::Feature;
use builtin::Feature::*;
#[cfg(test)]
use diff_command::comments_json;
use diff_command::{diff_options, diff_request};
use reader_command::{OFFICE_LOADER, load_file, open_docs, open_with_ready};
#[cfg(test)]
use reader_command::{OpenOptions, load, reader_open_args};
#[path = "../extensions/builtin/agents/agent.rs"]
mod agent;
#[path = "../extensions/builtin/agents/agentpick.rs"]
mod agentpick;
#[path = "../extensions/builtin/aloud/aloud.rs"]
mod aloud;
mod art;
#[path = "../extensions/builtin/web/article.rs"]
mod article;
#[path = "../extensions/builtin/audio/audio.rs"]
mod audio;
#[path = "../extensions/builtin/audio/audiokeys.rs"]
mod audiokeys;
#[path = "../extensions/builtin/audio/audiolibrary.rs"]
mod audiolibrary;
#[path = "../extensions/builtin/audio/audioview.rs"]
mod audioview;
#[path = "../extensions/builtin/board/board.rs"]
mod board;
#[path = "../extensions/builtin/board/boardkeys.rs"]
mod boardkeys;
#[path = "../extensions/builtin/board/boardsvg.rs"]
mod boardsvg;
#[path = "../extensions/builtin/board/boardview.rs"]
mod boardview;
#[path = "../extensions/builtin/browser/browser.rs"]
mod browser;
#[path = "../extensions/builtin/browser/browser_agent.rs"]
mod browser_agent;
#[path = "../extensions/builtin/browser/browser_setup.rs"]
mod browser_setup;
#[path = "../extensions/builtin/browser/browserkeys.rs"]
mod browserkeys;
#[path = "../extensions/builtin/browser/browserlog.rs"]
mod browserlog;
#[path = "../extensions/builtin/browser/browserview.rs"]
mod browserview;
#[path = "../extensions/builtin/audio/captions.rs"]
mod captions;
#[path = "../extensions/builtin/office/chart.rs"]
mod chart;
mod comment;
mod config;
#[path = "../extensions/builtin/sheets/csvfile.rs"]
mod csvfile;
#[path = "../extensions/builtin/sqlite/database.rs"]
mod database;
#[path = "../extensions/builtin/sqlite/dbkeys.rs"]
mod dbkeys;
#[path = "../extensions/builtin/design/design.rs"]
mod design;
#[path = "../extensions/builtin/design/designchrome.rs"]
mod designchrome;
#[path = "../extensions/builtin/design/designnotes.rs"]
mod designnotes;
#[path = "../extensions/builtin/design/designview.rs"]
mod designview;
#[path = "../extensions/builtin/diff/diff.rs"]
mod diff;
mod diffblock;
#[path = "../extensions/builtin/diff/diffedit.rs"]
mod diffedit;
#[path = "../extensions/builtin/diff/diffkeys.rs"]
mod diffkeys;
#[path = "../extensions/builtin/review/diffreview.rs"]
mod diffreview;
mod difftint;
#[path = "../extensions/builtin/diff/diffview.rs"]
mod diffview;
pub mod doc;
#[path = "../extensions/builtin/docs/docindex.rs"]
mod docindex;
#[path = "../extensions/builtin/docs/docs.rs"]
mod docs;
#[path = "../extensions/builtin/office/drawing.rs"]
mod drawing;
#[path = "../extensions/builtin/aloud/edge.rs"]
mod edge;
mod filelock;
mod find;
mod follow;
mod font;
mod forgejo;
mod forgenet;
mod format;
#[path = "../extensions/builtin/aloud/gec.rs"]
mod gec;
#[path = "../extensions/builtin/git/git.rs"]
mod git;
#[path = "../extensions/builtin/git/gitagent.rs"]
mod gitagent;
#[path = "../extensions/builtin/git/gitcommit.rs"]
mod gitcommit;
#[path = "../extensions/builtin/git/gitgraph.rs"]
mod gitgraph;
mod github;
#[path = "../extensions/builtin/git/gitkeys.rs"]
mod gitkeys;
mod gitlab;
#[path = "../extensions/builtin/git/gitlist.rs"]
mod gitlist;
#[path = "../extensions/builtin/git/gitops.rs"]
mod gitops;
#[path = "../extensions/builtin/git/gitpatch.rs"]
mod gitpatch;
#[path = "../extensions/builtin/git/gitreview.rs"]
mod gitreview;
#[path = "../extensions/builtin/git/gitview.rs"]
mod gitview;
#[path = "../extensions/builtin/sheets/grid.rs"]
mod grid;
mod helper;
mod highlight;
mod home;
#[path = "../extensions/builtin/agents/hook.rs"]
mod hook;
mod host;
#[path = "../extensions/builtin/reader/html.rs"]
mod html;
mod hue;
mod keyboard;
mod keymap;
mod kitty;
mod linediff;
mod links;
mod look;
mod margin;
#[path = "../extensions/builtin/reader/markdown.rs"]
mod markdown;
mod math;
mod memory;
mod mermaid;
#[path = "../crates/leaf-app/src/model.rs"]
pub mod model;
mod mono;
mod news;
#[path = "../extensions/builtin/office/office.rs"]
pub mod office;
#[path = "../extensions/builtin/audio/online.rs"]
mod online;
mod ooxml;
mod outline;
mod palette;
#[path = "../crates/leaf-app/src/pdf.rs"]
pub mod pdf;
#[path = "../extensions/builtin/postgres/pg.rs"]
mod pg;
mod picker;
#[path = "../extensions/builtin/pictures/picture.rs"]
mod picture;
mod place;
#[path = "../extensions/builtin/plan/planblocks.rs"]
mod planblocks;
#[path = "../extensions/builtin/plan/plankeys.rs"]
mod plankeys;
#[path = "../extensions/builtin/plan/planview.rs"]
mod planview;
#[path = "../extensions/builtin/audio/player.rs"]
mod player;
mod plugin;
mod popover;
#[path = "../extensions/builtin/pr/pr.rs"]
mod pr;
#[cfg(target_os = "macos")]
mod prefs;
#[path = "../extensions/builtin/pr/prkeys.rs"]
mod prkeys;
mod prmedia;
mod progress;
#[path = "../extensions/builtin/pr/prstatus.rs"]
mod prstatus;
#[path = "../extensions/builtin/pr/prview.rs"]
mod prview;
#[path = "../extensions/builtin/reader/readerfont.rs"]
mod readerfont;
#[path = "../extensions/builtin/reader/readerkeys.rs"]
mod readerkeys;
#[path = "../extensions/builtin/reader/readertext.rs"]
mod readertext;
mod remote;
mod render;
mod resume;
mod review;
#[cfg(unix)]
mod rexblock;
mod rextheme;
#[path = "../extensions/builtin/reader/rst.rs"]
mod rst;
mod scale;
mod scheme;
mod shape;
#[path = "../extensions/builtin/sheets/sheet.rs"]
mod sheet;
#[path = "../extensions/builtin/sheets/sheetkeys.rs"]
mod sheetkeys;
#[path = "../extensions/builtin/sheets/sheetview.rs"]
mod sheetview;
// Only macOS runs `leaf sim`; elsewhere these are compiled but unused.
#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[path = "../extensions/builtin/sim/androidgrpc.rs"]
mod androidgrpc;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[path = "../extensions/builtin/sim/androidsim.rs"]
mod androidsim;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[path = "../extensions/builtin/sim/simmodels.rs"]
mod simmodels;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[path = "../extensions/builtin/sim/simsnap.rs"]
mod simsnap;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[path = "../extensions/builtin/sim/simulator.rs"]
mod simulator;
mod skills;
#[path = "../extensions/builtin/office/slides.rs"]
mod slides;
#[path = "../extensions/builtin/audio/spectrum.rs"]
mod spectrum;
mod spinner;
#[path = "../extensions/builtin/sponsors/sponsors.rs"]
mod sponsors;
#[path = "../extensions/builtin/sqlite/sqlcomplete.rs"]
mod sqlcomplete;
#[path = "../extensions/builtin/audio/stream.rs"]
mod stream;
mod stroke;
mod syntax;
mod tempo;
#[path = "../extensions/builtin/reader/text.rs"]
mod text;
mod textbox;
mod theme;
#[path = "../extensions/builtin/translate/translate.rs"]
mod translate;
mod typeset;
mod upgrade;
mod usage;
mod video;
#[path = "../extensions/builtin/reader/viewer.rs"]
mod viewer;
#[path = "../extensions/builtin/aloud/voicepick.rs"]
mod voicepick;
#[path = "../extensions/builtin/audio/waveform.rs"]
mod waveform;
mod windowtitle;
#[path = "../extensions/builtin/office/word.rs"]
mod word;

use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;

use progress::Store;

fn picker_usage(enabled: impl Fn(Feature) -> bool) -> String {
    let types = [
        (Reader, "file.pdf | file.epub | file.md | file.html"),
        (Docs, "docs:https://example.org/manual"),
        (Office, "office file"),
        (Sheets, "spreadsheet"),
        (Pictures, "picture"),
        (Audio, "audio"),
        (Sqlite, "SQLite"),
        (Postgres, "postgres://"),
        (Models, "3D model"),
        (Web, "url"),
    ];
    let options: Vec<_> = types
        .into_iter()
        .filter_map(|(feature, name)| enabled(feature).then_some(name))
        .collect();
    if options.is_empty() {
        "Usage: leaf extension list   choose a file viewer".to_owned()
    } else {
        format!(
            "Usage: leaf [open] [{}]   (nothing named: pick one)",
            options.join(" | ")
        )
    }
}

fn usage() -> String {
    let mut usage = picker_usage(Feature::enabled);
    let commands = [
        (
            Some(Reader),
            "[open] --type <md | rst | html | txt | language> <file>   read a file in a format its name doesn't show",
        ),
        (
            Some(Reader),
            "[open] --heading <slug> <file>   start at a heading in a local Markdown file",
        ),
        (
            Some(Browser),
            "[open] --browser | --reader <file>   open a file in leaf browser or the reader, whatever [reader] pdf and html say",
        ),
        (
            Some(Models),
            "open --model <file>   open a local file as a 3D model on macOS or Linux",
        ),
        (
            Some(Docs),
            "docs [--here] <name | url> [topic ...]   read documentation, F searches topics",
        ),
        (
            Some(Diff),
            "diff [options] [path | revision | pull request or merge request url]",
        ),
        (
            Some(Git),
            "git [path]          stage, review and commit changes in a Git worktree",
        ),
        (
            Some(Pr),
            "pr [number | owner/repo#number | group/project!number | url]   browse your queue or the current repository; a link opens a pull request, merge request or issue (also leaf mr)",
        ),
        (
            Some(Audio),
            "play <file | link | words>   play an audio file, a song from YouTube, YouTube Music, SoundCloud, Bandcamp or a Spotify link, or the best match for the words",
        ),
        (
            Some(Browser),
            "browser [--webkit | --overlay] [URL]   open Terminal Browser, with built-in WebKit modes on macOS",
        ),
        (
            Some(Browser),
            "browser setup     offer to install Terminal Browser",
        ),
        (
            Some(Browser),
            "browser bar [minimal | full | toggle]   set the built-in WebKit browser's address bar mode",
        ),
        (
            Some(Sim),
            "sim [install | list | open <udid> | tap | swipe | type | screenshot | …]   iOS and Android simulators in Rex (leaf sim help)",
        ),
        (
            Some(Plan),
            "plan [--wait | --print] <plan.md>   review a plan block by block and send the verdict",
        ),
        (
            Some(Review),
            "review [--wait | --print] [diff options] [source]   review changes file by file and send the verdict",
        ),
        (
            Some(Agents),
            "agent setup [--yes] [--dry-run]   set up agents, skills and plan review hooks",
        ),
        (
            Some(Design),
            "design <file.leaf>   show an HTML/CSS design on a canvas, inspect layers and comment for the agent, on macOS",
        ),
        (
            Some(Design),
            "design new | check | tree | comments <file.leaf>   start, check, outline or print a design's comments",
        ),
        (
            Some(Board),
            "board [file.excalidraw]   draw on a whiteboard with the agent (default: a new board-<words>.excalidraw here)",
        ),
        (
            Some(Board),
            "board <file.excalidraw> --export <out.png | out.svg>   save the board as a picture",
        ),
        (Some(Diff), "comments [--json]"),
        (
            Some(Agents),
            "ask --title <name> [--question <text>]   (selection on stdin)",
        ),
        (
            None,
            "rex install [--plugin-only] | uninstall   manage Leaf's Rex plugin",
        ),
        (
            Some(Reader),
            "rex links on | off  open Markdown cmd-clicked in Rex in a Leaf pane beside, on macOS",
        ),
        (
            Some(Aloud),
            "voice [name]        show or set the voice that reads aloud",
        ),
        (
            Some(Aloud),
            "voices              pick a voice from every voice there is",
        ),
        (
            Some(Reader),
            "font list           list installed reader fonts",
        ),
        (
            Some(Reader),
            "font select <font>  use an installed font by name or ID",
        ),
        (Some(Reader), "font reset          use the terminal font"),
        (
            Some(Reader),
            "font --pick         pick a font, shown in open readers as you move",
        ),
        (
            Some(Agents),
            "agents              pick the installed agent questions go to",
        ),
        (
            None,
            "ui [dither | classic | toggle]   show or switch the dithered look (classic: as before)",
        ),
        (
            None,
            "config [path | check | keys | translate]   where settings live, whether they read, keys, translation setup",
        ),
        (
            None,
            "extension list | info | install | run | disable | enable | remove | update | rollback | cleanup | check | profile | manage",
        ),
        (
            None,
            "open extensions     find, install and manage extensions",
        ),
        (None, "version             print the installed version"),
        (
            None,
            "upgrade [--check]   install the newest release (--check: only say if there is one)",
        ),
        (
            Some(Sponsors),
            "sponsor             open leaf's sponsor page in the browser",
        ),
        (
            Some(Sponsors),
            "sponsors            everyone who sponsors leaf",
        ),
    ];
    for (owner, command) in commands {
        if owner.is_none_or(Feature::enabled) {
            usage.push_str("\n       leaf ");
            usage.push_str(command);
        }
    }
    extension::append_usage(&mut usage);
    let mut section = |text: &str| {
        usage.push_str("\n\n");
        usage.push_str(text);
    };
    if Diff.enabled() {
        section(
            "Diff options:
  --unstaged, -u     working tree against the Git index, including untracked files
  --staged           staged changes
  --branch           working tree (including untracked files) against the branch's merge base
  --base <ref>       like --branch, with <ref> as the base branch
  --range <spec>     a revision or range in the checkout's own syntax, such as main...HEAD in Git
  --patch <file>     a .diff or .patch file
  --inline           one column, removed lines above added ones (i switches)

Diff keys: j/k move, e edit local line, V visual, c comment, m comments, / find (n/N next/previous),
f files, t/T outline, y copy, o other side, i split/inline, W wrap, r reload, ? keys, q quit",
        );
    }
    if Pr.enabled() {
        section("Pull request keys: tab summary/timeline, 3 code, m merge, x close/reopen, r ready/draft,
a approve, c comment, ] [ pick a comment, enter reply, o browser, y copy, R reload,
? keys, q back
Issue keys: tab summary/timeline, x close as completed/not planned or reopen, c comment,
] [ pick a comment, enter reply, o browser, y copy link, R reload, ? keys, q back");
    }
    if Diff.enabled() {
        section(
            "Comments: leaf comments lists every saved review comment with its diff key.
  --json prints them for tools and agents.",
        );
    }
    let ask = |hint| if Agents.enabled() { hint } else { "" };
    if Reader.enabled() {
        section(&format!(
            "Reader keys: ←/→ page, j/k scroll, ctrl+d/u half, space/b screen, g/G ends, : go to page, t outline beside the text (T over it), m bookmark, ' bookmarks, f find (n/N next/previous), i painted images, drag select + copy{}, y highlight, 1-6 color, d pen, e eraser, v move ink, ! guide, ? keys, q quit",
            ask(", @ or ctrl+enter send the selection, with the lines around it, to an agent")
        ));
    }
    if Audio.enabled() {
        section(
            "Audio keys: space play/pause, ←/→ seek 5s, H/L seek 30s, g start, ] 1×/1.5×/2×, [ > slower/faster, = normal speed, ↑/↓ volume, c captions (macOS), click the waveform to seek, ? keys, q quit",
        );
    }
    if Postgres.enabled() {
        section(
            "Database connections: leaf open postgres://user@host/database or leaf open --database-url",
        );
    }
    if Postgres.enabled() || Sqlite.enabled() {
        section(
            "Database keys: t show or hide sidebar, tab focus sidebar, [ ] switch, i columns, x SQL, ctrl+r run SQL, - + change row batch, r refresh, ? keys, q quit",
        );
    }
    if Sheets.enabled() {
        section(&format!(
            "Sheet keys: arrows/hjkl or click move, shift+arrows/HJKL or drag select, g/G first/last row, 0/$ first/last column, / find (n/N), : go to a cell, s sort, F filter, y copy{}, [ ] sheets, < > column width, e edit, x empty, o/O add a row, D delete rows, I add a column, X delete columns, u/U undo/redo, ctrl+s save (CSV and TSV), ? keys, q quit",
            ask(", @ ask the agent about the cells")
        ));
    }
    if Board.enabled() {
        section(&format!("Board keys: v select, h hand, r box, d diamond, o ellipse, a arrow, l line, p pen, t text,
F frame, e eraser, drag to draw, move or resize, the knob turns, double-click or enter writes text,
1-6 color, b fill, s dashes, w width, k hand-drawn, m arrowhead, n font, < > text size,
[ ] {{ }} stack order, g/G group, ctrl+d duplicate, ctrl+c/x/v copy, cut, paste, x delete,
u/U undo/redo, arrows nudge or pan, ctrl+scroll or +/- zoom, f fit, i pictures or dots,
E export{}, ? keys, q quit", ask(", @ ask the agent (it draws by editing the file)")));
    }
    section(
        "Rex: leaf rex install puts enabled features and extension management in the command palette.",
    );
    usage
}

pub(crate) fn is_url(target: &str) -> bool {
    let lower = target.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// `leaf config path` names the settings file, `check` reads it as leaf
/// would, `keys` prints every key table at its defaults and `translate` an
/// example `[translate]` table, both ready to copy.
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
        [what] if what == "check" => match config::check() {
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
            let enabled =
                Sim.enabled() && config::load_for(Sim).is_ok_and(|config| config.simulator.enabled);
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
        [what] if what == "translate" => {
            println!(
                "# Add one of these to {}, then reopen your file.\n",
                shown()
            );
            print!("{}", translate::EXAMPLE);
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("Usage: leaf config path | check | keys | translate");
            ExitCode::from(2)
        }
    }
}

fn init() {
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
    resume::init();
}

static HOST: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

fn executable() -> std::io::Result<PathBuf> {
    HOST.get().cloned().map_or_else(std::env::current_exe, Ok)
}

pub fn provider(run: fn(&[String]) -> ExitCode) -> ExitCode {
    init();
    builtin::init(None);
    if let Some(host) = std::env::var_os("LEAF_HOST")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        let _ = HOST.set(host);
    }
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("leaf: start this extension with the leaf command.");
        return ExitCode::from(2);
    }
    let _resume = resume::start(&args, false);
    finish_view(run(&args))
}

pub type Dispatcher = fn(Feature, &[String]) -> ExitCode;

pub fn launch(linked: Option<Dispatcher>) -> ExitCode {
    finish_view(launch_inner(linked))
}

fn finish_view(code: ExitCode) -> ExitCode {
    #[cfg(unix)]
    if code != ExitCode::SUCCESS
        && std::env::var_os(rexblock::WORKER).is_some()
        && std::io::stdin().is_terminal()
        && !std::env::args().any(|a| {
            matches!(
                a.as_str(),
                "--docs-pane" | "--rex-pane" | "--rex-link-preview"
            )
        })
    {
        eprintln!("Press enter to close this block.");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
    code
}

fn launch_inner(linked: Option<Dispatcher>) -> ExitCode {
    init();
    builtin::init(linked);
    if linked.is_none()
        && let Ok(store) = extstore::Store::here()
        && let Err(why) = store.resume_install()
    {
        eprintln!(
            "leaf: couldn't finish an interrupted install ({why}). Check the extension directory and run `leaf version` again."
        );
        return ExitCode::FAILURE;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(unix)]
    if args == ["rex", "--blocks"] || args == ["rex", "--blocks", "--no-resume"] {
        return rexblock::serve(args.len() == 2);
    }
    #[cfg(unix)]
    if args == ["rex", "--block-args"] {
        return if serde_json::from_reader::<_, Vec<String>>(std::io::stdin().lock())
            .is_ok_and(|args| rexblock::public_args(&args))
        {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    #[cfg(unix)]
    if let Some(code) = rexblock::interactive(&args) {
        return code;
    }
    if let [mode, ..] = args.as_slice() {
        if mode == "extension" {
            let _resume = resume::start(&args, resumes(&args));
            return extension::command(&args[1..]);
        }
        if mode == "--reader-office" {
            return match args.as_slice() {
                [_, path] if builtin::file(std::path::Path::new(path)) == Office => {
                    dispatch(Office, &args)
                }
                _ => native::invalid(),
            };
        }
        if mode == "--browser-question" {
            if args.len() != 3 {
                return native::invalid();
            }
            if let Err(why) = Agents.require() {
                eprintln!("leaf: {why}");
                return ExitCode::FAILURE;
            }
            return dispatch(Browser, &args);
        }
        #[cfg(all(feature = "models", target_os = "linux"))]
        if mode == "--model-render-helper" {
            return match args.as_slice() {
                [_, _, terminal] if terminal == "--terminal" && Models.linked() => {
                    dispatch(Models, &args)
                }
                _ => native::invalid(),
            };
        }
        #[cfg(target_os = "macos")]
        if mode == "--rex-link-preview" {
            return dispatch(Reader, &args);
        }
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
        if Agents.enabled() {
            skills::refresh();
        }
    }
    #[cfg(target_os = "macos")]
    if Reader.enabled()
        && !matches!(
            args.first().map(String::as_str),
            Some("version" | "--version" | "-V" | "upgrade" | "update")
        )
        && !matches!(args.as_slice(), [rex, links, ..] if matches!(rex.as_str(), "rex" | "plugin") && links == "links")
    {
        let _ = links::prepare(false);
    }
    let _resume = resume::start(&args, resumes(&args));
    let Some((command, rest)) = args.split_first() else {
        if std::io::stdout().is_terminal() {
            return pick_and_open(None);
        }
        eprintln!("{}", usage());
        return ExitCode::from(2);
    };
    // Agents and scripts read stderr too, so only a person at a terminal is told.
    if std::io::stderr().is_terminal() {
        extension::warn_replaced(command);
    }
    if let Some(feature) = builtin::command(command) {
        if matches!(command.as_str(), "hook" | "hooks")
            && !feature.enabled()
            && hook::is_handoff(rest)
        {
            return ExitCode::SUCCESS;
        }
        return dispatch(feature, &args);
    }
    if let Some(result) = extension::direct(command, rest) {
        return result;
    }
    match command.as_str() {
        "open" => match rest {
            [] => pick_and_open(None),
            [name] if name == "extensions" => extension::command(&["manage".into()]),
            [flag] if flag == "--database-url" => match std::env::var("DATABASE_URL") {
                Ok(url) if pg::recognizes(&url) => dispatch(Postgres, &args),
                _ => {
                    eprintln!(
                        "leaf: Set DATABASE_URL to a PostgreSQL URL, then run leaf open --database-url."
                    );
                    ExitCode::FAILURE
                }
            },
            [flag, block] if flag == "--beside" => pick_and_open(Some(block)),
            [flag, _] if flag == "--model" => dispatch(Models, &args),
            [flag, path] if flag == "--list" => list_documents(path, false),
            [flag, path, recent] if flag == "--list" && recent == "--recent" => {
                list_documents(path, true)
            }
            _ if rest.iter().any(|arg| is_viewer_flag(arg)) => viewer_open_command(rest),
            _ if rest.iter().any(|arg| is_reader_flag(arg)) => dispatch(Reader, &args),
            [target] => open(target),
            _ => {
                eprintln!("{}", usage());
                ExitCode::from(2)
            }
        },
        "ui" => ui_command(rest),
        "config" => config_command(rest),
        "rex" | "plugin" => plugin_command(rest),
        "version" | "--version" | "-V" => {
            // Older macOS upgraders already run this hook on the new binary.
            let prepare_links =
                std::env::var_os("LEAF_PREPARE_REX_LINKS").is_some_and(|value| value == "1");
            if (prepare_links
                || std::env::var_os("LEAF_OFFER_TERMINAL_BROWSER")
                    .is_some_and(|value| value == "1"))
                && Browser.enabled()
            {
                browser_setup::post_install();
            }
            #[cfg(target_os = "macos")]
            if prepare_links
                && Reader.enabled()
                && let Err(error) = links::prepare(true)
            {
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
        "-h" | "--help" | "help" => {
            println!("{}", usage());
            ExitCode::SUCCESS
        }
        _ if args.iter().any(|arg| is_viewer_flag(arg)) => viewer_open_command(&args),
        _ if args.iter().any(|arg| is_reader_flag(arg)) => reader_open_command(&args),
        target
            if rest.is_empty()
                && !is_url(target)
                && !pg::recognizes(target)
                && target.to_ascii_lowercase().ends_with(".excalidraw") =>
        {
            dispatch(Board, &["board".into(), target.to_owned()])
        }
        // Anything else names a document: `leaf README.md` is `leaf open README.md`.
        target if rest.is_empty() && !target.starts_with('-') => open(target),
        _ => {
            eprintln!("{}", usage());
            ExitCode::from(2)
        }
    }
}
/// Whether a terminal may start `leaf <args>` again after it restarts. Every
/// command does by default, including community extensions; features opt
/// their commands out in `Feature::resumes`. The commands here change
/// settings or files, print and exit, or open somewhere else.
fn resumes(args: &[String]) -> bool {
    let Some((command, rest)) = args.split_first() else {
        return true;
    };
    if let Some(feature) = builtin::command(command) {
        return feature.resumes(args);
    }
    match command.as_str() {
        "open" => !matches!(
            rest.first().map(String::as_str),
            Some("--beside" | "--list")
        ),
        "extension" => {
            let rest = match rest.split_first() {
                Some((flag, after)) if flag == "--rex-pane" => after,
                _ => rest,
            };
            matches!(rest.first().map(String::as_str), Some("manage" | "run"))
        }
        "ui" | "config" | "rex" | "plugin" | "version" | "--version" | "-V" | "upgrade"
        | "update" | "-h" | "--help" | "help" => false,
        _ => true,
    }
}

fn dispatch(feature: Feature, args: &[String]) -> ExitCode {
    dispatch_with(feature, args, builtin::linked(), Feature::require)
}

fn dispatch_with(
    feature: Feature,
    args: &[String],
    linked: Option<Dispatcher>,
    require: impl FnOnce(Feature) -> Result<(), String>,
) -> ExitCode {
    #[cfg(any(target_os = "macos", test))]
    if feature == Sim
        && let [command, flag, _, _, _] = args
        && command == "sim"
        && flag == "--android-guard"
        && let Some(run) = linked
    {
        return run(Sim, args);
    }
    if let Err(why) = require(feature) {
        eprintln!("leaf: {why}");
        return ExitCode::FAILURE;
    }
    resume::refine(args, feature.resumes(args));
    run(feature, args, linked)
}

/// Runs `feature` linked into this leaf, or as its installed extension.
fn run(feature: Feature, args: &[String], linked: Option<Dispatcher>) -> ExitCode {
    match linked {
        Some(run) if feature.linked() => run(feature, args),
        _ => match extstore::launch(feature, args) {
            Ok(code) => code,
            Err(why) => {
                eprintln!("leaf: {why}");
                ExitCode::FAILURE
            }
        },
    }
}

/// Shows the document picker over this folder, then reads what was picked:
/// here, or (from Rex's popover) in a new pane beside `beside`.
fn pick_and_open(beside: Option<&str>) -> ExitCode {
    let state = match extstore::local() {
        Ok(state) => state,
        Err(why) => {
            eprintln!("leaf: {why}");
            return ExitCode::FAILURE;
        }
    };
    if !picker::available(state) {
        eprintln!("leaf: no file viewers are enabled. Run `leaf extension list` to choose one.");
        return ExitCode::FAILURE;
    }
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
        return open(&target);
    };
    let label = target.rsplit('/').next().unwrap_or(&target).to_owned();
    match place::run_in(block, &["open".into(), target.clone()], &label) {
        Ok(_) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("leaf: couldn't open {target} in that pane ({e}). Opening it here instead.");
            open(&target)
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

fn is_reader_flag(arg: &str) -> bool {
    matches!(arg.split('=').next(), Some("--type" | "--heading"))
}

/// Supply the implicit `open` so both reader entry points see the same arguments.
fn reader_open_command(args: &[String]) -> ExitCode {
    let mut open = vec!["open".to_owned()];
    open.extend_from_slice(args);
    dispatch(Reader, &open)
}

fn is_viewer_flag(arg: &str) -> bool {
    arg == "--browser" || arg == "--reader"
}

/// `leaf [open] --browser|--reader FILE`: opens one file in the viewer
/// named, whatever `[reader] pdf` and `[reader] html` say.
fn viewer_open_command(args: &[String]) -> ExitCode {
    match viewer_open_args(args) {
        Ok((target, viewer)) => open_in(&target, Some(viewer)),
        Err(why) => {
            eprintln!("leaf: {why}");
            ExitCode::from(2)
        }
    }
}

/// The file and the viewer in `--browser FILE`, `FILE --reader` and the
/// like, as they follow `leaf` or `leaf open`.
fn viewer_open_args(args: &[String]) -> Result<(String, config::Viewer), String> {
    if let Some(flag) = args.iter().find(|arg| is_reader_flag(arg)) {
        let flag = flag.split('=').next().unwrap_or(flag);
        return Err(format!(
            "`{flag}` reads a file in the reader, so it doesn't go with `--browser` or `--reader`. Drop one of them, as in `leaf open --browser report.html`."
        ));
    }
    let (flags, rest): (Vec<&String>, Vec<&String>) =
        args.iter().partition(|arg| is_viewer_flag(arg));
    let viewer = match flags.as_slice() {
        [flag] if flag.as_str() == "--browser" => config::Viewer::Browser,
        [_] => config::Viewer::Reader,
        _ => {
            return Err(
                "name one viewer, `--browser` or `--reader`, as in `leaf open --browser report.pdf`."
                    .into(),
            );
        }
    };
    match rest.as_slice() {
        [target] if !target.starts_with('-') => Ok(((*target).clone(), viewer)),
        _ => Err("name one file, as in `leaf open --browser report.pdf`.".into()),
    }
}

fn open(first: &str) -> ExitCode {
    open_in(first, None)
}

/// Opens `target` in `chosen`, or where `[reader] pdf` and `[reader] html`
/// send it when no viewer is named. The terminal is told the `leaf open`
/// command, with the flag when one was given, so after a restart the same
/// setting or flag picks the viewer again.
fn open_in(target: &str, chosen: Option<config::Viewer>) -> ExitCode {
    let settings = || config::load_for(Reader).ok().map(|config| config.reader);
    let page = match browser_page(target, chosen, settings) {
        Ok(page) => page,
        Err(why) => {
            eprintln!("leaf: {why}");
            return ExitCode::FAILURE;
        }
    };
    let opened = ["open".to_owned(), target.to_owned()];
    let reported: Vec<String> = match chosen {
        None => opened.to_vec(),
        Some(viewer) => vec![
            "open".to_owned(),
            viewer_flag(viewer).to_owned(),
            target.to_owned(),
        ],
    };
    let Some(page) = page else {
        return dispatch_as(builtin::target(target), &opened, &reported);
    };
    if let Err(why) = Browser.require() {
        eprintln!(
            "leaf: {why} To read {target} in the reader instead, run `leaf open --reader {target}`."
        );
        return ExitCode::FAILURE;
    }
    dispatch_as(Browser, &["browser".to_owned(), page], &reported)
}

fn viewer_flag(viewer: config::Viewer) -> &'static str {
    match viewer {
        config::Viewer::Browser => "--browser",
        config::Viewer::Reader => "--reader",
    }
}

/// Runs `feature` with `args`, and reports `reported` to the terminal as
/// the command that opens the same view again.
fn dispatch_as(feature: Feature, args: &[String], reported: &[String]) -> ExitCode {
    if let Err(why) = feature.require() {
        eprintln!("leaf: {why}");
        return ExitCode::FAILURE;
    }
    resume::refine(reported, feature.resumes(args));
    run(feature, args, builtin::linked())
}

/// The address `leaf browser` opens for `target`, or `None` when it opens in
/// its usual view. A web address stays as it is, and a local file becomes a
/// `file://` address, since the browser doesn't run in this folder.
/// `settings` is read only for a PDF or HTML file with no viewer named. A
/// settings file that doesn't load leaves the file to the reader, which says
/// what's wrong with it.
fn browser_page(
    target: &str,
    chosen: Option<config::Viewer>,
    settings: impl FnOnce() -> Option<config::ReaderConfig>,
) -> Result<Option<String>, String> {
    use config::Viewer;
    let path = std::path::Path::new(target);
    match chosen {
        Some(Viewer::Reader) => return Ok(None),
        Some(Viewer::Browser) if is_url(target) => return Ok(Some(target.to_owned())),
        Some(Viewer::Browser) if path.is_dir() => {
            return Err(format!(
                "{target} is a folder, so nothing was opened. Name a file in it, as in `leaf open --browser {}`.",
                path.join("index.html").display()
            ));
        }
        Some(Viewer::Browser) if !path.is_file() => {
            return Err(format!(
                "{target} doesn't exist, so nothing was opened. Check the path, then run `leaf open --browser {target}` again."
            ));
        }
        Some(Viewer::Browser) => {}
        None => {
            // Web addresses, database URLs and docs links keep their own
            // route, even when a file by that name exists here.
            let local = builtin::target(target) == Reader && path.is_file();
            let Some(page) = config::Page::of(path).filter(|_| local) else {
                return Ok(None);
            };
            if settings().is_none_or(|settings| settings.viewer(page) == Viewer::Reader) {
                return Ok(None);
            }
        }
    }
    file_address(path).map(Some)
}

/// `path` as a `file://` address spelled from the root. `.` and `..` are
/// dropped by name rather than by following symlinks, so a page's relative
/// links resolve from where it was named, as in the reader. When a symlinked
/// folder before `..` makes that name another file, the address follows the
/// symlinks instead, so the browser opens the file that was checked.
fn file_address(path: &std::path::Path) -> Result<String, String> {
    let given = std::path::absolute(path)
        .map_err(|e| format!("couldn't find where {} is ({e}).", path.display()))?;
    let mut spelled = PathBuf::new();
    for part in given.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                spelled.pop();
            }
            part => spelled.push(part),
        }
    }
    if !same_file::is_same_file(&spelled, &given).unwrap_or(false)
        && let Ok(resolved) = std::fs::canonicalize(&given)
    {
        spelled = resolved;
    }
    url::Url::from_file_path(&spelled)
        .map(String::from)
        .map_err(|()| format!("{} can't be written as a file address.", path.display()))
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
        Some("install") if args.len() > 2 || (args.len() == 2 && args[1] != "--plugin-only") => {
            eprintln!("leaf: use leaf rex install [--plugin-only]");
            ExitCode::from(2)
        }
        Some("install") => match plugin::install(args.len() == 2) {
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
            println!("{}", usage());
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
    fn picker_usage_includes_every_viewer_even_when_only_docs_is_enabled() {
        let empty = picker_usage(|_| false);
        assert!(empty.contains("choose a file viewer"));
        for &feature in builtin::ALL {
            let usage = picker_usage(|f| f == feature);
            assert_eq!(usage != empty, feature.opens_files(), "{}", feature.id());
        }
        let docs = picker_usage(|f| f == Docs);
        assert!(docs.contains("leaf [open]") && docs.contains(Docs.open_example().unwrap()));
    }

    #[test]
    fn disabling_sim_blocks_new_sessions_but_not_the_linked_android_guard() {
        const GUARD: &str = "sim --android-guard android-Pixel emulator-5554 42";
        fn linked(feature: Feature, args: &[String]) -> ExitCode {
            assert_eq!(feature, Sim);
            assert_eq!(args, words(GUARD));
            ExitCode::SUCCESS
        }
        let disabled = |feature| {
            assert_eq!(feature, Sim);
            Err("sim is disabled".into())
        };
        assert_eq!(
            dispatch_with(Sim, &words(GUARD), Some(linked), disabled),
            ExitCode::SUCCESS
        );
        for command in [
            "sim open",
            "sim --android-guard android-Pixel emulator-5554",
            GUARD,
        ] {
            let dispatcher = (command != GUARD).then_some(linked as Dispatcher);
            assert_eq!(
                dispatch_with(Sim, &words(command), dispatcher, disabled),
                ExitCode::FAILURE
            );
        }
    }

    #[test]
    fn reading_and_community_commands_resume_but_settings_and_upgrades_do_not() {
        for line in [
            "",
            "notes.md",
            "open notes.md",
            "clock",
            "extension manage",
            "extension --rex-pane run clock",
            "pr",
        ] {
            assert!(resumes(&words(line)), "{line:?}");
        }
        for line in [
            "upgrade",
            "config check",
            "rex install",
            "extension install clock",
            "extension --rex-pane install clock",
            "open --beside block",
            "review",
            "plan plan.md",
        ] {
            assert!(!resumes(&words(line)), "{line:?}");
        }
    }

    #[test]
    fn type_goes_before_or_after_the_file_with_or_without_an_equals_sign() {
        let expected = Ok((
            "NOTES",
            OpenOptions {
                format: Some(format::Format::Markdown),
                heading: None,
            },
        ));
        assert_eq!(reader_open_args(&words("--type md NOTES")), expected);
        assert_eq!(reader_open_args(&words("NOTES --type md")), expected);
        assert_eq!(reader_open_args(&words("--type=md NOTES")), expected);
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
            assert!(reader_open_args(&words(args)).is_err(), "{args}");
        }
        let refused = reader_open_args(&words("--type html https://example.com")).unwrap_err();
        assert!(refused.contains("Drop --type"), "{refused}");
    }

    #[test]
    fn heading_keeps_the_filename_intact_and_respects_the_explicit_format() {
        for (args, file, format) in [
            ("--heading setup-1 a#b.md", "a#b.md", None),
            (
                "NOTES --heading=setup-1 --type md",
                "NOTES",
                Some(format::Format::Markdown),
            ),
            (
                "--type=md --heading setup-1 NOTES",
                "NOTES",
                Some(format::Format::Markdown),
            ),
        ] {
            assert_eq!(
                reader_open_args(&words(args)),
                Ok((
                    file,
                    OpenOptions {
                        format,
                        heading: Some("setup-1".into()),
                    }
                ))
            );
        }
    }

    #[test]
    fn a_slug_starting_with_a_hyphen_uses_the_equals_form() {
        let error = reader_open_args(&words("--heading -setup notes.md")).unwrap_err();
        assert!(error.contains("--heading="), "{error}");
        let (_, options) = reader_open_args(&words("--heading=-setup notes.md")).unwrap();
        assert_eq!(options.heading.as_deref(), Some("-setup"));
    }

    #[test]
    fn heading_requires_one_slug_and_one_local_markdown_file() {
        for args in [
            "--heading",
            "--heading setup",
            "notes.md --heading",
            "--heading= notes.md",
            "--heading --type md NOTES",
            "--heading setup --heading=next notes.md",
            "--heading setup notes.md other.md",
            "--heading setup https://example.org/notes.md",
            "--heading setup postgres://localhost/notes.md",
            "--heading setup notes.txt",
            "--heading setup --type html notes.md",
            "--heading setup --type folder/notes.md",
        ] {
            assert!(reader_open_args(&words(args)).is_err(), "{args}");
        }
        for slug in ["", "  "] {
            assert!(
                reader_open_args(&["--heading".into(), slug.into(), "notes.md".into()]).is_err()
            );
        }
    }

    #[test]
    fn browser_or_reader_goes_before_or_after_the_file() {
        use config::Viewer::{Browser, Reader};
        for (args, viewer) in [
            ("--browser report.pdf", Browser),
            ("report.pdf --browser", Browser),
            ("--reader report.pdf", Reader),
            ("report.pdf --reader", Reader),
        ] {
            assert_eq!(
                viewer_open_args(&words(args)),
                Ok(("report.pdf".to_owned(), viewer)),
                "{args}"
            );
        }
    }

    #[test]
    fn a_viewer_flag_without_one_file_or_with_type_or_both_flags_is_refused() {
        for args in [
            "--browser",
            "--browser a.pdf b.pdf",
            "--browser --reader a.pdf",
            "--browser --browser a.pdf",
            "--browser --model a.pdf",
            "--browser --type html a.pdf",
            "--reader --type=md NOTES",
            "--browser --heading setup notes.md",
        ] {
            assert!(viewer_open_args(&words(args)).is_err(), "{args}");
        }
    }

    fn reader_with(pdf: config::Viewer, html: config::Viewer) -> Option<config::ReaderConfig> {
        Some(config::ReaderConfig {
            pdf,
            html,
            ..Default::default()
        })
    }

    #[test]
    fn the_setting_sends_local_pdf_and_html_files_to_the_browser_as_file_addresses() {
        use config::Viewer::{Browser, Reader};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for name in ["report.pdf", "Page.HTML", "notes.md", "my report.pdf"] {
            std::fs::write(root.join(name), "x").unwrap();
        }
        let target = |name: &str| root.join(name).to_str().unwrap().to_owned();
        let page = |name: &str, settings| browser_page(&target(name), None, || settings).unwrap();
        let address = |name: &str| {
            url::Url::from_file_path(root.join(name))
                .unwrap()
                .to_string()
        };
        assert_eq!(
            page("report.pdf", reader_with(Browser, Reader)),
            Some(address("report.pdf"))
        );
        assert_eq!(page("Page.HTML", reader_with(Browser, Reader)), None);
        assert_eq!(
            page("Page.HTML", reader_with(Reader, Browser)),
            Some(address("Page.HTML"))
        );
        assert_eq!(page("report.pdf", reader_with(Reader, Browser)), None);
        assert_eq!(page("notes.md", reader_with(Browser, Browser)), None);
        let spaced = page("my report.pdf", reader_with(Browser, Browser)).unwrap();
        assert!(
            spaced.starts_with("file:///") && spaced.ends_with("/my%20report.pdf"),
            "{spaced}"
        );
    }

    #[test]
    fn the_setting_leaves_missing_files_web_addresses_and_unread_settings_to_the_reader() {
        use config::Viewer::Browser;
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("report.pdf");
        std::fs::write(&pdf, "x").unwrap();
        let missing = dir.path().join("missing.pdf");
        for target in [
            missing.to_str().unwrap(),
            "https://example.com/report.pdf",
            dir.path().to_str().unwrap(),
        ] {
            assert_eq!(
                browser_page(target, None, || reader_with(Browser, Browser)),
                Ok(None),
                "{target}"
            );
        }
        assert_eq!(browser_page(pdf.to_str().unwrap(), None, || None), Ok(None));
    }

    #[test]
    fn a_named_viewer_wins_over_the_setting_and_the_setting_is_not_read() {
        use config::Viewer::{Browser, Reader};
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("report.pdf");
        let notes = dir.path().join("notes.txt");
        std::fs::write(&pdf, "x").unwrap();
        std::fs::write(&notes, "x").unwrap();
        let unread = || -> Option<config::ReaderConfig> { panic!("the setting was read") };
        assert_eq!(
            browser_page(pdf.to_str().unwrap(), Some(Reader), unread),
            Ok(None)
        );
        assert!(
            browser_page(pdf.to_str().unwrap(), Some(Browser), unread)
                .unwrap()
                .is_some()
        );
        assert!(
            browser_page(notes.to_str().unwrap(), Some(Browser), unread)
                .unwrap()
                .is_some()
        );
        assert_eq!(
            browser_page("https://example.com/", Some(Browser), unread),
            Ok(Some("https://example.com/".to_owned()))
        );
    }

    #[test]
    fn browser_refuses_a_missing_file_or_a_folder_and_says_what_to_do() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.pdf");
        let unread = || -> Option<config::ReaderConfig> { None };
        let gone = browser_page(
            missing.to_str().unwrap(),
            Some(config::Viewer::Browser),
            unread,
        )
        .unwrap_err();
        assert!(
            gone.contains("doesn't exist") && gone.contains("leaf open --browser"),
            "{gone}"
        );
        let folder = browser_page(
            dir.path().to_str().unwrap(),
            Some(config::Viewer::Browser),
            unread,
        )
        .unwrap_err();
        assert!(
            folder.contains("is a folder") && folder.contains("index.html"),
            "{folder}"
        );
    }

    #[test]
    fn file_addresses_drop_dot_and_dot_dot_by_name() {
        let address =
            file_address(std::path::Path::new("/srv/site/./pages/../index.html")).unwrap();
        // Windows puts the current drive before a path that starts at `/`.
        #[cfg(unix)]
        assert_eq!(address, "file:///srv/site/index.html");
        #[cfg(not(unix))]
        let _ = address;
        let relative = file_address(std::path::Path::new("report.pdf")).unwrap();
        let expected = std::env::current_dir().unwrap().join("report.pdf");
        assert_eq!(
            relative,
            url::Url::from_file_path(expected).unwrap().to_string()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_folder_before_dot_dot_still_opens_the_file_that_was_checked() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let child = root.join("other/child");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::create_dir_all(root.join("site")).unwrap();
        std::fs::write(root.join("other/report.pdf"), "real").unwrap();
        std::fs::write(root.join("site/report.pdf"), "decoy").unwrap();
        std::os::unix::fs::symlink(&child, root.join("site/link")).unwrap();
        let address = file_address(&root.join("site/link/../report.pdf")).unwrap();
        let real = url::Url::from_file_path(root.join("other/report.pdf")).unwrap();
        assert_eq!(address, real.to_string());
        let named = file_address(&root.join("other/child/../report.pdf")).unwrap();
        assert_eq!(named, real.to_string());
    }
}
