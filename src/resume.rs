//! Program Resume (OSC 7577): leaf tells the terminal the command that opens
//! the same view again, so a terminal such as Rex can start it after the
//! terminal restarts. The specification is at
//! https://www.superlogical.com/rex/docs/build/program-resume.
//!
//! `launch` reports every command it runs in a terminal by default, and the
//! report is cleared when the command returns. A hangup or kill never returns,
//! so the record stays for the restart that needs it. A feature opts a command
//! out in `Feature::resumes`. A view that learns more than its command line
//! says, such as the file the home screen picked, reports again with
//! [`refine`].
//!
//! The terminal hands the token in `OSC7577_TOKEN`. [`init`] moves it out of
//! the environment, so programs leaf starts can't report in its name. Only a
//! built-in extension that leaf starts in its place gets it back, with the pid
//! that owns the report (see [`pass_to`]).

use std::ffi::OsStr;
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};

const TOKEN: &str = "OSC7577_TOKEN";
/// The pid that owns the report, for a built-in extension leaf starts.
const OWNER: &str = "LEAF_RESUME_OWNER";
/// What every terminal must accept: the whole sequence, and `argv` elements.
const MOST_BYTES: usize = 2048;
const MOST_ARGS: usize = 64;

static STATE: OnceLock<(Option<String>, u32)> = OnceLock::new();
/// The pid whose report is live, or 0.
static LIVE: AtomicU32 = AtomicU32::new(0);

/// Takes the token, and the owner a host leaf passed, out of the environment.
/// Call it before leaf starts any threads.
pub(crate) fn init() {
    let token = std::env::var(TOKEN)
        .ok()
        .filter(|token| !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()));
    let owner = std::env::var(OWNER)
        .ok()
        .and_then(|pid| pid.parse().ok())
        .unwrap_or(0);
    // SAFETY: `crate::init` runs this before leaf starts its threads.
    unsafe {
        std::env::remove_var(TOKEN);
        std::env::remove_var(OWNER);
    }
    let _ = STATE.set((token, owner));
    if owner != 0 && token_here().is_some() {
        LIVE.store(owner, Ordering::SeqCst);
    }
}

fn token_here() -> Option<&'static str> {
    STATE.get().and_then(|(token, _)| token.as_deref())
}

/// Clears the live report when it drops, which is when the command returns.
#[must_use]
pub(crate) struct Session(());

impl Drop for Session {
    fn drop(&mut self) {
        let owner = LIVE.swap(0, Ordering::SeqCst);
        if owner != 0 {
            send(owner, &Report::Clear);
        }
    }
}

/// Reports `leaf <args>` when `resumes` and this is an interactive terminal
/// that gave a token. A built-in extension started by a host leaf keeps the
/// host's report instead. Either way the report clears when the session drops.
pub(crate) fn start(args: &[String], resumes: bool) -> Session {
    if LIVE.load(Ordering::SeqCst) == 0 && resumes {
        report(std::process::id(), args);
    }
    Session(())
}

/// Replaces the live report with `leaf <args>`, or clears it when the command
/// shouldn't resume. Does nothing when no report is live.
pub(crate) fn refine(args: &[String], resumes: bool) {
    #[cfg(unix)]
    if resumes && std::env::var_os(crate::rexblock::WORKER).is_some() {
        crate::rexblock::refine(args);
    }
    let owner = LIVE.load(Ordering::SeqCst);
    if owner == 0 {
        return;
    }
    if resumes {
        report(owner, args);
    } else {
        LIVE.store(0, Ordering::SeqCst);
        send(owner, &Report::Clear);
    }
}

/// Whether the terminal holds a live report for this command. A program
/// that replaced leaf's process would leave it behind when it quits.
pub(crate) fn live() -> bool {
    LIVE.load(Ordering::SeqCst) != 0
}

/// Gives a built-in extension that runs in leaf's place the token and the
/// live report's owner, so it can refine and clear that report.
pub(crate) fn pass_to(command: &mut Command) {
    let owner = LIVE.load(Ordering::SeqCst);
    if owner != 0
        && let Some(token) = token_here()
    {
        command.env(TOKEN, token).env(OWNER, owner.to_string());
    }
}

