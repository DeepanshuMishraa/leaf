//! One Git worktree and its two independent sets of changes. Paths stay in
//! their original encoding from porcelain output to Git's argument list.

use std::ffi::OsStr;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use sha2::{Digest, Sha256};

use crate::diff::{Repo, RepoKind};

pub type Result<T> = std::result::Result<T, Failed>;
pub type Fingerprint = [u8; 32];

pub fn token(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

#[derive(Debug, thiserror::Error)]
pub enum Failed {
    #[error("{0}")]
    Message(String),
    #[error("{0}")]
    Read(#[from] crate::diff::DiffFailed),
    #[error("Couldn't run {action} ({source}). Check Git and the worktree path.")]
    Start {
        action: String,
        source: std::io::Error,
    },
    #[error("Git returned an invalid {0}. Refresh the worktree with a current version of Git.")]
    Format(&'static str),
    #[error("{0} changed. Nothing was applied. Review the refreshed changes and try again.")]
    Stale(&'static str),
    /// Git wanted a password or passphrase and couldn't ask for one.
    #[error("Git needs a password or passphrase. Run the command again where Git can ask.")]
    Prompt,
    /// Git ran and refused. Git's own words come first, then Leaf's.
    #[error("{said}\n\n{advice}")]
    Refused { said: String, advice: String },
    /// `git branch -d` refused because the branch has commits that are in
    /// neither its upstream nor HEAD.
    #[error(
        "{0} has commits that are not in its upstream or in HEAD. Press D to delete it anyway."
    )]
    Unmerged(String),
}

pub fn fail<T>(why: impl Into<String>) -> Result<T> {
    Err(Failed::Message(why.into()))
}

/// Terminal labels never become paths or command arguments.
pub fn label(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() {
            result.extend(c.escape_default());
        } else {
            result.push(c);
        }
    }
    result
}

pub fn path_label(path: &Path) -> String {
    label(&path.to_string_lossy())
}

pub fn path_from_bytes(bytes: &[u8]) -> Result<PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(PathBuf::from(OsStr::from_bytes(bytes)))
    }
    #[cfg(not(unix))]
    {
        Ok(PathBuf::from(
            std::str::from_utf8(bytes).map_err(|_| Failed::Format("path"))?,
        ))
    }
}

fn relative(bytes: &[u8]) -> Result<PathBuf> {
    let path = path_from_bytes(bytes)?;
    if bytes.is_empty()
        || !path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(Failed::Format("relative path"));
    }
    Ok(path)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkout {
    pub root: PathBuf,
    pub dir: PathBuf,
    pub common: PathBuf,
}

fn command(root: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(root)
        .args(["--no-pager", "-c", "color.ui=false"])
        .env("LC_ALL", "C");
    command
}

fn run(command: &mut Command, verb: &str) -> Result<Vec<u8>> {
    let action = format!("git {verb}");
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|source| Failed::Start {
            action: action.clone(),
            source,
        })?;
    Ok(Repo::collect_child(child, action)?)
}

