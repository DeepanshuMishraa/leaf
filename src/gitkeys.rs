//! The Git workspace's actions. The defaults follow lazygit where the verbs
//! match (space stages, `c` commits, `P` pushes), so its users keep their
//! hands. A key can do one thing in history and another in changes: the
//! workspace runs the first action in this table that fits the selection,
//! so the actions tied to one kind of item come before the general ones.
//! Commands without a default shortcut are in the action list (`:`) and
//! can be bound in [keys.git].

use crate::keymap::{Action, actions};

actions! {
    pub enum GitAction in "git", "Git workspace (leaf git)" {
        // A selected commit in history or the reflog. `v` in the list
        // selects a range, which squash, fixup, drop and copy act on.
        Checkout = "checkout_commit" ["space"] "check out the selected commit, detached",
        Reword = "reword" ["r"] "change the selected commit's message",
        Squash = "squash" ["s"] "squash the selected commit into the one before it",
        FixupCommit = "fixup_commit" ["f"] "fold the selected commit into the one before it, dropping its message",
        DropCommit = "drop_commit" ["d"] "remove the selected commit from the branch",
        MoveUp = "move_up" ["K"] "move the selected commit up, after its child",
        MoveDown = "move_down" ["J"] "move the selected commit down, before its parent",
        EditCommit = "edit_commit" ["e"] "stop a rebase at the selected commit to change it",
        ResetTo = "reset" ["X"] "reset the branch to the selected commit, keeping changes unstaged",
        ResetSoft = "reset_soft" [] "reset the branch to the selected commit, keeping changes staged",
        ResetHard = "reset_hard" [] "reset the branch and the working files to the selected commit",
        BranchFrom = "branch_from" ["n"] "create and switch to a branch at the selected commit",
        Tag = "tag" ["T"] "tag the selected commit",
        CopySha = "copy_sha" ["y"] "copy the selected commit's ID",
        AmendInto = "amend_into" ["A"] "put the staged changes into the selected commit",
        Uncommit = "uncommit" ["u"] "move the hunk or lines under the cursor out of this commit, into the staged changes",
        CopyCommits = "copy_commits" ["C"] "copy the selected commits, to paste on another branch",
        PasteCommits = "paste_commits" ["V"] "cherry-pick the copied commits onto the current branch",
        Compare = "compare" ["="] "mark this commit, branch or tag, then select another to see what changed between them",
        BisectBad = "bisect_bad" [] "bisect: the selected commit has the bug, starting a bisect if needed",
        BisectGood = "bisect_good" [] "bisect: the selected commit doesn't have the bug",
        BisectSkip = "bisect_skip" [] "bisect: the selected commit can't be tested",
        BisectReset = "bisect_reset" [] "stop bisecting and return to where you started",
        // A selected branch, tag or remote.
        Switch = "switch" ["space"] "switch to the selected branch",
        DeleteBranch = "delete_branch" ["d"] "delete the selected branch",
        ForceDelete = "force_delete_branch" ["D"] "delete the selected branch even if it isn't merged",
        RenameBranch = "rename_branch" ["r"] "rename the selected branch",
        Upstream = "upstream" ["u"] "track the selected remote branch, or its namesake on the remote",
        BranchLog = "branch_log" ["L"] "show the selected branch's commits, to copy or compare them",
        DeleteTag = "delete_tag" ["d"] "delete the selected tag",
        PushTag = "push_tag" ["P"] "push the selected tag",
        RemoveRemote = "remove_remote" ["d"] "remove the selected remote",
        AddRemote = "add_remote" [] "add a remote",
        // A selected worktree or submodule.
        RemoveTree = "remove_worktree" ["d"] "remove the selected worktree; its branch stays",
        UpdateSubmodule = "update_submodule" ["u"] "check out the commit the selected submodule should be at",
        // A selected stash.
        Apply = "apply_stash" ["space"] "apply the selected stash",
        Pop = "pop_stash" ["p"] "apply the selected stash and delete it",
        Drop = "drop_stash" ["d"] "delete the selected stash",
        // A conflicted file.
        Ours = "ours" ["o"] "keep our side of the conflict under the cursor, or of the whole file",
        Theirs = "theirs" ["t"] "keep their side of the conflict under the cursor, or of the whole file",
        Both = "both" ["+"] "keep both sides of the conflict under the cursor",
        // Everywhere.
        QuitNow = "quit_now" ["ctrl+c"] "quit now",
        Quit = "quit" ["q"] "quit the workspace",
        Escape = "escape" ["esc"] "cancel, return to the list or show changes",
        Help = "help" ["?"] "show keys and actions",
        Actions = "actions" [":"] "find a Git action",
        Refresh = "refresh" ["r"] "refresh the selected worktree",
        Changes = "changes" ["1"] "show changes and the next commit",
        History = "history" ["2"] "browse commit history",
        Branches = "branches" ["3"] "browse branches, tags and remotes",
        Trees = "worktrees" ["4"] "inspect worktrees and agent handoffs",
        Stashes = "stashes" ["5"] "browse stashes",
        Groups = "groups" ["6"] "inspect proposed commits and leftovers",
        Reflog = "reflog" ["7"] "browse every place HEAD has been",
        Since = "since" ["R"] "show changes since review",
        Checkpoint = "checkpoint" ["B"] "remember the current worktree for comparison",
        ToggleFocus = "focus" ["tab", "backtab"] "switch between list and patch",
        Open = "open" ["enter"] "inspect, open a worktree or jump to the live hunk",
        Down = "down" ["j", "down"] "next item or line",
        Up = "up" ["k", "up"] "previous item or line",
        First = "first" ["g", "home"] "first item or line",
        Last = "last" ["G", "end"] "last item or line",
        PageDown = "page_down" ["pagedown", "ctrl+f"] "one screen down",
        PageUp = "page_up" ["pageup", "ctrl+b"] "one screen up",
        HalfDown = "half_down" ["ctrl+d"] "half a screen down",
        HalfUp = "half_up" ["ctrl+u"] "half a screen up",
        Next = "next" ["]"] "next file or item",
        Previous = "previous" ["["] "previous file or item",
        NextHunk = "next_hunk" ["}"] "next hunk",
        PreviousHunk = "previous_hunk" ["{"] "previous hunk",
        PanLeft = "pan_left" ["left", "h"] "scroll left",
        PanRight = "pan_right" ["right", "l"] "scroll right",
        Search = "search" ["/"] "find a file, branch or commit, by name, ID or author",
        Layout = "layout" ["i"] "split or inline diff",
        Wrap = "wrap" ["W"] "wrap long lines",
        Tree = "tree" ["`"] "show changed files as a folder tree or a flat list",
        Select = "select" ["v", "V"] "select a range of commits in the list, or lines in the patch",
        Edit = "edit" ["e"] "edit the working file at this line",
        Viewed = "viewed" ["w"] "mark this version viewed",
        Stage = "stage" ["space", "s"] "stage or unstage a file, folder, hunk or selected lines",
        StageAll = "stage_all" ["a"] "stage everything, or unstage everything when all is staged",
        Discard = "discard" ["d"] "discard working edits in a file, folder, hunk or selected lines",
        Ignore = "ignore" ["I"] "add the selected untracked path to .gitignore",
        FileLog = "file_history" ["L"] "show the commits that changed the selected file",
        Blame = "blame" ["b"] "show who last changed each line of the selected file",
        Commit = "commit" ["c", "ctrl+k"] "write a message and commit the staged changes",
        Amend = "amend" ["A"] "amend the last commit",
        Undo = "undo" ["z"] "undo the last change to HEAD: a commit, reset, rebase or switch",
        Redo = "redo" ["ctrl+z"] "redo what undo took back",
        UndoCommit = "undo_commit" [] "undo the last commit, keep its changes staged",
        Comment = "comment" ["m"] "write a review comment",
        Comments = "comments" ["M"] "inspect draft comments",
        Ask = "ask" ["@"] "ask an agent about the selection",
        Send = "send" ["S"] "review and send feedback to the agent",
        NewBranch = "new_branch" ["n"] "create and switch to a new branch",
        NewTree = "new_worktree" [] "create a worktree on a new branch",
        Stash = "stash" ["Z"] "stash tracked and untracked changes",
        StashStaged = "stash_staged" [] "stash only the staged changes",
        StashFile = "stash_file" [] "stash the selected file only",
        Fetch = "fetch" ["f"] "fetch from the configured remote",
        Pull = "pull" ["p"] "pull by fast-forward only",
        PullRebase = "pull_rebase" [] "pull and rebase local commits",
        Push = "push" ["P"] "push the branch without force",
        ForcePush = "force_push" ["F"] "push the branch with --force-with-lease",
        PullRequests = "pull_requests" ["o"] "open pull requests and checks",
        Merge = "merge" [] "merge the selected branch",
        Pick = "cherry_pick" [] "cherry-pick the selected commit",
        Revert = "revert" [] "revert the selected commit",
        Rebase = "rebase" [] "rebase onto the selected branch",
        Interactive = "interactive_rebase" [] "rebase in Git's editor from the selected commit",
        Fixup = "fixup" [] "make a fixup commit from the index for the selected commit",
        ConflictSide = "conflict_side" ["x"] "cycle through the conflict result, base, ours and theirs",
        Resolve = "resolve" [] "mark the displayed conflict result resolved",
        Continue = "continue" [] "continue the current operation",
        Abort = "abort" [] "abort the current operation",
        Suggest = "suggest" [] "ask an agent to group changes into commits",
        ClearComments = "clear_comments" [] "discard the draft review in this worktree",
        Copy = "copy_review" [] "copy review feedback to the clipboard",
    }
}

impl GitAction {
    pub fn description(self) -> &'static str {
        Self::TABLE
            .iter()
            .zip(Self::ABOUT)
            .find_map(|((_, action, _), about)| (*action == self).then_some(*about))
            .unwrap_or("")
    }
}