/// Reports `leaf <args>`. A command that can't be reported, such as one with
/// a secret in it, clears a live report instead, so the terminal doesn't
/// resume the earlier, less specific command in its place.
fn report(owner: u32, args: &[String]) {
    if !interactive() {
        return;
    }
    let program = crate::executable()
        .ok()
        .and_then(|exe| program(&exe, std::env::var_os("PATH").as_deref()));
    let Some(program) = program.filter(|_| !args.iter().any(|arg| secret(arg))) else {
        if LIVE
            .compare_exchange(owner, 0, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            send(owner, &Report::Clear);
        }
        return;
    };
    let cwd = std::env::current_dir().ok();
    let argv: Vec<String> = std::iter::once(program)
        .chain(rooted(args, cwd.as_deref()))
        .collect();
    let cwd = cwd.as_deref().and_then(Path::to_str);
    if send(owner, &Report::Command { argv: &argv, cwd }) {
        LIVE.store(owner, Ordering::SeqCst);
    }
}

/// The arguments with the file in `leaf <file>`, `leaf open|git|board
/// <file>` and `leaf [open] --browser|--reader <file>` spelled from the
/// root, the shapes the trust rules cover. Other arguments, such as a docs
/// query, stay as typed.
fn rooted(args: &[String], cwd: Option<&Path>) -> Vec<String> {
    let viewer = |arg: &String| matches!(arg.as_str(), "--browser" | "--reader");
    let file = match args {
        [_] => Some(0),
        [command, _] if matches!(command.as_str(), "open" | "git" | "board") => Some(1),
        [flag, _] if viewer(flag) => Some(1),
        [_, flag] if viewer(flag) => Some(0),
        [command, flag, _] if command == "open" && viewer(flag) => Some(2),
        [command, _, flag] if command == "open" && viewer(flag) => Some(1),
        _ => None,
    };
    args.iter()
        .enumerate()
        .map(|(i, arg)| match (file == Some(i), cwd) {
            (true, Some(cwd)) => absolute(arg, cwd),
            _ => arg.clone(),
        })
        .collect()
}

/// Spells a `./` or `../` path that exists from the root, so the terminal's
/// trust rules, which take bare names and absolute paths, can match it. It
/// keeps symlinks, since the reader follows relative links from the path as
/// given. Anything else, including `./name` that doesn't exist, stays as typed.
fn absolute(arg: &str, cwd: &Path) -> String {
    if !["./", "../"].iter().any(|prefix| arg.starts_with(prefix)) {
        return arg.to_owned();
    }
    let given = cwd.join(arg);
    let mut path = std::path::PathBuf::new();
    for part in given.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                path.pop();
            }
            part => path.push(part),
        }
    }
    let same = same_file::is_same_file(&path, &given).unwrap_or(false);
    match path.to_str() {
        Some(path) if same => path.to_owned(),
        _ => arg.to_owned(),
    }
}

fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// A command with a database password in it is never stored by the terminal.
fn secret(arg: &str) -> bool {
    arg == "--database-url" || crate::pg::recognizes(arg)
}

/// Writes the report to the terminal. A command that can't be reported, too
/// long or with a control character in it, clears the record instead, so an
/// older command isn't resumed in its place. Returns whether a command was
/// reported.
fn send(owner: u32, report: &Report) -> bool {
    let Some(token) = token_here() else {
        return false;
    };
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let (sequence, reported) = match sequence(owner, time, report, token) {
        Some(sequence) => (sequence, matches!(report, Report::Command { .. })),
        None => match sequence(owner, time, &Report::Clear, token) {
            Some(sequence) => (sequence, false),
            None => return false,
        },
    };
    let mut out = std::io::stdout().lock();
    out.write_all(sequence.as_bytes())
        .and_then(|()| out.flush())
        .is_ok()
        && reported
}

enum Report<'a> {
    Command {
        argv: &'a [String],
        cwd: Option<&'a str>,
    },
    Clear,
}

