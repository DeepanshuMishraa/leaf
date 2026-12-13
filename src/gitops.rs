//! Build a concrete, inspectable Git operation. Rebuild it under the
//! repository write lock so a moved ref or renumbered stash cancels it.

use std::fs::{File, OpenOptions};
use std::process::{Command, Stdio};

use sha2::{Digest, Sha256};

use crate::git::{
    Basis, Checkout, Failed, Fingerprint, Result, Side, Status, fail, label, path_label, short,
};
use crate::gitkeys::GitAction as Action;
use crate::gitlist::Item;
use crate::gitpatch::Live;
use crate::gitreview::Version;

pub struct WriteLock(File);

impl Drop for WriteLock {
    fn drop(&mut self) {
        // A concurrently spawned child can briefly share the open file
        // description. Release the lock before closing our descriptor.
        let _ = self.0.unlock();
    }
}

impl Checkout {
    /// Cooperate with other Leaf sessions, including in linked worktrees.
    /// Git still owns its own locks. Closing this handle releases ours.
    pub fn write_lock(&self) -> Result<WriteLock> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.common.join("leaf-git.lock"))
            .map_err(|e| {
                Failed::Message(format!(
                    "Couldn't open Leaf's repository lock ({e}). Check Git directory permissions."
                ))
            })?;
        file.try_lock().map_err(|e|Failed::Message(format!("Couldn't lock this repository ({e}). Wait for the other Leaf operation to finish, then refresh.")))?;
        Ok(WriteLock(file))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Program {
    Git,
    Clove,
}

#[derive(PartialEq, Eq)]
pub struct Plan {
    action: Action,
    basis: Basis,
    item: Option<Item>,
    input: String,
    program: Program,
    args: Vec<String>,
    work: Option<Fingerprint>,
    pub effect: String,
}

fn dirty_state(repo: &Checkout, status: &Status) -> Result<Fingerprint> {
    let mut hash = Sha256::new();
    for change in status.changes.iter().filter(|c| c.side != Side::Index) {
        let (live, _) = Live::load(repo, &status.basis, change)?;
        hash.update(change.path.as_os_str().as_encoded_bytes());
        hash.update([0]);
        hash.update(live.id);
    }
    Ok(hash.finalize().into())
}

fn branch_name(repo: &Checkout, name: &str) -> Result<()> {
    if name.is_empty()
        || name.starts_with('-')
        || name.contains("@{")
        || name.chars().any(char::is_control)
        || repo.text(&["check-ref-format", "--branch", name])? != name
    {
        return fail("Enter a valid branch name, for example feature/retry.");
    }
    Ok(())
}

fn head(basis: &Basis) -> Result<&str> {
    basis
        .head
        .as_deref()
        .ok_or_else(|| Failed::Message("Make the first commit before using this action.".into()))
}

fn outgoing(repo: &Checkout, basis: &Basis) -> Result<(String, String, bool)> {
    let name = basis
        .branch
        .as_deref()
        .ok_or_else(|| Failed::Message("Create or switch to a branch before pushing.".into()))?;
    let reference = format!("refs/heads/{name}");
    let raw = repo.text(&[
        "for-each-ref",
        "--format=%(refname)%00%(upstream:remotename)%00%(upstream:remoteref)",
        &reference,
    ])?;
    let (remote, destination) = raw
        .lines()
        .filter_map(|line| line.split_once('\0'))
        .find(|(r, _)| *r == reference)
        .and_then(|(_, v)| v.split_once('\0'))
        .ok_or(Failed::Format("upstream"))?;
    let first = remote.is_empty() && destination.is_empty();
    let (remote, destination) = if first {
        ("origin", reference.as_str())
    } else {
        (remote, destination)
    };
    if remote.starts_with('-')
        || !repo.text(&["remote"])?.lines().any(|r| r == remote)
        || !destination.starts_with("refs/heads/")
    {
        return fail(
            "No usable remote branch. Configure an upstream or add an origin remote, then refresh.",
        );
    }
    Ok((remote.to_owned(), destination.to_owned(), first))
}

fn has_clove(repo: &Checkout) -> bool {
    // Clove also reports success for a checkout it has never initialized.
    let Ok(status) = Command::new("clove")
        .args(["status", "--json"])
        .current_dir(&repo.root)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return false;
    };
    status.status.success()
        && serde_json::from_slice::<serde_json::Value>(&status.stdout)
            .is_ok_and(|data| data["backend"].is_string() && data["golden"].is_object())
}

