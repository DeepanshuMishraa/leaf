# Diffs

```sh
leaf diff                  # working tree against HEAD, including untracked files
leaf diff --staged
leaf diff --branch         # working tree, including untracked files, against the merge base
leaf diff --base <ref>     # the same, against another base branch
leaf diff main...HEAD      # a range, in Git
leaf diff changes.patch
leaf diff https://github.com/owner/repo/pull/12
```

`leaf diff` and `leaf review` work in Git, Jujutsu (`jj`) and Sapling (`sl`) checkouts. Working and branch diffs include untracked files. In Sapling, files deleted outside `sl` are read from `sl status` too. Jujutsu and Sapling have no staging area, so `--staged` needs Git.

To compare a branch, use `--branch` or `--base <ref>`. They work in all three. Leaf passes a range to the checkout's own tool as written, so use that tool's syntax: `main...HEAD` in Git, or `main..@` in Jujutsu.

Side-by-side by default; `i` switches to one column. `{` and `}` jump to the previous and next hunk, and `[` and `]` move between files. `c` comments on a line or range, `ctrl+enter` sends it to your agent, `ctrl+g` posts it to GitHub. GitLab merge requests work too (via `glab` or `GITLAB_TOKEN`; for a self-hosted GitLab the token also needs `GITLAB_HOST`). `leaf comments --json` exports saved comments.

Set `ribbons = true` under `[diff]` to join the two sides of each change with a curved band in `leaf diff`, `leaf review` and a pull request's Code tab. The line numbers move to the middle, next to the bands. Blue marks changed lines, green marks added lines and gray marks removed lines.

With ribbons, each side keeps its own lines together. The shorter side of a change gets no blank rows, so a line can sit a few rows higher on one side than on the other, and the band shows where it belongs. The two sides are level again at each file and hunk heading, at the unchanged lines that end a hunk, and after a change that leaves them more than eight rows apart. A click or a drag takes the line its own side shows on that row.

Ribbons need a terminal that draws Kitty graphics and at least 96 columns for the diff. Narrower views, tmux, inline diffs and the patch in `leaf git` keep the regular look.

Press `/`, type text and press `enter` to search added, removed and context lines across all files, including folded ones. Search ignores case. Every match is highlighted. The current one is underlined and the footer shows its position, such as `2/5`. `n` and `N` jump to the next and previous match. `esc` clears the search and restores `n` and `N` to moving between files. With the outline open, `/` filters its entries instead.

Press `e` on a line in a local diff to open it in your editor. In Rex, Herdr and tmux, the editor opens to the right of Leaf in the same tab. The diff updates as you save. Quitting the editor closes its pane. In a plain terminal, the editor takes over until you quit it.

Leaf uses `$EDITOR`, then `$VISUAL`. If neither is set, Leaf looks for `vi`, then `nvim` (Notepad on Windows). If the editor is missing, Leaf shows an error and keeps the diff open. Try `EDITOR=nvim leaf diff` or `EDITOR="code --wait" leaf diff`. To bind the action to `x` instead of `e`, set `edit = "x"` under `[keys.diff]` in `config.toml`.

Leaf opens the working file at the new line number, even for staged changes and revision ranges. On a removed line, it uses the replacement or a nearby surviving line in the same hunk. An empty file opens at line one. Editing is unavailable for deleted files, patch files and remote reviews.

`W` toggles code line wrapping in both layouts, including in a pull request's Code tab. With wrapping off, `H` and `L` scroll sideways.

Press `r` to reload a diff, or rebind it with `[keys.diff] reload`. Leaf also checks for local changes about once a second. Set `[diff] auto_refresh = false` to refresh by key only. Automatic refresh waits while you're typing a comment or selecting lines. If a file with saved line comments changes, Leaf keeps the reviewed snapshot until you clear those comments.