/// The whole OSC 7577 sequence, or `None` when the report breaks a rule.
fn sequence(pid: u32, time: u64, report: &Report, token: &str) -> Option<String> {
    if pid == 0 || time == 0 {
        return None;
    }
    let mut body = format!("pid={pid}:time={time}");
    match report {
        Report::Command { argv, cwd } => {
            let program = argv.first()?;
            if argv.len() > MOST_ARGS
                || program.is_empty()
                || program.starts_with('-')
                || argv.iter().any(|arg| arg.chars().any(char::is_control))
            {
                return None;
            }
            let encoded: Vec<String> = argv.iter().map(|arg| STANDARD.encode(arg)).collect();
            body.push_str(":argv=");
            body.push_str(&encoded.join(","));
            if let Some(cwd) = cwd.filter(|cwd| !cwd.chars().any(char::is_control)) {
                body.push_str(":cwd=");
                body.push_str(&STANDARD.encode(cwd));
            }
        }
        Report::Clear => body.push_str(":clear=1"),
    }
    let mac = Sha256::digest(format!("{body}:{token}").as_bytes());
    let mac: String = mac.iter().map(|byte| format!("{byte:02x}")).collect();
    let sequence = format!("\x1b]7577;{body}:mac={mac}\x1b\\");
    (sequence.len() <= MOST_BYTES).then_some(sequence)
}

/// How the report names leaf: its bare name when the first match on PATH is
/// this same file, so an update that moves it still resumes, else its
/// absolute path. A different leaf earlier on PATH would win the bare name.
fn program(exe: &Path, path: Option<&OsStr>) -> Option<String> {
    let name = exe.file_name()?;
    let first = path
        .into_iter()
        .flat_map(std::env::split_paths)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| executable(candidate));
    if first.is_some_and(|first| same_file::is_same_file(first, exe).unwrap_or(false)) {
        return name.to_str().map(str::to_owned);
    }
    let exe = std::path::absolute(exe).ok()?;
    exe.to_str().map(str::to_owned)
}