impl Checkout {
    pub fn open(start: &Path) -> Result<Self> {
        for name in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_COMMON_DIR",
            "GIT_INDEX_FILE",
        ] {
            if std::env::var_os(name).is_some() {
                return fail(format!(
                    "{name} overrides Git's checkout. Unset it before running leaf git so writes reach the displayed worktree."
                ));
            }
        }
        let repo = match Repo::discover(start) {
            Ok(repo) => repo,
            Err(crate::diff::DiffFailed::NotRepo { .. }) => {
                return fail(format!(
                    "{} isn't in a Git worktree. Run leaf git inside a checkout or give it a worktree path.",
                    path_label(start)
                ));
            }
            Err(error) => return Err(error.into()),
        };
        match repo.kind {
            RepoKind::Git => {}
            RepoKind::Jj => {
                return fail(
                    "This is a Jujutsu workspace. Use leaf diff here, or run leaf git in a Git checkout.",
                );
            }
            RepoKind::Sl => {
                return fail(
                    "This is a Sapling checkout. Use leaf diff here, or run leaf git in a Git checkout.",
                );
            }
        }
        let root = repo.root;
        let start = start.canonicalize().map_err(|e| {
            Failed::Message(format!("Can't locate the worktree ({e}). Check its path."))
        })?;
        if !start.starts_with(&root) {
            return fail(
                "Git reported a different worktree root. Run leaf git from the checkout root.",
            );
        }
        let resolve = |flag| {
            let raw = run(
                command(&root).args(["rev-parse", "--path-format=absolute", flag]),
                "rev-parse",
            )?;
            path_from_bytes(raw.strip_suffix(b"\n").unwrap_or(&raw))
        };
        let dir = resolve("--git-dir")?;
        let common = resolve("--git-common-dir")?;
        Ok(Self { root, dir, common })
    }

    pub fn command(&self) -> Command {
        command(&self.root)
    }

    pub fn read(&self, args: &[&str]) -> Result<Vec<u8>> {
        run(
            self.command().env("GIT_OPTIONAL_LOCKS", "0").args(args),
            args[0],
        )
    }

    pub fn text(&self, args: &[&str]) -> Result<String> {
        let raw = self.read(args)?;
        let text = String::from_utf8(raw).map_err(|_| Failed::Format("text response"))?;
        Ok(text.trim_end_matches('\n').to_owned())
    }

    pub fn paths(&self, args: &[&str], paths: &[&Path]) -> Result<Vec<u8>> {
        run(
            self.command()
                .arg("--literal-pathspecs")
                .env("GIT_OPTIONAL_LOCKS", "0")
                .args(args)
                .arg("--")
                .args(paths),
            args[0],
        )
    }

    pub fn write(&self, args: &[&str], paths: &[&Path]) -> Result<()> {
        let mut cmd = self.command();
        // Restrict literal mode to path-bearing calls. Git stash uses its
        // own pathspecs internally when removing saved untracked files.
        if !paths.is_empty() {
            cmd.arg("--literal-pathspecs");
        }
        cmd.args(args);
        if !paths.is_empty() {
            cmd.arg("--").args(paths);
        }
        run(&mut cmd, args[0])?;
        Ok(())
    }

    pub fn apply(&self, patch: Vec<u8>, reverse: bool) -> Result<()> {
        self.apply_to(patch, reverse, true)
    }

    /// Applies a patch to the index (`cached`) or to the working files.
    pub fn apply_to(&self, patch: Vec<u8>, reverse: bool, cached: bool) -> Result<()> {
        let mut cmd = self.command();
        cmd.arg("apply");
        if cached {
            cmd.arg("--cached");
        }
        cmd.arg("--whitespace=nowarn");
        if reverse {
            cmd.arg("--reverse");
        }
        let action = if cached {
            "git apply --cached"
        } else {
            "git apply"
        }
        .to_owned();
        let mut child = cmd
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|source| Failed::Start {
                action: action.clone(),
                source,
            })?;
        let mut input = child
            .stdin
            .take()
            .ok_or(Failed::Format("patch input pipe"))?;
        let writer = std::thread::spawn(move || input.write_all(&patch));
        let result = Repo::collect_child(child, action);
        let sent = writer.join().map_err(|_| {
            Failed::Message(
                "The patch writer stopped. Check the staging area before trying again.".into(),
            )
        })?;
        result?;
        sent.map_err(|e| Failed::Message(format!("Couldn't finish sending the patch ({e}). Check the staging area before trying again.")))?;
        Ok(())
    }

    pub fn operation(&self) -> Option<Operation> {
        let present = |name: &str| self.dir.join(name).exists();
        if present("rebase-merge") || present("rebase-apply/rebasing") {
            Some(Operation::Rebase)
        } else if present("rebase-apply") {
            Some(Operation::Mailbox)
        } else if present("MERGE_HEAD") {
            Some(Operation::Merge)
        } else if present("REVERT_HEAD") {
            Some(Operation::Revert)
        } else if present("CHERRY_PICK_HEAD") {
            Some(Operation::CherryPick)
        } else {
            None
        }
    }

    pub fn status(&self) -> Result<Status> {
        let bytes = self.read(&[
            "status",
            "--porcelain=v2",
            "--branch",
            "--ahead-behind",
            "-z",
            "--untracked-files=all",
            "--renames",
        ])?;
        Status::parse(self, &bytes)
    }

    pub fn check(&self, expected: &Basis) -> Result<Status> {
        let fresh = self.status()?;
        if &fresh.basis != expected {
            return Err(Failed::Stale("The branch, operation or staging area"));
        }
        Ok(fresh)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Merge,
    Rebase,
    CherryPick,
    Revert,
    Mailbox,
}