fn affected(repo: &Checkout, range: &str) -> Result<String> {
    let text = repo.text(&[
        "log",
        "--max-count=12",
        "--oneline",
        "--no-show-signature",
        range,
        "--",
    ])?;
    Ok(text.lines().map(label).collect::<Vec<_>>().join("\n"))
}

impl Plan {
    pub fn prepare(
        repo: &Checkout,
        status: &Status,
        action: Action,
        item: Option<&Item>,
        input: &str,
    ) -> Result<Self> {
        use Action::*;
        let basis = &status.basis;
        if basis.operation.is_some() && !matches!(action, Continue | Abort | Fetch) {
            return fail(
                "A Git operation is in progress. Continue or abort it before starting another.",
            );
        }
        if status.conflicts() && !matches!(action, Abort | Fetch) {
            return fail(
                "Unresolved conflicts remain. Review each working result and mark it resolved first.",
            );
        }
        let mut program = Program::Git;
        let mut args = Vec::new();
        let mut add = |parts: &[&str]| args.extend(parts.iter().map(|s| (*s).to_owned()));
        let mut work = None;
        let effect = match action {
            Switch | Merge | Rebase => {
                let Some(Item::Branch {
                    name, oid, remote, ..
                }) = item
                else {
                    return fail("Select a branch in Branches first.");
                };
                let kind = if *remote { "remotes" } else { "heads" };
                let reference = format!("refs/{kind}/{name}");
                if repo.text(&["rev-parse", "--verify", &reference])? != *oid {
                    return Err(Failed::Stale("The selected branch"));
                }
                if action == Switch {
                    if *remote {
                        add(&["switch", "--no-overwrite-ignore", "--track", &reference]);
                    } else {
                        branch_name(repo, name)?;
                        add(&["switch", "--no-overwrite-ignore", "--", name]);
                    }
                    format!(
                        "Switch this worktree to {name} at {}. Git will carry compatible local edits across.",
                        short(oid)
                    )
                } else if action == Merge {
                    add(&["merge", "--no-edit", "--no-overwrite-ignore", oid]);
                    format!(
                        "Merge {name} at {} into {}.\n{}",
                        short(oid),
                        basis.name(),
                        affected(repo, &format!("HEAD..{oid}"))?
                    )
                } else {
                    add(&["rebase", oid]);
                    format!(
                        "Replay local commits onto {name} at {}. This rewrites history.\nOld tip  {}\n{}",
                        short(oid),
                        head(basis)?,
                        affected(repo, &format!("{oid}..HEAD"))?
                    )
                }
            }
            NewBranch | NewTree => {
                branch_name(repo, input)?;
                if action == NewBranch {
                    add(&["switch", "-c", input]);
                    format!("Create and switch to {input}. Current edits stay in this worktree.")
                } else {
                    let base = head(basis)?;
                    let location = if has_clove(repo) {
                        program = Program::Clove;
                        add(&["new", input, "--base", base]);
                        "the configured Clove directory".to_owned()
                    } else {
                        let parent = repo
                            .root
                            .parent()
                            .ok_or(Failed::Format("worktree parent"))?;
                        let name = repo
                            .root
                            .file_name()
                            .ok_or(Failed::Format("worktree name"))?
                            .to_string_lossy();
                        let path = parent.join(format!("{name}-{}", input.replace('/', "-")));
                        let value = path.to_str().ok_or(Failed::Format("worktree path"))?;
                        if path
                            .try_exists()
                            .map_err(|e| Failed::Message(e.to_string()))?
                        {
                            return fail(
                                "The destination already exists. Choose another branch name.",
                            );
                        }
                        add(&["worktree", "add", "-b", input, "--", value, base]);
                        path_label(&path)
                    };
                    format!(
                        "Create {input} at {} in {location}. This worktree stays open.",
                        short(base)
                    )
                }
            }
            Stash => {
                if status.changes.is_empty() {
                    return fail("The worktree is clean. There is nothing to stash.");
                }
                head(basis)?;
                work = Some(dirty_state(repo, status)?);
                add(&["stash", "push", "--include-untracked"]);
                if !input.trim().is_empty() {
                    add(&["-m", input]);
                }
                format!(
                    "Save and remove tracked and untracked changes from this worktree. Ignored files stay.\n{} entries, including {} staged.",
                    status.changes.len(),
                    status.staged().count()
                )
            }
            Apply | Pop | Drop => {
                let Some(Item::Stash { key, oid, subject }) = item else {
                    return fail("Select a stash first.");
                };
                if !key.starts_with("stash@{")
                    || repo.text(&["rev-parse", "--verify", key])? != *oid
                {
                    return Err(Failed::Stale("The selected stash"));
                }
                let verb = match action {
                    Apply => "apply",
                    Pop => "pop",
                    _ => "drop",
                };
                add(&["stash", verb, key]);
                let detail = match action {
                    Apply => "Restore the changes and keep the stash.",
                    Pop => "Restore the changes and remove the stash on success.",
                    _ => "Permanently remove this stash entry.",
                };
                format!("{detail}\n{key}   {}   {subject}", short(oid))
            }
            Fetch => {
                add(&["fetch"]);
                "Fetch remote updates. Leave the working files and staging area unchanged.".into()
            }
            Pull | PullRebase => {
                let upstream = status.upstream.as_ref().ok_or_else(|| {
                    Failed::Message("Configure an upstream before pulling.".into())
                })?;
                let (remote, dest, _) = outgoing(repo, basis)?;
                if action == Pull {
                    add(&["pull", "--ff-only", "--no-rebase", "--", &remote, &dest]);
                    format!("Fetch {upstream} and fast-forward {} only.", basis.name())
                } else {
                    add(&["pull", "--rebase", "--", &remote, &dest]);
                    format!(
                        "Fetch {upstream} and replay local commits. This rewrites history.\nOld tip  {}\n{}",
                        head(basis)?,
                        affected(repo, "@{upstream}..HEAD")?
                    )
                }
            }
            Push => {
                let source = head(basis)?;
                let (remote, dest, first) = outgoing(repo, basis)?;
                let branch = basis.name();
                add(&["push", "--no-follow-tags", "--recurse-submodules=no"]);
                if first {
                    add(&["--set-upstream"]);
                }
                add(&["--", &remote, &format!("refs/heads/{branch}:{dest}")]);
                let commits = if first {
                    affected(repo, "HEAD")?
                } else {
                    affected(repo, "@{upstream}..HEAD")?
                };
                let note = if first {
                    "Create or update the remote branch and set its upstream."
                } else {
                    "Push without force."
                };
                format!(
                    "{branch}  {}  →  {remote}/{}\n{note}\n{commits}",
                    short(source),
                    dest.trim_start_matches("refs/heads/")
                )
            }
            Pick | Revert | Interactive => {
                let Some(Item::Commit { oid, subject, .. }) = item else {
                    return fail("Select a commit in History first.");
                };
                let target = format!("{}  {subject}", short(oid));
                match action {
                    Pick => {
                        add(&["cherry-pick", oid]);
                        format!("Apply {target} as a new commit on {}.", basis.name())
                    }
                    Revert => {
                        add(&["revert", "--no-edit", oid]);
                        format!("Create a new commit reversing {target}.")
                    }
                    _ => {
                        if repo.text(&["merge-base", oid, "HEAD"])? != *oid {
                            return fail("Select an ancestor of the current branch.");
                        }
                        let parents = repo.text(&["show", "-s", "--format=%P", oid])?;
                        let start = parents.split_whitespace().next();
                        let range = start
                            .map(|id| format!("{id}..HEAD"))
                            .unwrap_or_else(|| "HEAD".into());
                        add(&[
                            "rebase",
                            "-i",
                            "--autosquash",
                            "--rebase-merges",
                            start.unwrap_or("--root"),
                        ]);
                        format!(
                            "Rewrite history starting at {target}. Use the Git editor to reorder, squash or mark a commit for editing. Abort to return during the rebase.\nOld tip  {}\n{}",
                            head(basis)?,
                            affected(repo, &range)?
                        )
                    }
                }
            }
            Undo => {
                let old = head(basis)?;
                let parent = repo.text(&["rev-parse", "--verify", "HEAD^"])?;
                add(&["reset", "--soft", &parent]);
                format!(
                    "Move {} back one commit to {}. Keep the changes staged and leave working files alone. This rewrites local history.\nOld tip  {old}",
                    basis.name(),
                    short(&parent)
                )
            }
            Continue | Abort => {
                let op = basis
                    .operation
                    .ok_or_else(|| {
                        Failed::Message("No interrupted operation in this worktree.".into())
                    })?
                    .name();
                if action == Continue {
                    add(&[op, "--continue"]);
                    format!("Continue the {op} with the staged result. Git may open an editor.")
                } else {
                    work = Some(dirty_state(repo, status)?);
                    add(&[op, "--abort"]);
                    format!(
                        "Abort the {op} and return to its starting point. Current conflict resolution edits can be lost."
                    )
                }
            }
            _ => return fail("Choose a Git operation from the actions menu."),
        };
        Ok(Self {
            action,
            basis: basis.clone(),
            item: item.cloned(),
            input: input.into(),
            program,
            args,
            work,
            effect,
        })
    }

