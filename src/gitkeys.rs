//! The Git workspace's actions. The defaults follow lazygit where the verbs
//! match (space stages, `c` commits, `P` pushes), so its users keep their
//! hands. Commands without a default shortcut are in the action list (`:`)
//! and can be bound in [keys.git].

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
        Search = "search" ["/"] "find a file, branch or commit",
        Layout = "layout" ["i"] "split or inline diff",
        Wrap = "wrap" ["W"] "wrap long lines",
        Select = "select" ["V", "v"] "select patch lines",
        Edit = "edit" ["e"] "edit the working file at this line",
        Viewed = "viewed" ["w"] "mark this version viewed",
        Stage = "stage" ["space", "s"] "stage or unstage a file, hunk or selected lines",
        StageAll = "stage_all" ["a"] "stage everything, or unstage everything when all is staged",
        Discard = "discard" ["d"] "discard working edits in a file, hunk or selected lines",
        Commit = "commit" ["c", "ctrl+k"] "write a message and commit the staged changes",
        Amend = "amend" ["A"] "amend the last commit",
        Undo = "undo_commit" ["u"] "undo the last commit, keep its changes staged",
        Comment = "comment" ["m"] "write a review comment",
        Comments = "comments" ["M"] "inspect draft comments",
        Ask = "ask" ["@"] "ask an agent about the selection",
        Send = "send" ["S"] "review and send feedback to the agent",
        Switch = "switch" [] "switch to the selected local branch",
        NewBranch = "new_branch" ["n"] "create and switch to a new branch",
        NewTree = "new_worktree" [] "create a worktree on a new branch",
        Stash = "stash" ["z"] "stash tracked and untracked changes",
        Apply = "apply_stash" [] "apply the selected stash",
        Pop = "pop_stash" [] "pop the selected stash",
        Drop = "drop_stash" [] "delete the selected stash",
        Fetch = "fetch" ["f"] "fetch from the configured remote",
        Pull = "pull" ["p"] "pull by fast-forward only",
        PullRebase = "pull_rebase" [] "pull and rebase local commits",
        Push = "push" ["P"] "push the branch without force",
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