/// Whether a shell would run this file when looking it up on PATH.
fn executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC_TOKEN: &str = "dummy-token-replace-me";

    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(str::to_owned).collect()
    }

    #[test]
    fn a_command_report_matches_the_specification_example() {
        let argv = words("nvim -S /home/user/.local/state/nvim/sessions/8f2c1d.vim");
        let report = Report::Command {
            argv: &argv,
            cwd: None,
        };
        assert_eq!(
            sequence(74877, 1795543200, &report, SPEC_TOKEN).unwrap(),
            "\x1b]7577;pid=74877:time=1795543200:argv=bnZpbQ==,LVM=,L2hvbWUvdXNlci8ubG9jYWwvc3RhdGUvbnZpbS9zZXNzaW9ucy84ZjJjMWQudmlt:mac=9dbb99bfb856749a87563839d7ce9062818d78cf25909db93f309e0cd3b1909b\x1b\\"
        );
    }

    #[test]
    fn a_clear_report_matches_the_specification_example() {
        assert_eq!(
            sequence(74877, 1795543200, &Report::Clear, SPEC_TOKEN).unwrap(),
            "\x1b]7577;pid=74877:time=1795543200:clear=1:mac=c30603369f98fef581a4098be889175b0c74f0641e49f8b25f4326cb38f97c93\x1b\\"
        );
    }

    #[test]
    fn the_working_directory_comes_after_the_command_in_base64() {
        let argv = words("leaf open notes.md");
        let report = Report::Command {
            argv: &argv,
            cwd: Some("/home/me/docs"),
        };
        let sequence = sequence(42, 1795543200, &report, SPEC_TOKEN).unwrap();
        assert!(
            sequence.contains(":argv=bGVhZg==,b3Blbg==,bm90ZXMubWQ=:cwd=L2hvbWUvbWUvZG9jcw==:mac=")
        );
        assert!(!sequence.contains(SPEC_TOKEN));
    }

    #[test]
    fn a_command_with_a_control_character_or_too_many_arguments_is_not_reported() {
        let newline = vec!["leaf".to_owned(), "open".to_owned(), "a\nb.md".to_owned()];
        let report = Report::Command {
            argv: &newline,
            cwd: None,
        };
        assert!(sequence(42, 1795543200, &report, SPEC_TOKEN).is_none());
        let many: Vec<String> = std::iter::once("leaf".to_owned())
            .chain((0..MOST_ARGS).map(|n| n.to_string()))
            .collect();
        let report = Report::Command {
            argv: &many,
            cwd: None,
        };
        assert!(sequence(42, 1795543200, &report, SPEC_TOKEN).is_none());
    }

    #[test]
    fn a_report_longer_than_every_terminal_accepts_is_not_reported() {
        let argv = vec!["leaf".to_owned(), "open".to_owned(), "a".repeat(MOST_BYTES)];
        let report = Report::Command {
            argv: &argv,
            cwd: None,
        };
        assert!(sequence(42, 1795543200, &report, SPEC_TOKEN).is_none());
    }

    #[test]
    fn leaf_is_named_bare_when_path_finds_the_same_file_first_and_by_path_otherwise() {
        let dir = std::env::temp_dir().join(format!("leaf-resume-{}", std::process::id()));
        let bin = dir.join("bin");
        let other = dir.join("other");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let exe = bin.join("leaf");
        let shadow = other.join("leaf");
        std::fs::write(&exe, "leaf").unwrap();
        std::fs::write(&shadow, "another leaf").unwrap();
        let make_executable = |file: &Path| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            #[cfg(not(unix))]
            let _ = file;
        };
        make_executable(&exe);

        let path = std::env::join_paths([&other, &bin]).unwrap();
        #[cfg(unix)]
        assert_eq!(program(&exe, Some(&path)).as_deref(), Some("leaf"));
        let path = std::env::join_paths([&other]).unwrap();
        assert_eq!(program(&exe, Some(&path)), exe.to_str().map(str::to_owned));
        assert_eq!(program(&exe, None), exe.to_str().map(str::to_owned));

        make_executable(&shadow);
        let path = std::env::join_paths([&other, &bin]).unwrap();
        assert_eq!(program(&exe, Some(&path)), exe.to_str().map(str::to_owned));
        let path = std::env::join_paths([&bin, &other]).unwrap();
        assert_eq!(program(&exe, Some(&path)).as_deref(), Some("leaf"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dot_relative_paths_that_exist_are_reported_from_the_root_keeping_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let docs = root.join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        std::fs::write(root.join("README.md"), "# leaf").unwrap();
        let readme = root.join("README.md").to_str().unwrap().to_owned();
        assert_eq!(absolute("./README.md", &root), readme);
        assert_eq!(absolute("../README.md", &docs), readme);
        assert_eq!(absolute("README.md", &root), "README.md");
        assert_eq!(absolute("./missing.md", &root), "./missing.md");
        assert_eq!(absolute("--type", &root), "--type");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("README.md"), docs.join("link.md")).unwrap();
            let link = docs.join("link.md").to_str().unwrap().to_owned();
            assert_eq!(absolute("./link.md", &docs), link);
        }
    }

    #[test]
    fn only_the_file_a_trust_rule_covers_is_reported_from_the_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::write(root.join("README.md"), "# leaf").unwrap();
        let readme = root.join("README.md").to_str().unwrap().to_owned();
        for line in ["./README.md", "open ./README.md", "board ./README.md"] {
            let reported = rooted(&words(line), Some(&root));
            assert_eq!(reported.last(), Some(&readme), "{line}");
        }
        for line in [
            "docs --here neovim ./README.md",
            "diff ./README.md ./README.md",
        ] {
            assert_eq!(rooted(&words(line), Some(&root)), words(line), "{line}");
        }
        assert_eq!(rooted(&words("./README.md"), None), words("./README.md"));
    }

    #[test]
    fn the_file_beside_a_browser_or_reader_flag_is_reported_from_the_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::write(root.join("report.pdf"), "%PDF-1.7").unwrap();
        let report = root.join("report.pdf").to_str().unwrap().to_owned();
        for (line, expected) in [
            ("--browser ./report.pdf", vec!["--browser", &report]),
            ("./report.pdf --reader", vec![&report, "--reader"]),
            (
                "open --reader ./report.pdf",
                vec!["open", "--reader", &report],
            ),
            (
                "open ./report.pdf --browser",
                vec!["open", &report, "--browser"],
            ),
        ] {
            assert_eq!(rooted(&words(line), Some(&root)), expected, "{line}");
        }
        let typed = words("open --browser --type html ./report.pdf");
        assert_eq!(rooted(&typed, Some(&root)), typed);
    }

    #[test]
    fn database_urls_and_the_database_url_flag_are_secret() {
        assert!(secret("--database-url"));
        assert!(secret("postgres://me:pw@db/app"));
        assert!(!secret("notes.md"));
    }
}