    pub fn description(&self) -> String {
        let program = match self.program {
            Program::Git => "git",
            Program::Clove => "clove",
        };
        let args = self
            .args
            .iter()
            .map(|a| {
                if a.contains(char::is_whitespace) {
                    format!("{a:?}")
                } else {
                    label(a)
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        format!(
            "{}\n\n{program} {args}\n{}",
            self.effect,
            path_label(&self.basis.root)
        )
    }

    pub fn action(&self) -> Action {
        self.action
    }

    /// Safe, routine operations run at once. Anything that rewrites history,
    /// deletes saved work or merges asks first.
    pub fn needs_confirmation(&self) -> bool {
        !matches!(
            self.action,
            Action::Fetch
                | Action::Pull
                | Action::Push
                | Action::NewBranch
                | Action::NewTree
                | Action::Switch
                | Action::Stash
                | Action::Apply
                | Action::Pop
        )
    }

    /// Operations that may open Git's editor leave the screen to Git.
    pub fn needs_terminal(&self) -> bool {
        matches!(self.action, Action::Interactive | Action::Continue)
    }

    /// What finished, in a few words for the footer.
    pub fn done(&self) -> String {
        match self.action {
            Action::Fetch => "fetched".into(),
            Action::Pull | Action::PullRebase => format!("pulled into {}", self.basis.name()),
            Action::Push => format!("pushed {}", self.basis.name()),
            Action::NewBranch | Action::Switch => "switched branch".into(),
            Action::NewTree => format!("created worktree {}", label(&self.input)),
            Action::Stash => "stashed changes".into(),
            Action::Apply => "applied stash".into(),
            Action::Pop => "popped stash".into(),
            Action::Drop => "dropped stash".into(),
            Action::Undo => "undid the last commit, changes stay staged".into(),
            _ => self.action.description().to_owned(),
        }
    }

    /// Runs the operation. With `capture`, Git gets no terminal: prompts
    /// for credentials fail instead of hanging, and Git's output comes back
    /// in the error so the person can read it inside Leaf.
    pub fn execute(self, repo: &Checkout, capture: bool) -> Result<String> {
        let _lock = repo.write_lock()?;
        let status = repo.check(&self.basis)?;
        let fresh = Self::prepare(repo, &status, self.action, self.item.as_ref(), &self.input)?;
        if fresh != self {
            return Err(Failed::Stale("The operation target or working changes"));
        }
        let done = self.done();
        let mut command = match self.program {
            Program::Git => repo.command(),
            Program::Clove => {
                let mut cmd = Command::new("clove");
                cmd.current_dir(&repo.root);
                cmd
            }
        };
        let action = self.action.description().to_owned();
        command.args(self.args);
        if !capture {
            let exit = command.status().map_err(|source| Failed::Start {
                action: action.clone(),
                source,
            })?;
            if !exit.success() {
                return fail(format!(
                    "Git stopped ({exit}). Check the output and the refreshed worktree before retrying."
                ));
            }
            return Ok(done);
        }
        let output = command
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes")
            .stdin(Stdio::null())
            .output()
            .map_err(|source| Failed::Start {
                action: action.clone(),
                source,
            })?;
        if !output.status.success() {
            let said = String::from_utf8_lossy(&output.stderr);
            let said = said.trim();
            let said = if said.is_empty() {
                String::from_utf8_lossy(&output.stdout).trim().to_owned()
            } else {
                said.to_owned()
            };
            return fail(format!(
                "Couldn't {action} ({}). The worktree has been refreshed; check it before retrying. If Git needs a password or passphrase, run the command in a shell once.\n\n{}",
                output.status,
                label_lines(&said)
            ));
        }
        Ok(done)
    }
}

/// Git's own words, without control characters, newlines kept.
fn label_lines(text: &str) -> String {
    text.lines().map(label).collect::<Vec<_>>().join("\n")
}

pub fn resolve(repo: &Checkout, live: &Live) -> Result<()> {
    let _lock = repo.write_lock()?;
    if live.change.side != Side::Conflict || live.change.submodule {
        return fail("Select the working result of a file conflict first.");
    }
    live.verify(repo)?;
    let path = &live.change.path;
    match Version::read(repo, path)? {
        Version::Text { text, .. }
            if text.lines().any(|l| {
                l.starts_with("<<<<<<<") || l.starts_with(">>>>>>>") || l.starts_with("=======")
            }) =>
        {
            return fail(
                "Conflict markers remain. Edit the working file, then refresh and review the result.",
            );
        }
        Version::Opaque { .. } => {
            return fail("Leaf can't preview this result. Resolve the file directly in Git.");
        }
        _ => {}
    }
    repo.write(&["add", "--all"], &[path])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::tests::Fixture;
    use crate::gitlist::{Conflict, Request, Tab};

    fn prepare(f: &Fixture, action: Action, tab: Tab, input: &str) -> Plan {
        let request = Request {
            tab,
            index: 0,
            item: None,
            side: Conflict::Result,
            limit: 20,
            round: None,
        };
        let page = request.load(&f.repo).unwrap();
        Plan::prepare(&f.repo, &page.status, action, page.items.first(), input).unwrap()
    }

    #[test]
    fn a_stash_preview_expires_if_a_working_file_or_the_stack_changes() {
        let f = Fixture::new();
        f.base("one\n");
        f.file("file", "work\n");
        let plan = prepare(&f, Action::Stash, Tab::Changes, "keep");
        f.file("file", "new\n");
        assert!(matches!(plan.execute(&f.repo, true), Err(Failed::Stale(_))));
        prepare(&f, Action::Stash, Tab::Changes, "keep")
            .execute(&f.repo, true)
            .unwrap();
        let drop = prepare(&f, Action::Drop, Tab::Stashes, "");
        f.file("other", "new untracked");
        f.git(&["stash", "push", "-u", "-m", "another"]);
        assert!(matches!(drop.execute(&f.repo, true), Err(Failed::Stale(_))));
        assert_eq!(f.git(&["stash", "list"]).lines().count(), 2);
    }

    #[test]
    fn create_switch_and_soft_undo_leave_changes_available() {
        let f = Fixture::new();
        f.base("initial\n");
        prepare(&f, Action::NewBranch, Tab::Changes, "topic")
            .execute(&f.repo, true)
            .unwrap();
        assert_eq!(f.git(&["branch", "--show-current"]), "topic");
        f.file("file", "local change\n");
        f.git(&["commit", "-qam", "change"]);
        prepare(&f, Action::Undo, Tab::Changes, "")
            .execute(&f.repo, true)
            .unwrap();
        assert_eq!(f.git(&["show", ":file"]), "local change");
        assert_eq!(f.git(&["show", "HEAD:file"]), "initial");
        prepare(&f, Action::Switch, Tab::Branches, "")
            .execute(&f.repo, true)
            .unwrap();
        assert_eq!(f.git(&["branch", "--show-current"]), "main");
        assert_eq!(f.git(&["show", ":file"]), "local change");
    }

    #[test]
    fn push_names_its_destination_and_pull_uses_the_tracking_branch() {
        let f = Fixture::new();
        f.base("first\n");
        let remote = tempfile::tempdir().unwrap();
        let path = remote.path().to_str().unwrap();
        f.git(&["init", "--bare", "--initial-branch=main", path]);
        f.git(&["remote", "add", "origin", path]);
        let push = prepare(&f, Action::Push, Tab::Changes, "");
        assert!(push.description().contains("origin/main"));
        push.execute(&f.repo, true).unwrap();
        let other = Fixture::new();
        other.git(&["remote", "add", "origin", path]);
        other.git(&["pull", "--ff-only", "origin", "main"]);
        other.file("file", "remote change\n");
        other.git(&["commit", "-qam", "next"]);
        other.git(&["push", "origin", "main"]);
        prepare(&f, Action::Fetch, Tab::Changes, "")
            .execute(&f.repo, true)
            .unwrap();
        assert_eq!(f.repo.status().unwrap().behind, 1);
        prepare(&f, Action::Pull, Tab::Changes, "")
            .execute(&f.repo, true)
            .unwrap();
        assert_eq!(f.git(&["show", "HEAD:file"]), "remote change");
    }

    #[test]
    fn another_leaf_writer_cannot_change_a_locked_repository() {
        let f = Fixture::new();
        f.base("one\n");
        let first = f.repo.write_lock().unwrap();
        let plan = prepare(&f, Action::NewBranch, Tab::Changes, "blocked");
        assert!(plan.execute(&f.repo, true).is_err());
        assert_eq!(f.git(&["branch", "--show-current"]), "main");
        drop(first);
        let _second = f.repo.write_lock().unwrap();
    }
}
