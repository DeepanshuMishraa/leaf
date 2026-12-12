//! The Git workspace's actions. Commands without a default shortcut are
//! available in the searchable action list and can be bound in [keys.git].

use crate::keymap::{Action, actions};

actions! {
    pub enum GitAction in "git", "Git workspace (leaf git)" {
        QuitNow = "quit_now" ["ctrl+c"] "quit now",
        Quit = "quit" ["q"] "quit the workspace",
        Escape = "escape" ["esc"] "cancel, return to the list or show changes",
        Help = "help" ["?"] "show keys and actions",
        Actions = "actions" [":"] "find a Git action",
        Refresh = "refresh" ["r"] "refresh the selected worktree",
        Changes = "changes" ["1"] "show changes and the next commit",
        History = "history" ["2"] "browse commit history",
        Branches = "branches" ["3"] "browse branches",
        Trees = "worktrees" ["4"] "inspect worktrees and agent handoffs",
        Stashes = "stashes" ["5"] "browse stashes",
        Groups = "groups" ["6"] "inspect proposed commits and leftovers",
        Since = "since" ["R"] "show changes since review",
        Checkpoint = "checkpoint" ["B"] "remember the current worktree for comparison",
        ToggleFocus = "focus" ["tab", "backtab"] "switch between list and patch",
        Open = "open" ["enter"] "inspect, open a worktree or jump to the live hunk",
        Down = "down" ["j", "down"] "next item or line",
        Up = "up" ["k", "up"] "previous item or line",
        First = "first" ["g", "home"] "first item or line",
        Last = "last" ["G", "end"] "last item or line",
        PageDown = "page_down" ["pagedown"] "one screen down",
        PageUp = "page_up" ["pageup", "b"] "one screen up",
        HalfDown = "half_down" ["ctrl+d"] "half a screen down",
        HalfUp = "half_up" ["ctrl+u"] "half a screen up",
        Next = "next" ["]"] "next file or item",
        Previous = "previous" ["["] "previous file or item",
        NextHunk = "next_hunk" ["}"] "next hunk",
        PreviousHunk = "previous_hunk" ["{"] "previous hunk",
        PanLeft = "pan_left" ["left", "h"] "scroll left",
        PanRight = "pan_right" ["right", "l"] "scroll right",
        Search = "search" ["/"] "find a file, branch or commit",
        Layout = "layout" ["i"] "split or inline diff",
        Wrap = "wrap" ["W"] "wrap long lines",
        Select = "select" ["V", "v"] "select patch lines",
        Edit = "edit" ["e"] "edit the working file at this line",
        Viewed = "viewed" ["w"] "mark this version viewed",
        Comment = "comment" ["c"] "write a review comment",
        Comments = "comments" ["m"] "inspect draft comments",
        Ask = "ask" ["@", "ctrl+enter"] "ask an agent about the selection",
        Send = "send" ["S"] "review and send feedback to the agent",
        Stage = "stage" ["s"] "stage or unstage a file, hunk or selected lines",
        Space = "space" ["space"] "stage a file or page down in a patch",
        Commit = "commit" ["ctrl+k"] "preview and commit staged changes",
        Amend = "amend" ["A"] "amend the last commit",
        Undo = "undo_commit" [] "undo my last commit, keep the changes staged",
        Switch = "switch" [] "switch to the selected local branch",
        NewBranch = "new_branch" ["N"] "create and switch to a new branch",
        NewTree = "new_worktree" [] "create a worktree on a new branch",
        Stash = "stash" ["z"] "stash tracked and untracked changes",
        Apply = "apply_stash" [] "apply the selected stash",
        Pop = "pop_stash" [] "pop the selected stash",
        Drop = "drop_stash" [] "delete the selected stash",
        Fetch = "fetch" ["f"] "fetch from the configured remote",
        Pull = "pull" ["p"] "pull by fast-forward only",
        PullRebase = "pull_rebase" [] "pull and rebase local commits",
        Push = "push" ["P"] "preview the push destination",
        PullRequests = "pull_requests" ["o"] "open pull requests and checks",
        Merge = "merge" [] "merge the selected branch",
        Pick = "cherry_pick" [] "cherry-pick the selected commit",
        Revert = "revert" [] "revert the selected commit",
        Rebase = "rebase" [] "rebase onto the selected branch",
        Interactive = "interactive_rebase" [] "reorder, squash, fix up or split commits",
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
