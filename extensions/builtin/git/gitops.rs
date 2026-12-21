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
    /// Two Git commands in a row, through `sh`.
    Shell,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Plan {
    action: Action,
    basis: Basis,
    item: Option<Item>,
    input: String,
    program: Program,
    args: Vec<String>,
    /// Variables for Git, such as Leaf as its editor during a rebase.
    env: Vec<(String, String)>,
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
        let mut env: Vec<(String, String)> = Vec::new();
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
            Pick | Revert | Interactive if action != Pick || input.trim().is_empty() => {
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
            UndoCommit => {
                let old = head(basis)?;
                let parent = repo.text(&["rev-parse", "--verify", "HEAD^"])?;
                add(&["reset", "--soft", &parent]);
                format!(
                    "Move {} back one commit to {}. Keep the changes staged and leave working files alone. This rewrites local history.\nOld tip  {old}",
                    basis.name(),
                    short(&parent)
                )
            }
            Undo | Redo => {
                let step = Step::find(repo, action == Redo)?;
                add(&step.args.iter().map(String::as_str).collect::<Vec<_>>());
                env.push(("GIT_REFLOG_ACTION".into(), step.reflog));
                step.effect
            }
            Squash | FixupCommit | DropCommit if input.split_whitespace().count() > 1 => {
                // A range from the list, newest first.
                let oids: Vec<&str> = input.split_whitespace().collect();
                let oldest = oids[oids.len() - 1];
                let base = rebase_base(repo, oldest, DropCommit)?;
                for oid in &oids {
                    if repo
                        .read(&["merge-base", "--is-ancestor", oid, "HEAD"])
                        .is_err()
                    {
                        return fail("Select commits on the current branch.");
                    }
                }
                let (verb, rest) = match action {
                    DropCommit => ("drop", &oids[..]),
                    Squash => ("squash", &oids[..oids.len() - 1]),
                    _ => ("fixup", &oids[..oids.len() - 1]),
                };
                add(&["rebase", "-i", "--autostash"]);
                add(&[base.as_deref().unwrap_or("--root")]);
                env.push(("GIT_SEQUENCE_EDITOR".into(), editor("todo")?));
                env.push(("LEAF_GIT_TODO".into(), format!("{verb} {}", rest.join(","))));
                env.push(("GIT_EDITOR".into(), "true".into()));
                let count = oids.len();
                match action {
                    DropCommit => format!(
                        "Remove {count} commits and their changes from {}. z undoes it.",
                        basis.name()
                    ),
                    Squash => format!(
                        "Squash {count} commits into the oldest of them, keeping every message."
                    ),
                    _ => format!(
                        "Squash {count} commits into the oldest of them, keeping only its message."
                    ),
                }
            }
            Pick | PasteCommits if !input.trim().is_empty() => {
                // Oldest first, so they apply in their order.
                let oids: Vec<&str> = input.split_whitespace().collect();
                add(&["cherry-pick"]);
                add(&oids);
                let count = oids.len();
                let noun = if count == 1 { "commit" } else { "commits" };
                format!("Apply {count} {noun} on top of {}.", basis.name())
            }
            PasteCommits => return fail("Copy commits first: select them in History and press C."),
            AmendInto => {
                let (oid, subject) = commit(item)?;
                let target = format!("{}  {subject}", short(oid));
                if status.staged().next().is_none() {
                    return fail("Stage the changes to put into this commit first.");
                }
                if basis.head.as_deref() == Some(oid.as_str()) {
                    add(&["commit", "--amend", "--no-edit", "--no-verify"]);
                    format!("Add the staged changes to {target}.")
                } else {
                    let base = rebase_base(repo, oid, DropCommit)?;
                    program = Program::Shell;
                    add(&[
                        "-c",
                        "git commit -q --no-verify --fixup=\"$1\" && GIT_SEQUENCE_EDITOR=: git rebase -q -i --autosquash --autostash \"$2\"",
                        "sh",
                        oid,
                        base.as_deref().unwrap_or("--root"),
                    ]);
                    format!(
                        "Add the staged changes to {target}. This rewrites the commits after it."
                    )
                }
            }
            BisectBad | BisectGood | BisectSkip => {
                let (oid, subject) = commit(item)?;
                let target = format!("{}  {subject}", short(oid));
                let bisecting = repo.dir.join("BISECT_LOG").exists();
                match (action, bisecting) {
                    (BisectBad, false) => {
                        add(&["bisect", "start", oid]);
                        format!(
                            "Start a bisect with {target} as the first commit with the bug. Then mark a commit without it as good."
                        )
                    }
                    (_, false) => {
                        return fail(
                            "Mark a commit that has the bug first: find bisect bad under :.",
                        );
                    }
                    (BisectBad, true) => {
                        add(&["bisect", "bad", oid]);
                        format!("Mark {target} as having the bug.")
                    }
                    (BisectGood, true) => {
                        add(&["bisect", "good", oid]);
                        format!("Mark {target} as free of the bug.")
                    }
                    _ => {
                        add(&["bisect", "skip", oid]);
                        format!("Skip {target}.")
                    }
                }
            }
            BisectReset => {
                if !repo.dir.join("BISECT_LOG").exists() {
                    return fail("No bisect is running in this worktree.");
                }
                add(&["bisect", "reset"]);
                "Stop bisecting and return to the branch you started on.".into()
            }
            RemoveTree => {
                let Some(Item::Tree(tree)) = item else {
                    return fail("Select a worktree in Worktrees first.");
                };
                if tree.root == repo.root {
                    return fail(
                        "Leaf is showing this worktree. Open another one with enter first.",
                    );
                }
                let path = tree.root.to_string_lossy().into_owned();
                add(&["worktree", "remove", &path]);
                format!(
                    "Remove the worktree at {}. Its branch stays. Git refuses if it has uncommitted changes.",
                    path_label(&tree.root)
                )
            }
            UpdateSubmodule => {
                let Some(Item::Submodule { path, .. }) = item else {
                    return fail("Select a submodule in Worktrees first.");
                };
                let name = path.to_string_lossy().into_owned();
                add(&["submodule", "update", "--init", "--recursive", "--", &name]);
                format!("Check out the recorded commit in {}.", path_label(path))
            }
            Reword | Squash | FixupCommit | DropCommit | MoveUp | MoveDown | EditCommit => {
                let (oid, subject) = commit(item)?;
                let target = format!("{}  {subject}", short(oid));
                if action == Reword && input.trim().is_empty() {
                    return fail("Enter a commit message.");
                }
                if action == Reword && basis.head.as_deref() == Some(oid.as_str()) {
                    // The newest commit needs no rebase.
                    add(&[
                        "commit",
                        "--amend",
                        "--only",
                        "--allow-empty",
                        "-m",
                        input.trim(),
                    ]);
                    format!("Change the message of {target}.")
                } else {
                    let base = rebase_base(repo, oid, action)?;
                    add(&["rebase", "-i", "--autostash"]);
                    add(&[base.as_deref().unwrap_or("--root")]);
                    let verb = match action {
                        Reword => "reword",
                        Squash => "squash",
                        FixupCommit => "fixup",
                        DropCommit => "drop",
                        MoveUp => "up",
                        MoveDown => "down",
                        _ => "edit",
                    };
                    env.push(("GIT_SEQUENCE_EDITOR".into(), editor("todo")?));
                    env.push(("LEAF_GIT_TODO".into(), format!("{verb} {oid}")));
                    if action == Reword {
                        env.push(("GIT_EDITOR".into(), editor("message")?));
                        env.push(("LEAF_GIT_MESSAGE".into(), input.trim().to_owned()));
                    } else {
                        // Squashing keeps both messages as Git combines them.
                        env.push(("GIT_EDITOR".into(), "true".into()));
                    }
                    match action {
                        Reword => format!(
                            "Change the message of {target}. This rewrites the commits after it."
                        ),
                        Squash => format!(
                            "Squash {target} into the commit before it, keeping both messages."
                        ),
                        FixupCommit => {
                            format!("Fold {target} into the commit before it and drop its message.")
                        }
                        DropCommit => format!(
                            "Remove {target} and its changes from {}. This rewrites the commits after it. z undoes it.",
                            basis.name()
                        ),
                        MoveUp => format!("Move {target} after its child."),
                        MoveDown => format!("Move {target} before its parent."),
                        _ => format!(
                            "Stop the rebase at {target}. Change files, stage them and choose amend, then continue from :."
                        ),
                    }
                }
            }
            ResetTo | ResetSoft | ResetHard => {
                let (oid, subject) = commit(item)?;
                head(basis)?;
                let (mode, keep) = match action {
                    ResetSoft => ("--soft", "Keep its changes staged."),
                    ResetHard => {
                        work = Some(dirty_state(repo, status)?);
                        (
                            "--hard",
                            "Discard every staged and working change. z undoes the move, not lost edits.",
                        )
                    }
                    _ => (
                        "--mixed",
                        "Keep its changes in the working files, unstaged.",
                    ),
                };
                add(&["reset", mode, oid]);
                format!("Move {} to {}  {subject}. {keep}", basis.name(), short(oid))
            }
            Checkout => {
                let (oid, subject) = commit(item)?;
                add(&["switch", "--detach", oid]);
                format!("Check out {}  {subject} without a branch.", short(oid))
            }
            BranchFrom => {
                let (oid, _) = commit(item)?;
                branch_name(repo, input)?;
                add(&["switch", "-c", input, oid]);
                format!("Create {input} at {} and switch to it.", short(oid))
            }
            Tag => {
                let (oid, _) = commit(item)?;
                if input.is_empty()
                    || input.starts_with('-')
                    || repo
                        .read(&["check-ref-format", &format!("refs/tags/{input}")])
                        .is_err()
                {
                    return fail("Enter a valid tag name, for example v1.2.0.");
                }
                add(&["tag", input, oid]);
                format!("Tag {} as {input}.", short(oid))
            }
            DeleteBranch | ForceDelete | RenameBranch | Upstream => {
                let Some(Item::Branch { name, remote, .. }) = item else {
                    return fail("Select a branch in Branches first.");
                };
                match (action, *remote) {
                    (DeleteBranch, true) => {
                        let (remote_name, branch) = name
                            .split_once('/')
                            .ok_or(Failed::Format("remote branch name"))?;
                        add(&["push", remote_name, "--delete", branch]);
                        format!(
                            "Delete {branch} on {remote_name}. Others lose it on their next fetch."
                        )
                    }
                    (DeleteBranch | ForceDelete, false) => {
                        if basis.branch.as_deref() == Some(name.as_str()) {
                            return fail("Switch to another branch before deleting this one.");
                        }
                        let flag = if action == ForceDelete { "-D" } else { "-d" };
                        add(&["branch", flag, name]);
                        if action == ForceDelete {
                            format!("Delete {name}, even with commits no other branch has.")
                        } else {
                            format!(
                                "Delete {name}. Git refuses if it has unmerged commits; D forces it."
                            )
                        }
                    }
                    (RenameBranch, false) => {
                        branch_name(repo, input)?;
                        add(&["branch", "-m", name, input]);
                        format!("Rename {name} to {input}.")
                    }
                    (Upstream, true) => {
                        let current = basis
                            .branch
                            .as_deref()
                            .ok_or_else(|| Failed::Message("Switch to a branch first.".into()))?;
                        add(&["branch", &format!("--set-upstream-to={name}"), current]);
                        format!("Make {current} track {name}.")
                    }
                    (Upstream, false) => {
                        let remote_name = first_remote(repo)?;
                        let upstream = format!("{remote_name}/{name}");
                        if repo
                            .read(&["rev-parse", "--verify", &format!("refs/remotes/{upstream}")])
                            .is_err()
                        {
                            return fail(format!(
                                "{upstream} doesn't exist. Push the branch with P first."
                            ));
                        }
                        add(&["branch", &format!("--set-upstream-to={upstream}"), name]);
                        format!("Make {name} track {upstream}.")
                    }
                    _ => return fail("Select a local branch to change it."),
                }
            }
            DeleteTag | PushTag => {
                let Some(Item::Tag { name, .. }) = item else {
                    return fail("Select a tag in Branches first.");
                };
                if action == DeleteTag {
                    add(&["tag", "-d", name]);
                    format!("Delete the tag {name} here. Copies on remotes stay.")
                } else {
                    let remote_name = first_remote(repo)?;
                    add(&["push", &remote_name, &format!("refs/tags/{name}")]);
                    format!("Push the tag {name} to {remote_name}.")
                }
            }
            RemoveRemote => {
                let Some(Item::Remote { name, url }) = item else {
                    return fail("Select a remote in Branches first.");
                };
                add(&["remote", "remove", name]);
                format!("Remove the remote {name} ({url}) and its remote branches here.")
            }
            AddRemote => {
                let mut words = input.split_whitespace();
                let (Some(name), Some(url), None) = (words.next(), words.next(), words.next())
                else {
                    return fail(
                        "Enter a name and a URL, for example upstream git@github.com:org/repo.git.",
                    );
                };
                if name.starts_with('-') || url.starts_with('-') {
                    return fail("Enter a name and a URL that don't start with -.");
                }
                add(&["remote", "add", name, url]);
                format!("Add the remote {name} at {url}.")
            }
            ForcePush => {
                let (remote_name, dest, first) = outgoing(repo, basis)?;
                let branch = basis.name();
                add(&[
                    "push",
                    "--force-with-lease",
                    "--no-follow-tags",
                    "--recurse-submodules=no",
                ]);
                if first {
                    add(&["--set-upstream"]);
                }
                add(&["--", &remote_name, &format!("refs/heads/{branch}:{dest}")]);
                format!(
                    "Overwrite {remote_name}/{} with {branch}, unless someone pushed since your last fetch.",
                    dest.trim_start_matches("refs/heads/")
                )
            }
            StashStaged | StashFile => {
                head(basis)?;
                work = Some(dirty_state(repo, status)?);
                if action == StashStaged {
                    if status.staged().next().is_none() {
                        return fail("Nothing is staged. Stage what you want to stash first.");
                    }
                    add(&["stash", "push", "--staged"]);
                    "Save the staged changes in a stash and remove them from the worktree.".into()
                } else {
                    let Some(Item::File(change)) = item else {
                        return fail("Select a file in Changes first.");
                    };
                    let path = change.path.to_str().ok_or_else(|| {
                        Failed::Message("This file's name isn't UTF-8. Stash it in a shell.".into())
                    })?;
                    add(&["stash", "push", "--include-untracked", "--", path]);
                    format!(
                        "Save {} in a stash and remove it from the worktree.",
                        change.label()
                    )
                }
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
            env,
            work,
            effect,
        })
    }

    pub fn description(&self) -> String {
        let program = match self.program {
            Program::Git => "git",
            Program::Clove => "clove",
            Program::Shell => "sh",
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

    /// The same branch delete with `-D`, for after Git refused `-d`.
    pub fn forced(&self, repo: &Checkout) -> Result<Self> {
        let status = repo.status()?;
        Self::prepare(repo, &status, Action::ForceDelete, self.item.as_ref(), "")
    }

    /// Operations that only change refs, remotes or the stash list. A
    /// failure leaves the working files as they were.
    fn keeps_worktree(&self) -> bool {
        matches!(
            self.action,
            Action::Fetch
                | Action::Push
                | Action::ForcePush
                | Action::DeleteBranch
                | Action::ForceDelete
                | Action::RenameBranch
                | Action::Upstream
                | Action::Tag
                | Action::DeleteTag
                | Action::PushTag
                | Action::AddRemote
                | Action::RemoveRemote
        )
    }

    /// Only talking to a remote or signing a commit can ask for a password
    /// or passphrase. Git names the signing program when signing fails.
    fn may_need_credentials(&self, said: &str) -> bool {
        let network = matches!(
            self.action,
            Action::Fetch
                | Action::Pull
                | Action::PullRebase
                | Action::Push
                | Action::ForcePush
                | Action::PushTag
                | Action::UpdateSubmodule
        ) || self.args.first().is_some_and(|a| a == "push");
        let said = said.to_lowercase();
        network
            || ["gpg", "ssh-keygen", "failed to sign"]
                .iter()
                .any(|word| said.contains(word))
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
                | Action::StashStaged
                | Action::StashFile
                | Action::Apply
                | Action::Pop
                | Action::Checkout
                | Action::BranchFrom
                | Action::Tag
                | Action::RenameBranch
                | Action::Upstream
                | Action::PushTag
                | Action::AddRemote
                | Action::Reword
                | Action::Squash
                | Action::FixupCommit
                | Action::MoveUp
                | Action::MoveDown
                | Action::EditCommit
                | Action::ResetTo
                | Action::ResetSoft
                | Action::Undo
                | Action::Redo
                | Action::PasteCommits
                | Action::AmendInto
                | Action::BisectBad
                | Action::BisectGood
                | Action::BisectSkip
                | Action::BisectReset
                | Action::UpdateSubmodule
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
            Action::UndoCommit => "undid the last commit, changes stay staged".into(),
            Action::Undo | Action::Redo => self.effect.to_lowercase(),
            Action::Reword => "reworded".into(),
            Action::Squash => "squashed".into(),
            Action::FixupCommit => "folded into the commit before".into(),
            Action::DropCommit => "dropped the commit · z undoes it".into(),
            Action::MoveUp | Action::MoveDown => "moved the commit".into(),
            Action::EditCommit => "stopped at the commit · amend, then continue from :".into(),
            Action::ResetTo | Action::ResetSoft | Action::ResetHard => {
                format!("reset {}", self.basis.name())
            }
            Action::Checkout => "checked out the commit".into(),
            Action::BranchFrom => format!("switched to {}", label(&self.input)),
            Action::Tag => format!("tagged {}", label(&self.input)),
            Action::DeleteBranch | Action::ForceDelete => "deleted the branch".into(),
            Action::RenameBranch => format!("renamed to {}", label(&self.input)),
            Action::Upstream => "set the upstream".into(),
            Action::DeleteTag => "deleted the tag".into(),
            Action::PushTag => "pushed the tag".into(),
            Action::RemoveRemote => "removed the remote".into(),
            Action::AddRemote => "added the remote".into(),
            Action::ForcePush => format!("force pushed {}", self.basis.name()),
            Action::StashStaged | Action::StashFile => "stashed".into(),
            Action::PasteCommits => "pasted the commits".into(),
            Action::AmendInto => "amended the commit · z undoes it".into(),
            Action::BisectBad | Action::BisectGood | Action::BisectSkip => "marked".into(),
            Action::BisectReset => "stopped bisecting".into(),
            Action::RemoveTree => "removed the worktree".into(),
            Action::UpdateSubmodule => "updated the submodule".into(),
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
            Program::Clove | Program::Shell => {
                let mut cmd = Command::new(if self.program == Program::Clove {
                    "clove"
                } else {
                    "sh"
                });
                cmd.current_dir(&repo.root);
                cmd
            }
        };
        let action = self.action.description().to_owned();
        command.envs(self.env.iter().map(|(k, v)| (k, v)));
        command.args(&self.args);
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
            if PROMPTS.iter().any(|p| said.contains(p)) {
                return Err(Failed::Prompt);
            }
            if self.action == Action::DeleteBranch
                && self.args.first().is_some_and(|a| a == "branch")
                && said.contains("not fully merged")
                && let Some(Item::Branch { name, .. }) = &self.item
            {
                return Err(Failed::Unmerged(label(name)));
            }
            let mut advice = format!("Couldn't {action} ({}).", output.status);
            if !self.keeps_worktree() {
                advice.push_str(" Leaf refreshed the worktree. Check it before retrying.");
            }
            if self.may_need_credentials(&said) {
                advice.push_str(
                    " If Git needs a password or passphrase, run the command in a shell once.",
                );
            }
            return Err(Failed::Refused {
                said: label_lines(&said),
                advice,
            });
        }
        if matches!(
            self.action,
            Action::BisectBad | Action::BisectGood | Action::BisectSkip
        ) {
            // Git says how many steps are left, or which commit it found.
            let said = String::from_utf8_lossy(&output.stdout);
            if let Some(line) = said.lines().find(|l| !l.trim().is_empty()) {
                return Ok(label(line));
            }
        }
        Ok(done)
    }
}