impl Operation {
    pub fn name(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Rebase => "rebase",
            Self::CherryPick => "cherry-pick",
            Self::Revert => "revert",
            Self::Mailbox => "am",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Side {
    Conflict,
    Work,
    New,
    Index,
}

impl Side {
    pub fn title(self) -> &'static str {
        match self {
            Self::Conflict => "Conflicts",
            Self::Work => "Unstaged",
            Self::New => "Untracked",
            Self::Index => "Next commit",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Change {
    pub side: Side,
    pub path: PathBuf,
    pub from: Option<PathBuf>,
    pub code: char,
    pub submodule: bool,
}

impl Change {
    pub fn label(&self) -> String {
        let name = path_label(&self.path);
        match &self.from {
            Some(old) => format!("{} → {name}", path_label(old)),
            None => name,
        }
    }

    pub fn paths(&self) -> Vec<&Path> {
        let mut paths = vec![self.path.as_path()];
        if let Some(from) = &self.from {
            paths.push(from);
        }
        paths
    }
}

/// Includes staged paths outside the current file. A working edit alone
/// must not invalidate an otherwise identical commit preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Basis {
    pub root: PathBuf,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub operation: Option<Operation>,
    pub index: Fingerprint,
}

impl Basis {
    pub fn name(&self) -> String {
        match (&self.branch, &self.head) {
            (Some(branch), _) => branch.clone(),
            (_, Some(head)) => format!("detached {}", short(head)),
            _ => "unborn".into(),
        }
    }
}

pub fn short(oid: &str) -> &str {
    oid.get(..8).unwrap_or(oid)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub basis: Basis,
    pub changes: Vec<Change>,
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
}

impl Status {
    pub fn staged(&self) -> impl Iterator<Item = &Change> {
        self.changes.iter().filter(|item| item.side == Side::Index)
    }

    pub fn conflicts(&self) -> bool {
        self.changes.iter().any(|item| item.side == Side::Conflict)
    }

    fn parse(repo: &Checkout, bytes: &[u8]) -> Result<Self> {
        let bad = || Failed::Format("status record");
        let mut head = None;
        let mut branch = None;
        let mut upstream = None;
        let (mut ahead, mut behind) = (0, 0);
        let mut changes = Vec::new();
        let mut index = Sha256::new();
        let mut records = bytes.split(|b| *b == 0);
        while let Some(record) = records.next() {
            if record.is_empty() {
                continue;
            }
            if record.starts_with(b"# ") {
                let line = std::str::from_utf8(record).map_err(|_| bad())?;
                if let Some(value) = line.strip_prefix("# branch.head ") {
                    branch = Some(value);
                } else if let Some(value) = line.strip_prefix("# branch.oid ") {
                    head = Some(value);
                } else if let Some(value) = line.strip_prefix("# branch.upstream ") {
                    upstream = Some(value.to_owned());
                } else if let Some(value) = line.strip_prefix("# branch.ab +") {
                    let (a, b) = value.split_once(" -").ok_or_else(bad)?;
                    ahead = a.parse().map_err(|_| bad())?;
                    behind = b.parse().map_err(|_| bad())?;
                }
                continue;
            }
            if let Some(path) = record.strip_prefix(b"? ") {
                changes.push(Change {
                    side: Side::New,
                    path: relative(path)?,
                    from: None,
                    code: '?',
                    submodule: false,
                });
                continue;
            }
            let count = match record.first() {
                Some(b'1') => 9,
                Some(b'2') => 10,
                Some(b'u') => 11,
                _ => return Err(bad()),
            };
            let fields: Vec<_> = record.splitn(count, |b| *b == b' ').collect();
            if fields.len() != count || fields[1].len() != 2 {
                return Err(bad());
            }
            let path = relative(fields[count - 1])?;
            let from = if count == 10 {
                Some(relative(records.next().ok_or_else(bad)?)?)
            } else {
                None
            };
            let submodule = fields[2].starts_with(b"S");
            if count == 11 {
                index.update(record);
                index.update([0]);
                changes.push(Change {
                    side: Side::Conflict,
                    path,
                    from: None,
                    code: 'U',
                    submodule,
                });
                continue;
            }
            let xy = fields[1];
            if xy[0] != b'.' {
                // Index mode and object ID. Worktree mode and Y may change
                // while the staged content stays identical.
                for part in [&xy[..1], fields[4], fields[7], fields[count - 1]] {
                    index.update(part);
                    index.update([0]);
                }
                if let Some(old) = &from {
                    index.update(old.as_os_str().as_encoded_bytes());
                    index.update([0]);
                }
                changes.push(Change {
                    side: Side::Index,
                    path: path.clone(),
                    from: from.clone(),
                    code: char::from(xy[0]),
                    submodule,
                });
            }
            if xy[1] != b'.' {
                changes.push(Change {
                    side: Side::Work,
                    path,
                    from: from.filter(|_| matches!(xy[1], b'R' | b'C')),
                    code: char::from(xy[1]),
                    submodule,
                });
            }
        }
        let branch = branch.ok_or_else(bad)?;
        let head = head.ok_or_else(bad)?;
        changes.sort_by(|a, b| (a.side, &a.path).cmp(&(b.side, &b.path)));
        Ok(Self {
            basis: Basis {
                root: repo.root.clone(),
                branch: (branch != "(detached)").then(|| branch.to_owned()),
                head: (head != "(initial)").then(|| head.to_owned()),
                operation: repo.operation(),
                index: index.finalize().into(),
            },
            changes,
            upstream,
            ahead,
            behind,
        })
    }
}

const USAGE: &str = "Usage: leaf git [path]
       leaf git status [--json]
       leaf git handoff \"task\" [--reply-to pane] [--checks \"report\"] [--message \"commit message\"]
       leaf git propose < proposal.json

Open the current or named Git worktree. Space stages or unstages a file,
hunk or selected lines, d discards them, and c commits. Use : for actions,
? for keys, B for a checkpoint and R for edits since review.

The JSON status includes IDs for eligible unstaged text hunks. Proposals
are suggestions only. Submit {\"groups\":[{\"message\":\"...\",\"hunks\":[\"id\"]}]}
and open 6 to review. Handoffs and proposals never stage or commit.";

pub fn command_line(args: &[String]) -> std::process::ExitCode {
    use std::process::ExitCode;
    if let [flag] = args
        && matches!(flag.as_str(), "-h" | "--help")
    {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    // Leaf as Git's editors during a rebase it started. Not for people.
    if let [role, file] = args
        && matches!(role.as_str(), "__todo" | "__message")
    {
        let file = Path::new(file);
        let done = if role == "__todo" {
            crate::gitops::edit_todo(file)
        } else {
            crate::gitops::write_message(file)
        };
        return match done {
            Ok(()) => ExitCode::SUCCESS,
            Err(why) => {
                eprintln!("leaf: {why}. The rebase stops; abort it from leaf git with : abort.");
                ExitCode::FAILURE
            }
        };
    }
    let path = match args {
        [] => Path::new("."),
        [command, ..] if matches!(command.as_str(), "status" | "handoff" | "propose") => {
            Path::new(".")
        }
        [path] if !path.starts_with('-') => Path::new(path),
        [dash, path] if dash == "--" => Path::new(path),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match Checkout::open(path).and_then(|repo| dispatch(repo, args)) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("leaf: {error}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch(repo: Checkout, args: &[String]) -> Result<std::process::ExitCode> {
    use crate::gitagent::{Catalog, Handoff, Proposal};
    use std::io::{self, IsTerminal};
    use std::process::ExitCode;
    match args {
        [cmd, rest @ ..] if cmd == "status" => {
            let status = repo.status()?;
            if matches!(rest,[flag] if flag=="--json") {
                return Ok(crate::print_json(&Catalog::status_json(&repo, &status)?));
            }
            if !rest.is_empty() {
                return fail(USAGE);
            }
            println!("{}", label(&status.basis.name()));
            for change in &status.changes {
                println!(
                    "{}  {}  {}",
                    change.side.title(),
                    change.code,
                    change.label()
                );
            }
        }
        [cmd, rest @ ..] if cmd == "handoff" => {
            Handoff::register(&repo.status()?.basis, rest)?;
            println!("Saved this worktree's handoff. No Git changes.");
        }
        [cmd] if cmd == "propose" => {
            if io::stdin().is_terminal() {
                return fail("Pipe a JSON proposal into leaf git propose. See leaf git --help.");
            }
            Proposal::submit(&repo, &repo.status()?, io::stdin().lock())?;
            println!("Saved the proposal. Open leaf git and press 6 to review. Nothing staged.");
        }
        [cmd, ..] if cmd == "propose" => return fail(USAGE),
        _ => {
            if !io::stdout().is_terminal() || !io::stdin().is_terminal() {
                return fail(
                    "The Git workspace needs an interactive terminal. Use leaf git status --json in a pipe.",
                );
            }
            let config = crate::config::load_for(crate::Feature::Git)
                .map_err(|e| Failed::Message(e.to_string()))?;
            crate::gitview::run(repo, config).map_err(|e| {
                Failed::Message(format!(
                    "Couldn't open the Git workspace ({e}). Check the terminal."
                ))
            })?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;

    pub struct Fixture {
        _temp: tempfile::TempDir,
        pub repo: Checkout,
    }

    impl Fixture {
        pub fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            run(command(&root).args(["init", "-q", "-b", "main"]), "init").unwrap();
            let repo = Checkout::open(&root).unwrap();
            for (key, value) in [
                ("user.email", "fixture@example.invalid"),
                ("user.name", "Test"),
                ("commit.gpgsign", "false"),
                ("core.hooksPath", ".git/test-hooks"),
                ("core.autocrlf", "false"),
            ] {
                repo.write(&["config", key, value], &[]).unwrap();
            }
            Self { _temp: temp, repo }
        }

        pub fn file(&self, name: &str, body: &str) {
            fs::write(self.repo.root.join(name), body).unwrap();
        }

        pub fn git(&self, args: &[&str]) -> String {
            self.repo.text(args).unwrap()
        }

        pub fn base(&self, text: &str) {
            self.file("file", text);
            self.git(&["add", "file"]);
            self.git(&["commit", "-qm", "Base"]);
        }
    }

    #[test]
    fn staged_then_reverted_has_two_independent_sides() {
        let f = Fixture::new();
        let initial = f.repo.status().unwrap();
        assert!(initial.basis.head.is_none());
        assert_eq!(initial.basis.name(), "main");
        f.base("one\n");
        f.file("file", "two\n");
        f.git(&["add", "file"]);
        let staged = f.repo.status().unwrap();
        f.file("file", "one\n");
        let both = f.repo.status().unwrap();
        assert_eq!(both.basis, staged.basis);
        assert_eq!(
            both.changes.iter().map(|c| c.side).collect::<Vec<_>>(),
            [Side::Work, Side::Index]
        );
        assert_eq!(f.git(&["diff", "HEAD"]), "");
        f.git(&["add", "file"]);
        assert!(matches!(f.repo.check(&staged.basis), Err(Failed::Stale(_))));
    }

    #[test]
    fn rename_and_followup_edit_use_different_paths() {
        let f = Fixture::new();
        f.base("one\n");
        f.git(&["mv", "file", "new file"]);
        f.file("new file", "changed\n");
        let status = f.repo.status().unwrap();
        assert_eq!(status.changes[0].paths(), [Path::new("new file")]);
        assert_eq!(
            status.changes[1].paths(),
            [Path::new("new file"), Path::new("file")]
        );
        f.git(&["switch", "--detach", "-q"]);
        assert!(f.repo.status().unwrap().basis.branch.is_none());
    }

    #[test]
    fn malformed_status_never_turns_into_a_mutable_path() {
        let f = Fixture::new();
        for bad in [
            b"? ../outside".as_slice(),
            b"1 M.",
            b"2 R. N... 1 1 1 1 1 R100 to",
            b"u XX",
            b"? /absolute",
        ] {
            let mut bytes = b"# branch.oid (initial)\0# branch.head main\0".to_vec();
            bytes.extend_from_slice(bad);
            assert!(Status::parse(&f.repo, &bytes).is_err());
        }
    }
}
