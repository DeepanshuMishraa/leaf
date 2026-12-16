# Git workspace

Run `leaf git` in a Git checkout or `leaf git path/to/worktree`. In Rex, choose **Leaf: Git Workspace**. Run `leaf git status` for a text list.

The workspace is laid out like a desktop Git client. A toolbar names the repository and branch, with **Fetch**, **Pull** and **Push** buttons. A sidebar lists Changes, History, Branches, Worktrees and Stashes with their counts; click one or press `1` to `5`. The open list sits beside the patch, and the footer shows the keys for what is selected, with `?` for every action. It uses the terminal's own colors and background, and commits show their author's initial in a color of its own.

Changes lists working edits under **unstaged** and **untracked**, and what the next commit holds under **staged**. A file can appear in both. The card at the bottom shows your commit draft and a button for what `c` would commit. The keys follow lazygit where the verbs match.

| Key | Action |
| --- | --- |
| `j` / `k`, `enter`, `tab` | Move, review the patch, switch between list and patch |
| `space` | Stage or unstage the file or folder in the list, or the hunk under the cursor in the patch |
| `v`, then `j` / `k` and `space` | Stage or unstage selected lines of a modified text file |
| `a` | Stage everything, or unstage everything when all of it is staged |
| `d` | Discard working edits to the file, folder, hunk or selected lines. Leaf asks first. Staged changes stay. |
| `` ` ``, `I` | Show changes as a folder tree, add an untracked path to `.gitignore` |
| `c` | Write a message and press `enter` to commit. The screen lists what's staged and what's left out, beside the full staged patch. `esc` keeps the draft. |
| `A` | Amend the last commit |
| `z`, `ctrl+z` | Undo the last change to HEAD (a commit, reset, rebase or branch switch), redo it |
| `f`, `p`, `P`, `F` | Fetch, pull by fast-forward, push, push with `--force-with-lease` |
| `n`, `Z` | New branch, stash |
| `L`, `b` | History of the selected file, blame it. In blame, `enter` shows the commit. |
| `[` / `]`, `{` / `}` | Move between files or hunks |
| `e`, `i`, `W` | Open the editor, switch inline and split views, toggle wrapping |
| `1` to `7` | Changes, history, branches, worktrees, stashes, proposed commits and the reflog |
| `o` | Open `leaf pr` for the selected checkout |
| `/`, `:`, `?` | Find an item, list actions, see keys. The list starts with what fits the selection. |
| `\` | Hide or show the sidebar. Rebind it as `sidebar` under `[keys.git]`. |

A key acts on what is selected, so some keys mean more in other lists:

| Selected | Keys |
| --- | --- |
| A commit in history | `r` reword, `s` squash into the commit before, `f` fixup, `d` drop, `K` / `J` move up or down, `e` stop a rebase there, `A` put the staged changes into it, `space` check out, `n` branch from it, `T` tag, `X` reset to it, `y` copy its ID, `=` compare |
| Commits selected with `v` | `s` squash into the oldest, `f` the same keeping only its message, `d` drop them all, `C` copy them |
| A commit's patch | `u` moves the hunk, or the lines selected with `v`, out of the commit and into the staged changes |
| A reflog entry | `space` check out, `X` reset to it, `n` branch from it, `y` copy its ID |
| A branch | `space` switch, `d` delete, `D` force delete, `r` rename, `u` track a remote branch, `L` its commits, `=` compare |
| A worktree or submodule | `enter` open it, `d` remove the worktree, `u` check out the submodule's recorded commit |
| A tag or remote | `space` check out, `P` push, `d` delete |
| A stash | `space` apply, `p` pop, `d` drop |
| A conflict | `o` ours, `t` theirs, `+` both. From the patch they keep one block, from the list the whole file. A file left with no markers is staged. |

Rebases run without an editor: Leaf edits Git's plan and message itself and stashes your changes around it. Press `z` to take one back.

To move lines from one commit to another, open the first commit's patch, press `u` on the hunk or the selected lines, then select the other commit and press `A`. To copy commits to another branch, select them in History (or in a branch's commits, from `L` in Branches), press `C`, switch branch, and press `V` in History. To compare two commits, branches or tags, press `=` on one and select the other. A line under the header says when one of these is under way, and `esc` ends it. Find `bisect bad` under `:` on a commit with the bug to start a bisect, then `bisect good` or `bisect bad` on the commits Git checks out. Reset soft and hard, stash only the staged changes or one file, add a remote, merge, cherry-pick and revert are under `:`. Every key can be changed under `[keys.git]` in `config.toml`. Run `leaf config keys` for the names.

Fetch, pull, push and branch changes run in the background with a spinner in the footer. When Git needs a password or an SSH passphrase, Leaf runs the command again in the terminal so Git can ask. Leaf asks before anything that rewrites published history, drops work or deletes a branch, tag or remote. It hands the terminal to Git for an interactive rebase and for commits signed with GnuPG.

In Worktrees, `enter` changes which checkout Leaf inspects. It leaves your original branch in place. For a conflict, `x` cycles through the working result, base, ours and theirs. Find `continue` and `abort` under `:`. Leaf runs Git with your hooks and signing settings. The workspace checks Git's status every 1.6 seconds and reloads only when something changed. Turn this off with `auto_refresh = false` under `[diff]`.

## Review another revision

Press `m` to comment on a file or selection, `M` to read notes, `@` to ask a question and `S` to review the destination and send feedback. Sending a review records a checkpoint. Press `B` for a checkpoint without an agent. `R` shows what changed since the checkpoint, including full reversions. `enter` returns to the live change when one exists. Staging alone doesn't count as a revision. Checkpoints and drafts live in memory for the current session. A branch or HEAD change requires a fresh review.

Agents can run `leaf git handoff "Retry fix" --checks "cargo test passed"` in the target worktree. Add `--reply-to PANE` to suggest a return pane, and `--message "fix(retry): Stop after three tries"` to suggest a commit message. Leaf shows the task above the list, labels the checks as reported, and fills an empty commit draft with the message. Use `:` and search for `suggest` to request a commit proposal. The agent reads `leaf git status --json`, inspects `git diff` and pipes JSON into `leaf git propose`.

```json
{"groups":[{"message":"Limit retries","hunks":["ID from status"]}]}
```

IDs cover unambiguous hunks in modified, unstaged text files. Leaf scans up to 256 such files and 32 MiB of patches. Press `6` to inspect proposals and unassigned changes. Press `space` and confirm to stage one group. Previous staging stays in place. Handoff metadata and proposals are saved under Leaf's data directory for this worktree and branch. No agent or account is needed to use Git locally.