/// Git's own words, without control characters, newlines kept.
fn label_lines(text: &str) -> String {
    text.lines().map(label).collect::<Vec<_>>().join("\n")
}

/// What Git prints when it wanted to ask for credentials and couldn't.
const PROMPTS: &[&str] = &[
    "terminal prompts disabled",
    "could not read Username",
    "could not read Password",
    "Permission denied (publickey",
    "passphrase",
    "Host key verification failed",
];

/// Leaf marks its own undo and redo in the reflog with this, so the next
/// undo steps past them, as lazygit does.
const UNDO: &str = "leaf undo";
const REDO: &str = "leaf redo";

fn commit(item: Option<&Item>) -> Result<(&String, &String)> {
    match item {
        Some(Item::Commit { oid, subject, .. } | Item::Tag { oid, subject, .. }) => {
            Ok((oid, subject))
        }
        _ => fail("Select a commit in History or the reflog first."),
    }
}

/// Which side of a conflict to keep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    Ours,
    Theirs,
    Both,
}

/// Rewrites the conflict blocks in a file's text, keeping one side or both.
/// With a line number, only the block containing that line changes.
/// Returns `None` when no block matched.
pub fn keep(text: &str, keep: Keep, line: Option<usize>) -> Option<String> {
    enum Part {
        Outside,
        Ours,
        Base,
        Theirs,
    }
    let mut out = String::with_capacity(text.len());
    let mut block = String::new();
    let (mut ours, mut theirs) = (String::new(), String::new());
    let mut part = Part::Outside;
    let mut start = 0;
    let mut changed = false;
    for (index, raw) in text.split_inclusive('\n').enumerate() {
        let number = index + 1;
        match part {
            Part::Outside if raw.starts_with("<<<<<<<") => {
                part = Part::Ours;
                start = number;
                block.clear();
                ours.clear();
                theirs.clear();
                block.push_str(raw);
                continue;
            }
            Part::Outside => {
                out.push_str(raw);
                continue;
            }
            _ => block.push_str(raw),
        }
        match part {
            Part::Ours | Part::Base if raw.starts_with("=======") => part = Part::Theirs,
            Part::Ours if raw.starts_with("|||||||") => part = Part::Base,
            Part::Ours => ours.push_str(raw),
            Part::Theirs if raw.starts_with(">>>>>>>") => {
                part = Part::Outside;
                if line.is_none_or(|l| (start..=number).contains(&l)) {
                    changed = true;
                    match keep {
                        Keep::Ours => out.push_str(&ours),
                        Keep::Theirs => out.push_str(&theirs),
                        Keep::Both => {
                            out.push_str(&ours);
                            out.push_str(&theirs);
                        }
                    }
                } else {
                    out.push_str(&block);
                }
            }
            Part::Theirs => theirs.push_str(raw),
            Part::Base | Part::Outside => {}
        }
    }
    // An unterminated block stays as it was.
    if !matches!(part, Part::Outside) {
        out.push_str(&block);
    }
    changed.then_some(out)
}

/// Moves part of a commit out of it and into the staged changes. `patch` is
/// that part as the commit made it, built so it also applies in reverse to
/// the commit's tree. The commit is rebuilt without it, the commits after
/// it are replayed, and the part is staged.
pub fn uncommit(repo: &Checkout, basis: &Basis, oid: &str, patch: &[u8]) -> Result<String> {
    let _lock = repo.write_lock()?;
    let status = repo.check(basis)?;
    if basis.operation.is_some() || status.conflicts() {
        return fail("Finish the current Git operation first.");
    }
    let head = head(basis)?.to_owned();
    if repo
        .read(&["merge-base", "--is-ancestor", oid, "HEAD"])
        .is_err()
    {
        return fail("Select a commit on the current branch.");
    }
    let newest = head == oid;
    if !newest && status.staged().next().is_some() {
        return fail(
            "Commit or unstage the staged changes first, so they stay apart from the lines you move.",
        );
    }
    let saved = repo.dir.join("leaf-uncommit.patch");
    std::fs::write(&saved, patch)
        .map_err(|e| Failed::Message(format!("Couldn't save the patch ({e}). Nothing changed.")))?;
    // Rebuild the commit's tree without the part, in a scratch index.
    let index = repo.dir.join("leaf-uncommit.index");
    let scratch = |args: &[&str]| -> Result<String> {
        let out = repo
            .command()
            .env("GIT_INDEX_FILE", &index)
            .args(args)
            .output()
            .map_err(|source| Failed::Start {
                action: "rebuild the commit".into(),
                source,
            })?;
        if !out.status.success() {
            return fail(format!(
                "Couldn't take the lines out of the commit; it is unchanged.\n\n{}",
                label_lines(String::from_utf8_lossy(&out.stderr).trim())
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    scratch(&["read-tree", oid])?;
    let saved_path = saved.to_string_lossy().into_owned();
    scratch(&["apply", "--cached", "--reverse", &saved_path])?;
    let tree = scratch(&["write-tree"])?;
    let _ = std::fs::remove_file(&index);
    let parents = repo.text(&["show", "-s", "--format=%P", oid])?;
    let who = repo.text(&[
        "show",
        "-s",
        "--format=%an%x00%ae%x00%ad",
        "--date=raw",
        oid,
    ])?;
    let message = repo.text(&["show", "-s", "--format=%B", oid])?;
    let mut fields = who.split('\0');
    let mut make = repo.command();
    make.args(["commit-tree", &tree, "-m", &message]);
    for parent in parents.split_whitespace() {
        make.args(["-p", parent]);
    }
    for var in ["GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_AUTHOR_DATE"] {
        make.env(var, fields.next().unwrap_or_default());
    }
    let out = make.output().map_err(|source| Failed::Start {
        action: "rebuild the commit".into(),
        source,
    })?;
    if !out.status.success() {
        return fail(format!(
            "Couldn't rebuild the commit; it is unchanged.\n\n{}",
            label_lines(String::from_utf8_lossy(&out.stderr).trim())
        ));
    }
    let rebuilt = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if newest {
        // The index and working files keep the lines, so they show as staged.
        repo.write(&["reset", "--soft", &rebuilt], &[])?;
    } else {
        repo.write(&["rebase", "--autostash", "--onto", &rebuilt, oid], &[])
            .map_err(|e| Failed::Message(format!(
                "Later commits change the same lines, so the rebase stopped. Resolve the conflicts and continue from :, then stage the lines with `git apply --index {}`.\n\n{e}",
                path_label(&saved)
            )))?;
        repo.write(&["apply", "--index", &saved_path], &[]).map_err(|e| {
            Failed::Message(format!(
                "The lines left the commit, but your working files changed them too. Stage them by hand with `git apply --index --3way {}`.\n\n{e}",
                path_label(&saved)
            ))
        })?;
    }
    let _ = std::fs::remove_file(&saved);
    Ok("moved the lines out · they're staged · z undoes it".into())
}

/// Whether a file's text still has conflict markers.
pub fn has_markers(text: &str) -> bool {
    text.lines().any(|l| l.starts_with("<<<<<<<"))
}

fn first_remote(repo: &Checkout) -> Result<String> {
    let remotes = repo.text(&["remote"])?;
    let mut names = remotes.lines();
    let first = names.next().map(str::to_owned);
    if remotes.lines().any(|r| r == "origin") {
        return Ok("origin".into());
    }
    first.ok_or_else(|| Failed::Message("Add a remote first: find add remote under :.".into()))
}

/// Leaf itself, as a shell command Git can run as an editor.
fn editor(role: &str) -> Result<String> {
    let exe = crate::executable()
        .map_err(|e| Failed::Message(format!("Couldn't find Leaf's own path ({e}).")))?;
    let exe = exe.to_str().ok_or_else(|| {
        Failed::Message("Leaf's path isn't UTF-8. Use : interactive rebase.".into())
    })?;
    Ok(format!("'{}' git __{role}", exe.replace('\'', r"'\''")))
}

/// The commit a one-commit rebase starts after, or `None` for the root.
/// Squash, fixup and moving down also rewrite the parent, so they start
/// one further back.
fn rebase_base(repo: &Checkout, oid: &str, action: Action) -> Result<Option<String>> {
    if repo
        .read(&["merge-base", "--is-ancestor", oid, "HEAD"])
        .is_err()
    {
        return fail("Select a commit on the current branch.");
    }
    let parents = |id: &str| -> Result<Vec<String>> {
        Ok(repo
            .text(&["show", "-s", "--format=%P", id])?
            .split_whitespace()
            .map(str::to_owned)
            .collect())
    };
    let mine = parents(oid)?;
    if mine.len() > 1 {
        return fail("This is a merge commit. Use : interactive rebase for it.");
    }
    if action == Action::MoveUp && repo.text(&["rev-parse", "HEAD"])? == oid {
        return fail("This is the newest commit. There is nothing after it.");
    }
    let base = if matches!(
        action,
        Action::Squash | Action::FixupCommit | Action::MoveDown
    ) {
        let Some(parent) = mine.first() else {
            return fail("This is the first commit. There is nothing before it.");
        };
        let grand = parents(parent)?;
        if grand.len() > 1 {
            return fail("The commit before this one is a merge. Use : interactive rebase.");
        }
        grand.first().cloned()
    } else {
        mine.first().cloned()
    };
    let range = base
        .as_ref()
        .map_or_else(|| "HEAD".to_owned(), |b| format!("{b}..HEAD"));
    if !repo.text(&["rev-list", "--merges", &range])?.is_empty() {
        return fail("Merges follow this commit. Use : interactive rebase to keep them.");
    }
    Ok(base)
}

/// One step back or forward through what changed HEAD.
struct Step {
    args: Vec<String>,
    reflog: String,
    effect: String,
}

impl Step {
    fn find(repo: &Checkout, redo: bool) -> Result<Self> {
        let raw = repo.text(&[
            "reflog",
            "--max-count=500",
            "--format=%H%x00%gs",
            "HEAD",
            "--",
        ])?;
        let entries: Vec<(&str, &str)> = raw
            .lines()
            .filter_map(|line| line.split_once('\0'))
            .collect();
        let mut pending: i64 = 0;
        for (i, (_, subject)) in entries.iter().enumerate() {
            let before = entries.get(i + 1).map(|(oid, _)| *oid);
            if subject.starts_with(UNDO) {
                if redo && pending == 0 {
                    let before = before.ok_or(Failed::Format("reflog"))?;
                    // An undone switch names where it came from.
                    let back = subject
                        .split_once("moving from ")
                        .and_then(|(_, rest)| rest.split_once(" to "))
                        .map(|(from, _)| from);
                    return Ok(Self::to(repo, REDO, back, before, subject));
                }
                pending += 1;
            } else if subject.starts_with(REDO) {
                pending -= 1;
            } else if redo {
                break;
            } else if pending <= 0 {
                let before = before.ok_or_else(|| {
                    Failed::Message(
                        "Nothing to undo: this is the oldest entry in the reflog.".into(),
                    )
                })?;
                let back = subject
                    .strip_prefix("checkout: moving from ")
                    .and_then(|rest| rest.split_once(" to "))
                    .map(|(from, _)| from);
                return Ok(Self::to(repo, UNDO, back, before, subject));
            } else {
                pending -= 1;
            }
        }
        if redo {
            fail("Nothing to redo. Redo follows an undo.")
        } else {
            fail("Nothing to undo in the reflog.")
        }
    }

    /// Back to a branch by name when the step was a switch, else moves the
    /// branch with `reset --keep`, which refuses to overwrite local edits.
    fn to(repo: &Checkout, mark: &str, branch: Option<&str>, oid: &str, subject: &str) -> Self {
        let verb = if mark == UNDO { "Undo" } else { "Redo" };
        let effect = format!("{verb}: {}", label(subject));
        let here = repo
            .text(&["symbolic-ref", "--short", "-q", "HEAD"])
            .unwrap_or_default();
        match branch {
            Some(name)
                if repo
                    .read(&["rev-parse", "--verify", "-q", &format!("refs/heads/{name}")])
                    .is_ok() =>
            {
                Self {
                    args: vec!["switch".into(), name.into()],
                    reflog: format!("{mark}: checkout: moving from {here} to {name}"),
                    effect,
                }
            }
            Some(_) => Self {
                args: vec!["switch".into(), "--detach".into(), oid.into()],
                reflog: format!("{mark}: checkout: moving from {here} to {}", short(oid)),
                effect,
            },
            None => Self {
                args: vec!["reset".into(), "--keep".into(), oid.into()],
                reflog: mark.into(),
                effect,
            },
        }
    }
}

/// `leaf git __todo FILE`: Git's sequence editor for a one-commit rebase.
/// `LEAF_GIT_TODO` holds the verb and the commit, such as `drop 1a2b…`.
pub fn edit_todo(path: &std::path::Path) -> std::result::Result<(), String> {
    let order = std::env::var("LEAF_GIT_TODO").map_err(|_| "LEAF_GIT_TODO isn't set")?;
    let (verb, oids) = order
        .split_once(' ')
        .ok_or("LEAF_GIT_TODO needs a verb and a commit")?;
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    for oid in oids.split(',') {
        let at = lines
            .iter()
            .position(|line| {
                let mut words = line.split_whitespace();
                matches!(words.next(), Some("pick" | "p"))
                    && words
                        .next()
                        .is_some_and(|id| id.len() >= 4 && oid.starts_with(id))
            })
            .ok_or("The commit isn't in the rebase plan")?;
        let rest = lines[at].split_once(' ').map_or("", |(_, r)| r).to_owned();
        match verb {
            "up" if at + 1 < lines.len() => lines.swap(at, at + 1),
            "down" if at > 0 => lines.swap(at, at - 1),
            "reword" | "squash" | "fixup" | "drop" | "edit" => lines[at] = format!("{verb} {rest}"),
            _ => return Err(format!("Can't {verb} here")),
        }
    }
    std::fs::write(path, lines.join("\n") + "\n").map_err(|e| e.to_string())
}

/// `leaf git __message FILE`: Git's editor for a reworded commit.
pub fn write_message(path: &std::path::Path) -> std::result::Result<(), String> {
    let message = std::env::var("LEAF_GIT_MESSAGE").map_err(|_| "LEAF_GIT_MESSAGE isn't set")?;
    std::fs::write(path, message + "\n").map_err(|e| e.to_string())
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
            path: None,
            tree: false,
            want: None,
            rev: None,
            compare: None,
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
    fn a_refused_local_action_shows_gits_words_first_without_the_password_advice() {
        let f = Fixture::new();
        f.base("one\n");
        f.git(&["branch", "a-topic"]);
        let error = prepare(&f, Action::RenameBranch, Tab::Branches, "main")
            .execute(&f.repo, true)
            .unwrap_err();
        let Failed::Refused { said, advice } = &error else {
            panic!("expected Git's refusal, got {error}");
        };
        assert!(said.contains("already exists"), "{said}");
        assert!(error.to_string().starts_with(said.as_str()));
        assert!(!advice.contains("password"), "{advice}");
        assert!(!advice.contains("worktree"), "{advice}");
    }

    #[test]
    fn a_refused_push_keeps_the_password_advice() {
        let f = Fixture::new();
        f.base("one\n");
        let missing = f.repo.root.join("no-such-remote");
        f.git(&["remote", "add", "origin", missing.to_str().unwrap()]);
        let error = prepare(&f, Action::Push, Tab::Changes, "")
            .execute(&f.repo, true)
            .unwrap_err();
        let Failed::Refused { advice, .. } = &error else {
            panic!("expected Git's refusal, got {error}");
        };
        assert!(advice.contains("password or passphrase"), "{advice}");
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
        prepare(&f, Action::UndoCommit, Tab::Changes, "")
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

    const CONFLICTS: &str = "a\n<<<<<<< HEAD\nours 1\n=======\ntheirs 1\n>>>>>>> topic\nb\n<<<<<<< HEAD\nours 2\n||||||| base\nold 2\n=======\ntheirs 2\n>>>>>>> topic\n";

    #[test]
    fn keeping_a_side_rewrites_only_the_block_under_the_line() {
        let once = keep(CONFLICTS, Keep::Theirs, Some(9)).unwrap();
        assert_eq!(
            once,
            "a\n<<<<<<< HEAD\nours 1\n=======\ntheirs 1\n>>>>>>> topic\nb\ntheirs 2\n"
        );
        assert!(has_markers(&once));
        let both = keep(&once, Keep::Both, None).unwrap();
        assert_eq!(both, "a\nours 1\ntheirs 1\nb\ntheirs 2\n");
        assert!(!has_markers(&both));
        assert_eq!(keep(CONFLICTS, Keep::Ours, Some(7)), None);
    }

    #[test]
    fn uncommit_moves_one_hunk_of_an_older_commit_into_the_staged_changes() {
        let f = Fixture::new();
        let lines: Vec<String> = (1..=12).map(|n| format!("line {n}\n")).collect();
        f.base(&lines.concat());
        let mut edited = lines.clone();
        edited[1] = "two\n".into();
        edited[10] = "eleven\n".into();
        f.file("file", &edited.concat());
        f.git(&["commit", "-qam", "Edit"]);
        let edit = f.git(&["rev-parse", "HEAD"]);
        f.file("later", "x\n");
        f.git(&["add", "later"]);
        f.git(&["commit", "-qm", "Later"]);
        let raw = f.git(&["show", "--format=", &edit]) + "\n";
        let diff = crate::diff::Diff::parse(raw);
        let text = diff.file_patch(0).unwrap();
        let patch = crate::gitpatch::partial(text, &crate::gitpatch::Unit::Hunk(0), true).unwrap();
        let basis = f.repo.status().unwrap().basis;
        uncommit(&f.repo, &basis, &edit, &patch).unwrap();
        assert_eq!(f.git(&["log", "--format=%s"]), "Later\nEdit\nBase");
        let kept = f.git(&["show", "--format=", "HEAD~1"]);
        assert!(kept.contains("+eleven") && !kept.contains("+two"), "{kept}");
        let staged = f.git(&["diff", "--cached"]);
        assert!(
            staged.contains("+two") && !staged.contains("eleven"),
            "{staged}"
        );
        assert_eq!(
            std::fs::read_to_string(f.repo.root.join("file")).unwrap(),
            edited.concat()
        );
    }

    #[test]
    fn a_range_drops_every_commit_in_it() {
        let f = Fixture::new();
        f.base("a\n");
        for name in ["one", "two", "three"] {
            f.file(name, "x\n");
            f.git(&["add", name]);
            f.git(&["commit", "-qm", name]);
        }
        let two = f.git(&["rev-parse", "HEAD~1"]);
        let three = f.git(&["rev-parse", "HEAD"]);
        let status = f.repo.status().unwrap();
        let plan = Plan::prepare(
            &f.repo,
            &status,
            Action::DropCommit,
            None,
            &format!("{three} {two}"),
        )
        .unwrap();
        assert!(plan.effect.contains("Remove 2 commits"), "{}", plan.effect);
        assert!(
            plan.env
                .iter()
                .any(|(k, v)| k == "LEAF_GIT_TODO" && v == &format!("drop {three},{two}"))
        );
    }

    #[test]
    fn the_todo_editor_rewrites_or_moves_the_one_commit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("todo");
        std::fs::write(&path, "pick 1111111 one\npick 2222222 two\n# help\n").unwrap();
        // SAFETY: the variable is read only by edit_todo, on this thread.
        unsafe { std::env::set_var("LEAF_GIT_TODO", "drop 2222222abcdef") };
        edit_todo(&path).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "pick 1111111 one\ndrop 2222222 two\n# help\n"
        );
        unsafe { std::env::set_var("LEAF_GIT_TODO", "up 1111111abcdef") };
        edit_todo(&path).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "drop 2222222 two\npick 1111111 one\n# help\n"
        );
    }
}
