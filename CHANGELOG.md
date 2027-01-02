# Changelog

## Unreleased

- `leaf sim open` can show the same simulator or Android device in multiple panes at once (except the foldable iPhone Duo). A simulator Leaf started stays running until the last pane viewing it closes, and another open pane takes over the control socket if the first pane closes.
- Closing an Android emulator pane stops the emulator only if `leaf sim open` started it. An emulator that was already running (for example, started headless with `emulator -no-window`) stays running when you close the pane, matching iOS.
- `leaf sim open` runs in any macOS terminal with Kitty graphics, such as Ghostty, kitty or WezTerm, outside tmux, without requiring Rex. Press `ctrl+q` or `ctrl+c` to close the simulator when the terminal keeps `cmd+w` and `cmd+q` for itself. `leaf sim open --overlay` still uses Rex for its floating window.
- `leaf rex install` adds Leaf blocks on Rex servers with external plugin support. Open a reader, workspace, review or picker from the palette, a shell or `rex block new`. Rex can resize and restore the view and send reading commands without typing into the pane. Older servers keep using terminal panes (#240).

## 0.22.4

- `leaf pr` draws Mermaid diagrams from fenced `mermaid` blocks in the Summary, Timeline and Comments tabs, as `leaf open` and `leaf plan` do. They show where a picture would, so a comment in the Timeline shows its diagrams once `e` shows it whole. A block Mermaid can't draw, or a terminal that can't draw pictures, keeps it as source (#239).
- The diff viewer's comment box takes the same keys as its note box. `ctrl+a` and `ctrl+e` go to the start and end of the line, `alt+backspace` and `ctrl+backspace` delete a word, and `up` and `down` follow wrapped rows. Accents typed as separate characters and joined emoji show whole (#238).
- With `[diff] ribbons` on, each side of a split diff keeps its own lines together. The shorter side of a change gets no blank rows, and the band joins its lines to where they belong on the other side. The two sides are level again at each heading, at the end of a hunk, and after a change that leaves them more than eight rows apart (#237).
- With word wrap on, moving in a diff's outline brings that file's name to the top of the diff, as it does without wrap. Wrapped lines above the file left it lower on the screen (#237).
- Set `ribbons = true` under `[diff]` to join the two sides of each change in a split diff with a curved band, with the line numbers in the middle. It needs a terminal that draws Kitty graphics and at least 96 columns. Inline diffs and the patch in `leaf git` look the same as before (#236).
- `leaf diff --unstaged` and `leaf review --unstaged` show edits you haven't staged in Git and any untracked files. The short form is `-u` (#235).
- `leaf diff`, `leaf review` and a pull request's Code tab jump to the next and previous hunk with `}` and `{` (`next_hunk` and `previous_hunk` under `[keys.diff]`), matching `leaf git` (#234).
- `[diff] scrolloff` keeps that many rows above and below the cursor in diffs, capped at half the screen so a large value keeps the cursor centered after `ctrl+d`, `ctrl+u` and hunk jumps. The default is 0 (#234).
- Rex palette commands now find `~/.local/bin/leaf` even when the session host leaves `~/.local/bin` out of `PATH` (#229).

## 0.22.3

- When a Leaf release reserves a name that an installed community extension already uses, Leaf keeps working. The built-in command takes the name, and `leaf extension list` shows the extension as `blocked`. Your other extensions still run. When you run the built-in command in a terminal, Leaf says so until you run `leaf extension remove <name>`. Before this, one such extension stopped Leaf from opening files or loading any extension (#210).
- `leaf pr` reads GitLab merge requests. In a GitLab checkout it lists the project's merge requests and the ones you wrote, were asked to review or are assigned to. `leaf pr 12`, `leaf pr 'group/project!12'` or a merge request link opens one with its summary, timeline, comments and code. It uses `glab` when it's signed in, then `GITLAB_TOKEN`, and public projects need neither. `GITLAB_HOST` names a self-hosted instance. GitLab is read-only for now (#207).
- `GITLAB_TOKEN` is used for gitlab.com and the hosts that `GITLAB_HOST` names. For a self-hosted GitLab with `gitlab` in its name, set `GITLAB_HOST` too. A sign-in stored by `glab` works as before (#207).
- `leaf diff` trusts the system's certificates when it reads from GitLab (#207).
- `leaf pr` shows pictures uploaded to private GitLab projects when you're signed in, and pictures on a GitLab whose certificate only your system trusts (#209).
- `leaf pr` no longer shows a picture as loading forever when its server stalls. Each request for a picture ends after a minute (#209).
- When `leaf pr` can't read a job's log, it tries again every few seconds. Before, a dropped connection left the error there until you pressed `R`. If GitHub or GitLab says the log is gone, `R` still tries again (#224).
- When GitLab says it got too many requests for job logs, `leaf pr` waits as long as GitLab asks before it reads from there again by itself. `R` doesn't wait (#226).
- `leaf mr` is another name for `leaf pr` (#208).
- Window titles leave out control characters from the names of documents, songs, files and other sources (#212).
- `leaf pr` plays a video, or shows its first frame, only from an `http` or `https` link. What the video refers to, such as a playlist's parts, must come over the web too (#211).
- In `leaf pr`, clicking a picture or opening a check opens only `http` and `https` links. For any other link, leaf says why it didn't open (#211).
- `leaf pr` and `leaf diff` read GitHub job logs and diffs that have color codes in them with `gh` 2.97 and later. That `gh` refuses to pass them on unless it's told to, so `leaf pr` kept saying it couldn't read a job's log yet (#222).
- When an agent runs `leaf review` and the changes can't be read, or there are none, it gets the error and exit code 1, and no pane opens. Before, leaf said the review was open, and with `--wait` that it was closed without a verdict (#214).
- After `mise upgrade`, running `leaf` updates the Rex palette even if `mise prune` removed the old version. On macOS and Linux, `leaf rex install` uses `HOME` for paths under your home directory so you can share `init.lua` across machines (#215).
- Release archives include the shell completions in `completions/`, and Homebrew installs the fish and zsh ones (#227).
- Fish completes `leaf ui`, `leaf voices`, `leaf version`, `leaf upgrade`, `leaf sponsor`, `leaf sponsors`, the `leaf browser bar` modes, and every `leaf sim open` option (#227).
- Nushell and PowerShell complete `leaf git`, `leaf sim`, `leaf design` and `leaf rex links`. Zsh, nushell and PowerShell complete `leaf ui`, the `leaf browser bar` modes, and every `leaf sim open` option (#227).
- `leaf diff --branch <path>` works in Sapling checkouts. It failed with `--root-relative not supported with patterns` (#216).
- Leaf's skills, help and docs suggest `--branch` or `--base <ref>` for comparing a branch, since they work in Git, Jujutsu and Sapling. A range such as `main...HEAD` is Git's own syntax. Before, the skills suggested it for every checkout (#216).
- `leaf pr` shows a GitLab merge request's pipeline in Checks: its jobs by stage, the jobs of its child pipelines, and external statuses. `o` opens the picked job. In a pipeline with more than 30 jobs, the ones that need you keep their rows, and each stage folds the others into one row, which `enter` opens. The summary and Rex's status say what failed, what runs, and what waits to be started (#218).
- A Markdown code block that starts with ` ```diff rust ` colors its code as Rust, over the green and red backgrounds that `leaf diff` uses. It works for any language Leaf colors, in documents, `leaf plan` and `leaf pr` (#219).
- `leaf pr` shows a GitLab job's log: press `enter` on a job in Checks. Its sections are steps that open and close, a failed job opens at its error, and a running job's log updates every few seconds. You need to be signed in to GitLab (#220).
- In `leaf pr`, a push no longer closes the job log you're reading, on GitHub or GitLab. The log says that it's from an earlier run, and `esc` goes to the new run's checks (#221).
- In `leaf pr`, the check you picked stays picked after a refresh when another has the same name, as when a workflow runs for both a push and a pull request. Before, the first of them was picked, and `o` and `enter` opened that one (#221).
- The diff viewer shows the keys along its bottom row: `j/k move`, `V select`, `c comment`, `? keys` and `q quit`. A pull request's Code tab labels `q back`, and `[keys.diff]` rebinds the hints (#225).

## 0.22.2

- `leaf diff` and `leaf review` work in Sapling (`sl`) checkouts. They show working changes, untracked files and files deleted outside `sl` from `sl status`, revisions and revsets, and `--branch` from the base bookmark's common ancestor. Sapling has no staging area, so `--staged` asks for a Git checkout (#205).
- When Git refuses an action in `leaf git`, the dialog is titled `git failed` and shows Git's message first. The password advice appears only for fetch, pull, push and signing failures, and read-only dialogs wrap at spaces, so words and suggested commands stay whole. When `d` can't delete an unmerged branch, the dialog offers `D` to force delete it (#203).
- `leaf sim list` and **Leaf: Open Simulator…** include iPads. Run `leaf sim install --platform ios` to add the 3D iPad Pro model, or open a flat screen with `leaf sim open --2d <udid>`. The same `snapshot`, `tap` and `fill` commands work on iPads (#202).
- `cmd+left` or the rotate button turns an iPad in the simulator pane a quarter to the left. Touches, screenshots and `leaf sim` follow the turn (#202).
- `leaf open --heading install README.md` starts at the `Install` heading. If the heading is missing, leaf shows a notice and keeps your place. After a restart, Rex reopens the file where you left off (#200).

## 0.22.1

- The Markdown reader renders local and inline SVGs at the displayed width, up to the existing size limit (#199).
- `[reader] pdf = "browser"` and `[reader] html = "browser"` in `config.toml` open local PDF and HTML files in `leaf browser`, which keeps tables, columns and page layout, instead of the reader. `leaf <file>`, `leaf open <file>`, the home screen and **Leaf: Open Document…** in Rex follow them. `leaf open --browser FILE` and `leaf open --reader FILE` pick the viewer for one file. A Rex pane comes back in the same viewer after a restart, and `leaf rex install` trusts the flag forms (#197).
- A clean `cargo build` compiles the app alongside the PDF and 3D libraries. To install from source, run `cargo install leaf-reader --locked --git https://github.com/DeepanshuMishraa/leaf` (#191).
- Rex uses the remote host's Cargo registry by default. Set `LEAF_REX_INSTALL_SOURCE=github-first` on the host to try the latest release tag first, or `LEAF_REX_INSTALL_SOURCE=none` to prevent automatic installs (#191).
- `leaf open` recognizes Ogre models in `.mesh.xml` files and leaves other XML in Reader. Use `leaf open --model FILE` to select Models yourself (#191).
- A community extension can list `[[prompts]]` in `extension.toml`. Its Rex action asks each question in the palette with `rex.ui.input`, or `rex.ui.pick` when it has `choices`, and passes each answer as `--<name> <answer>`.
- A community extension can send `progress` (0 to 100) beside `text`. In a Rex pane its view reports Program Status (OSC 7501) as `leaf/extension`: working with that progress, then done or error. Rex shows it on the tab, in the sidebar's activity and in notifications.
- The optional `ytdl` community extension downloads a YouTube video as mp4 or mp3, whole or a clip, with yt-dlp and ffmpeg. **Leaf: Ytdl** asks for the URL, start, end and format.
- `leaf config translate` prints a `[translate]` table to copy. In the reader, `w` and the `?` help screen name it when translation isn't set up, and `leaf config check` warns when the `key_env` variable holds nothing (#194).
- `[translate]` takes `key`: the API key itself, or `$NAME` to read it from an environment variable. `key_env` still works. Remove a written-out key before you share `config.toml`. Errors in a file with translation settings name the line without quoting it. `leaf sim install` keeps the permissions of `config.toml` when it edits it (#195).

## 0.22.0

- Leaf panes come back after the Rex server restarts. Every view reports how to open it again with Program Resume (OSC 7577), including community commands, and quitting clears the report. `leaf review`, `leaf plan`, agent commands and commands that change something don't come back. `leaf rex install` adds Rex trust rules for the common commands. Add `resume = false` to its `setup` call to leave them out, and updates keep it (#190).
- Search the [Leaf guides](https://leaf.dipxsy.app/docs) and use **Copy prompt** to give an AI assistant the full guide. The site follows your device’s light or dark theme.
- Browse screenshots and commands at [leaf.dipxsy.app](https://leaf.dipxsy.app/). Search [Rex plugin actions](https://leaf.dipxsy.app/#rex) to open their guides. The [extensions section](https://leaf.dipxsy.app/#extensions) shows `leaf extension manage` and the optional Clock example.
- Installing a community extension adds a command and a Rex action, such as `leaf clock` and **Leaf: Clock**. Use `leaf open clock` for a file with the same name. `leaf open extensions` opens the manager (#188).
- `leaf agent setup` installs the `leaf-extensions` skill. It shows coding agents how to write, test and submit a community command. `leaf agent skill leaf-extensions` prints it (#188).
- `leaf extension manage` lets you search, disable and enable built-in tools. New installs include all supported tools by default. Set `LEAF_PROFILE=reader` for just the reader or `LEAF_PROFILE=custom` to start empty. You can remove separate tools without deleting your settings or documents (#187).
- Install community commands from a folder or the signed catalog. Run `leaf extension run clock` to open the Clock example after installing it. Settings go in `[extensions.clock]` in `config.toml`. In Rex, **Leaf: Manage Extensions…** and **Leaf: Run Extension…** use the session host (#187).
- Use `leaf extension list --repair` to replace a damaged catalog with a verified download. If Leaf saves an install or removal but can't delete an old program, `leaf extension cleanup` retries the deletion (#187).
- Leaf finishes an interrupted host upgrade on the next start. If an older copy was waiting to install a built-in tool, it asks you to retry with the new copy. Switching profiles through the installer also updates the Rex palette (#187).
- If another pane is busy saving a selection, Reader still copies the text. `leaf ask` uses just that passage instead of sending context from an earlier copy (#187).
- Option+← and Option+→ pan a zoomed picture or page on macOS keyboards that send them as `alt+b` and `alt+f`. The reader binds `alt+b` to `pan_left` and `alt+f` to `pan_right`, beside `alt+left` and `alt+right`, so Option+→ no longer opens Find there (#185).
- `leaf plan` draws Mermaid diagrams, as the reader does, when `bun` or `node` is installed and the terminal shows Kitty graphics. A diagram takes the pane's width, up to the most it can be drawn sharp at, and runs as tall as that makes it. Its colors follow the theme. The cursor stops on a diagram as one line, and `c` comments on its source lines; notes on its lines show under it. `B` comments on the block. `m` shows every diagram's source again, so `V`, `c`, `x` and `r` work on single lines, and `o` opens the block's diagram in the reader to zoom (`q` comes back). Other terminals show the source as before (#183, #184).

## 0.21.3

- Leaf ships a smaller binary and opens code without compiling its syntax highlighter. Large logs and source files load a page at a time instead of staying in memory. If a file changes during a search, Find retries after it reloads (#181).
- Search results stay ready as you scroll. `leaf diff` pairs changed lines once. On macOS and Linux it skips unchanged patch files on refresh. Undo in CSV and TSV files keeps the changed cells, rows or columns instead of copying the sheet (#181).
- Pictures reuse the first decode and scale a row at a time. SVGs without text skip looking up system fonts. Leaf asks the terminal for its colors in one round trip (#181).
- Playing audio at a different speed takes less CPU. Reading aloud no longer stops on an integer overflow in debug builds (#181).
- The outline moves in bigger steps: `ctrl+d` and `ctrl+u` page the selection half a screen of entries, rebindable as `half_screen_down` and `half_screen_up` under `[keys.outline]` (#179).
- Click an entry in the outline sidebar to go to it, and scroll on the sidebar to step through entries one at a time, in the reader and the diff (#179).
- Run `leaf docs neovim` from any folder to read the official help, `leaf docs neovim keymaps` to open a topic, or `leaf docs <url>` for a direct link. In Rex, **Leaf: Open Docs…** asks for the same name, topic or URL. Pick a manual when names overlap. `F` searches topics, `f` finds text on the page, and `@` sends the selection and source link to your agent (#180).
- `leaf git` is laid out like a desktop Git client: a toolbar with Fetch, Pull and Push buttons, a sidebar with every section and its count, file names before their folders, and commits with their age and ID. It uses the terminal's own colors. The footer shows the keys for the selection, and `?` lists every action under headings, the common ones first. Press `\` to hide or show the sidebar, or rebind it as `sidebar` under `[keys.git]` (#178).
- Open `leaf git` to stage files, hunks or lines with `space`, discard them with `d`, and commit with `c` and `enter`. The keys follow lazygit. Fetch, pull and push run in the background without leaving the screen. Browse history, branches, worktrees and stashes, resolve conflicts, and find Git actions with `:`.
- `leaf git` rewrites history without an editor: reword, squash, fixup, drop, move and edit a commit from History, and undo or redo any change to HEAD with `z` and `ctrl+z`. Reset, check out, tag or branch from a commit, and copy its ID with `y`.
- `leaf git` manages branches, tags and remotes in place: delete, rename, track an upstream, push a tag, and force push with `--force-with-lease` on `F`. Press `7` for the reflog.
- Resolve a conflict in `leaf git` with `o`, `t` or `+` to keep ours, theirs or both, per block or for the whole file. See a file's history with `L` and blame it with `b`. Press `` ` `` for a folder tree that stages or discards a folder at once, and `I` to ignore an untracked path.
- Select a range of commits in `leaf git` with `v` to squash, fixup, drop or copy them together. Paste copied commits onto another branch with `V`. Move a hunk or lines out of a commit with `u` and into another with `A`.
- Compare any two commits, branches or tags with `=`, see a branch's commits with `L`, and bisect from `:`. Worktrees list submodules to open or update, and `d` removes a worktree.
- Add your own commands to `leaf git` with `[[git.commands]]`. The `:` list now starts with what fits the selection, and a line under the header says when a range, a comparison, copied commits, a bisect or a stopped rebase changes what keys do.
- When a remote asks for a password or passphrase, `leaf git` runs the command in the terminal so Git can ask. Every key is configurable under `[keys.git]`.
- Comment with `m`, save a review checkpoint with `B` or send a review with `S` in `leaf git`. Press `R` to see edits since that review. Agents can leave a task, reported checks and a suggested commit message with `leaf git handoff`, or suggest groups of hunks with `leaf git propose`.
- Set `background` and `foreground` under `[board]` in `config.toml` to change the `leaf board` canvas without changing the terminal theme. Set only `background` and leaf picks contrasting ink (#177).
- In `leaf design`, the canvas title, labels and comment box no longer show an extra space after each double-width character (#176).
- ←, →, ↑, ↓, `home`, `end`, `ctrl+a` and `ctrl+e` move the cursor in the note boxes of `leaf plan` and `leaf diff`, the reader's Ask box and the whiteboard's text and `@` boxes. Typing, `backspace`, `delete` and paste work at the cursor, not only at the end. In the comment boxes of `leaf diff`, `leaf review` and `leaf pr`, ↑ and ↓ move between lines, and `leaf pr` also takes `home` and `end`. In the note boxes of `leaf plan` and `leaf diff` and on the whiteboard, ↑ and ↓ follow the wrapped rows on screen; the other boxes move by line. Past the first or last row they go to the start or end (#174).
- ←, →, `home`, `end`, `ctrl+a` and `ctrl+e` move the cursor in one-line fields too: the find bars of `leaf diff`, the reader and `leaf db`, the filters of the outline and the `leaf diff` file picker, the search fields of the voice, font, agent and home pickers, and the prompts of spreadsheets and `leaf db`. Typing, `backspace`, `delete` and paste work at the cursor. In the file picker, `home` and `end` still pick the first and last file, so use `ctrl+a` and `ctrl+e`. In the pull request list, ← and → still switch tabs (#174).
- In text boxes and one-line fields, `alt` or `ctrl` with ← and → (or `alt+b` and `alt+f`) move by a word, `cmd` with ← and → go to the start or end of the line, and `cmd` with ↑ and ↓ or `ctrl` with `home` and `end` go to the start or end of the text (#174).
- `shift+enter` starts a new line in every text box, in terminals that tell it apart from `enter` through the kitty keyboard protocol, such as Rex, Ghostty, kitty and WezTerm. The hints name it there, and name `alt+enter` elsewhere. `alt+enter` and `ctrl+j` still work everywhere (#174).

## 0.21.2

- Press `e` in a local `leaf diff` or `leaf review` to edit the current line. In Rex, Herdr and tmux, the editor opens in a pane on the right and the diff updates as you save. Elsewhere, quit the editor to return to Leaf. Rebind `edit` under `[keys.diff]` (#171).
- Press `/` in `leaf diff`, `leaf review` or a pull request's Code tab to find text across files. `enter` highlights all matches and the footer shows which one you're on. Press `n` or `N` to move between matches and `esc` to clear the search (#169).
- Pictures in Markdown and other documents are sharp when leaf starts in a split Rex has just opened. The reader measured the pane's cells once at start, while the new split still reported 8×16 pixels per cell, drew each picture for that size, and left the terminal to stretch it. It now uses the cell size from the pane's latest resize, as standalone pictures already did (#168).
- Set Android screen and power options for scrcpy mirroring from `leaf sim open` or `[simulator]` in `config.toml` (#160).
- Android mirroring sends taps and drags through scrcpy when its control socket is available (#159).
- Mirror connected Android devices at up to 60 fps when scrcpy is installed on the Mac. Leaf falls back to ADB screenshots when the stream is unavailable (#158).
- Open a connected Android phone with `leaf sim open adb-<serial>` or select it in Rex. Leaf leaves the device running when its pane closes (#156).
- Dragging with the mouse copies the selection to the clipboard when you let go in `leaf plan`, `leaf diff`, `leaf review`, spreadsheets and `leaf db`. In `leaf plan`, dragging can cross blocks to copy multiple paragraphs, while single-block selections still take notes with `c`, `x` and `r`. In `leaf diff`, dragging in split view copies lines from the side you grabbed. The reader now shows a short copied notice when a drag copies text (#166).
- Open a flat simulator screen with `leaf sim open --2d` or set `flat = true` under `[simulator]`. Flat mode works without downloaded phone models (#157).

## 0.21.1

- In Rex, `leaf pr` reports the open pull request with a program status record. The tab shows a spinner while its checks run, an error when one fails, blocked when it conflicts with or is behind its base, and done when it's ready to merge. The record goes when you return to the list or quit (#164).
- The whiteboard is sharp when `leaf board` starts in a split Rex has just opened. It measured the pane's cells once at start, while the new split still reported 8×16 pixels per cell, and painted at that size on a Retina display. It now measures them again each time the pane resizes (#163).
- `leaf design <file.leaf>` opens a design canvas pane on macOS. Your agent writes HTML and CSS designs, several takes side by side, and the canvas reloads as the file changes. Click a layer to inspect its spacing, colors and tokens, press `c` to comment on it, and `S` to send every comment to the agent. `leaf design new`, `check`, `tree`, `comments` and `shot` help the agent write and check designs, and the new `leaf-design` skill teaches it the format. Scroll zooms and dragging pans. The title, zoom, layer details, comment box and messages are drawn as terminal text in your terminal's font and theme, the terminal's own background shows behind the artboards, and the designs are drawn sharp at the pane's full resolution. The skill opens the canvas beside the agent as soon as it starts a design, so you watch each save land (#155).
- leaf builds and runs on Windows: the readers, the diff and pull request viewers, the whiteboard and `leaf config`. `leaf rex install` there puts Leaf in the Windows Rex app's command palette (`ctrl+shift+p`), with the config in `%AppData%\rex`. Its actions run this `leaf.exe` in local sessions and leaf on the host in remote ones. `leaf sim` says it runs on macOS only. `leaf browser` opens Terminal Browser when it's on `PATH`, and `leaf browser setup` says its installer doesn't run on Windows (#154).
- Install leaf on Windows from PowerShell with `irm https://leaf.dipxsy.app/install.ps1 | iex`. It downloads the prebuilt `leaf.exe` that releases now include, checks it, and adds its folder to your `PATH` (#154).
- Zoom into SVGs, photos and original-layout Office pages with `+` or `=`, zoom out with `-`, and reset with `0`. In Rex, `cmd++` and `cmd+-` also zoom the image. Scroll to zoom a standalone picture and drag to pan. In kitty-graphics terminals the picture is sent once, and zooming or panning only moves the part shown instead of a new image each step. The reader sends the image and text together when the pane resizes (#152).

- In a Terminal Browser pane opened by Leaf in Rex, selecting an element with React Grab opens a question box. Enter sends the question and element to the agent chosen in Leaf. Esc cancels.

- Leaf offers to install Terminal Browser after an interactive install or upgrade. You can decline and use Leaf's built-in WebKit browser on macOS, or run `leaf browser setup` to ask again. **Leaf: Open Browser** and `leaf browser` use Terminal Browser when it's installed. Use `leaf browser --webkit` for the built-in dev-server list and Ask Agent flow.

- Simulator panes draw the live 3D phone with Kitty graphics. Rex keeps focus and handles pane shortcuts such as `ctrl+h/j/k/l`. Use `leaf sim open --overlay <id>` for the floating window (#149).

- With Amber, add `-- leaf palette state: idle` to Rex’s `init.lua` so Leaf updates the palette as documents and diffs open or close (#148).
- `[links] placement = "floating"` opens a Markdown path `cmd`-clicked in Rex in a floating pane over the window, which takes the focus. The default, `"beside"`, opens it to the right of the focused pane as before (#147).
- In a Rex session on a remote host, **Leaf: Open Browser** and **Leaf: Open Simulator…** open in the pane, on the host, instead of saying they run on this Mac. **Leaf: Open Simulator…** is in every client's palette, so a Windows client, or a Mac with no simulators installed of its own, can open one on a Mac host. On a Mac with none installed, it says to run **Leaf: Install Simulator…** first. A Windows client's palette no longer overrides `PATH` with Mac folders. **Ask Agent About Selection** is `shift+ctrl+a` on a Windows client (#154).
- `leaf sim open` with no device opens the only installed simulator, or asks which by number (#154).
- A long question in the Ask dialog wraps to new lines, and the dialog grows down to show it. `alt+enter` starts a new line in the dialog. When the question is taller than the screen, the last lines show, with the cursor (#146).
- After a pane beside the reader opens and closes, the reader draws the whole page again. Before, part of the page could stay blank until you resized the pane (#145).

## 0.21.0

- The iOS and Android simulator panes stay visible when you float, resize, or retile them in Rex.
- Simulator panes give the Rex command palette and dialogs the keyboard and hide when you switch tabs or sessions. They reappear without a click when you dismiss the palette or return to the pane's tab or session.
- On macOS, Leaf includes the Leaf Links helper. `leaf rex links on` opens Markdown paths you `cmd`-click in Rex beside the focused pane. A new preview replaces the previous one after it opens. `leaf rex links off` restores the previous default Markdown app (#142).

## 0.20.5

- **Leaf: Open Simulator…** in Rex asks for iOS or Android first, then lists that platform's devices. It replaces **Leaf: Open Android Simulator**.

## 0.20.4

- **Leaf: Open Android Simulator** lets you choose which emulator to open when several are installed. Failed simulator launches leave the error visible in the pane until you dismiss it.
- The Android display fills the Galaxy model’s rounded corners without drawing a second set of corners inside the glass.
- Scroll or pinch to zoom the simulator phone. Use `cmd+=` and `cmd+-` to zoom with the keyboard, or Option-scroll to rotate the phone.
- Press `m` to mark a paragraph in Markdown and web articles. Press `'` to return to a bookmark, even after reopening the document at a different terminal width (#140).
- When another writer changes a whiteboard during your edit, leaf keeps the original file and saves your work in a separate `.excalidraw` draft (#139).
- `leaf pr` shows all GitHub line comments in Comments and Timeline, not just the first 100. If a refresh fails, the pull request still opens and says whether it shows saved line comments or could not load them (#138).
- Keys work while another keyboard layout is on. `[keys.layout]` in `config.toml` lists the characters the layout types and the Latin keys in the same places, such as `"йцукен" = "qwerty"`. A typed character that no action is bound to then acts as its Latin key in every view with a key table, and a letter's capital as the shifted key (#136).
- `w` in the reader shows the page translated, then both languages block by block, then the original. Translation is off until you press `w`. The first time for each configured destination, leaf shows the command or API origin and waits for another `w` before sending page text. Set up `[translate]` in `config.toml` first. `to` is the language, such as `"zh-TW"`. With `engine = "cmd"`, the default, `command` runs a program that reads markdown on stdin and prints the translation, and `{to}` in its arguments stands for `to`, such as `["trans", "-b", ":{to}"]`. With `engine = "openai-compatible"`, leaf calls a chat completions API with `model`, `url` and `key_env`, the name of the environment variable that holds the key. The key is never written in `config.toml`. The page is cut into chunks of about 1200 characters, translated in the background with at most four commands running at once. Each chunk replaces its original as it arrives, and the footer counts them, such as `translating 3/7…`. The block at the top of the screen stays where it is when a chunk above it arrives, and when `w` switches the view. Going back to the original drops the chunks still waiting. If a chunk fails, leaf shows the original and the reason in the footer, keeps the chunks that came back, and tries the failed one again on the next `w`. Highlights and ink stay with the original, so they are hidden while a translation shows, and the reading place is not saved from a translated page. Reading aloud reads the translation once it has all come in. An office document drawn as designed switches to its text first. Press Esc to return to the original when no selection, search, or narration is active (#141).
- A `#` title with characters the big heading letters don't have, such as Chinese, shows as bold text instead of blank space.
- Add custom agent CLIs with `[[agents]]` in `config.toml`. Leaf lists installed agents in the picker and finds their open panes in Rex, tmux and Herdr. In Rex, an optional `start` command can launch the selected agent with the first question (#135).
- `leaf agents` and **Leaf: Choose Agent…** list the Antigravity CLI (`agy`) when installed. Panes running `agy` or `antigravity` count as agent panes, and in Rex when `agy` is selected with none open, leaf starts `agy --prompt-interactive <prompt>` in a new pane beside (#135).
- The leaf website has searchable guides for reading documents and reviewing coding-agent plans in the terminal. The homepage serves HTML to search crawlers and still works with the existing `curl` install command (#134).
- The Nix package on Apple silicon includes `leaf browser`, the simulator pane, the 3D model viewer and audio captions. The iPhone Duo's hinge still needs a build with Xcode (#133).

## 0.20.3

- Inline figures and equations can be taller than 28 rows. Set `[reader] max_image_rows` to the tallest they may get, in rows. The default stays 28 (#130).
- Open 3D models such as GLB, FBX, OBJ, STL and USDZ with `leaf open FILE` in Ghostty and other Kitty graphics terminals on Linux and macOS, or in Rex on macOS. Drag to orbit, shift-drag to pan, scroll to zoom, and press `0` to fit or `w` to show wireframe (#128).
- Right-clicking a page in `leaf browser` opens a working menu inside the terminal pane, without a second macOS menu blocking clicks (#127).
- Editing and saving a CSV or TSV file keeps empty columns at the right edge (#125).
- Open Android phone emulators on a 3D Galaxy S26 Ultra in a Rex pane. `leaf sim install` offers iPhone and Android model downloads, and the same accessibility commands drive both platforms. Android panes stream live frames over the emulator’s local gRPC service, and closing the pane stops the emulator. **Leaf: Open Android Simulator** in Rex opens it without a picker (#126).

<!-- TODO(license): Add attribution for the Galaxy S26 Ultra model. -->

## 0.20.2

- `leaf browser` draws the page in the pane again with the Homebrew and release builds, where the pane stayed blank and ignored the mouse and keys. The page loaded, but no frame reached the terminal. `leaf browser --overlay` wasn't affected (#119).
- `LEAF_BROWSER_LOG=/path/to/file leaf browser` writes a debug log of the terminal leaf found, the pane size it asked for, how each frame was captured, and the frames sent and drawn. Attach it to an issue when the browser pane looks wrong (#119).
- Shell completions for nushell (`completions/leaf.nu`) and PowerShell (`completions/leaf.ps1`). The Nix package installs both (#123).
- Browse pull requests and issues on Codeberg or your Forgejo server with `leaf pr`. Open a link from any folder, or run `leaf pr` in a Forgejo checkout to list its items. `leaf diff` and the Code tab try `fj` first, then the Forgejo API. Set `FORGEJO_HOST` for a self-hosted instance and `FORGEJO_TOKEN` for private repository browsing. Forgejo support is read-only.
- `.mdx` files open as Markdown, where they showed as source code with line numbers. The file picker lists them, `--type mdx` reads a file as Markdown, and links to raw `.mdx` files open as Markdown too. JSX isn't rendered: a component's tags are hidden and the text inside shows unformatted, and `import` and `export` lines show as a paragraph (#122).
- Play audio files with `leaf play song.mp3`: MP3, AAC and ALAC, FLAC, WAV, AIFF, CAF and Ogg Vorbis. A live spectrum moves with the sound, and the track's waveform is the seek bar, which a click or drag jumps along. `space` plays or pauses, `←/→` seek 5 seconds and `H`/`L` 30, `]` goes round 1×, 1.5× and 2×, `[` and `>` step down to 0.5× or up to 4×, all without changing the pitch, and `↑/↓` set the volume. On macOS 26 and later, captions show what's being said, with the spoken word marked, transcribed on the device by macOS's own speech recognition. Rebind the keys under `[keys.audio]`.
- Play music from the web with `leaf play`: a YouTube, YouTube Music, SoundCloud or Bandcamp link, a Spotify song link, or words such as `leaf play daft punk one more time` for the best match on YouTube Music. Sound starts as soon as yt-dlp finds the track, which is saved in the cache meanwhile. Then the waveform and captions show, seeks are instant, and the same link or search plays again without going online. A Spotify link plays the same song from YouTube Music, because Spotify's audio only plays in its own apps. It needs `yt-dlp` and `ffmpeg`.
- `s` in the player keeps a track from the web in the library, or not. The footer shows `kept` or `not kept`, and tracks start kept. A track that isn't kept downloads to a temporary folder and is deleted when the player closes or switches tracks. Rebind it as `keep` under `[keys.audio]`.
- `t` in the player opens the library: every track `leaf play` saved, newest first, in a sidebar. `j/k` move, and `enter` or a click switches to the track at once. Rebind its keys under `[keys.audio_library]`.

## 0.20.1

- Bold text in a reader font keeps every letter's shape. In some fonts, such as Paper Mono, a bold `i` thinned to a hairline or lost its shape.
- Text in a reader font is sharp on Retina displays. Terminals that report their cells in points, such as Rex, had it drawn at half the pixels and scaled up.
- Colored text in a reader font, such as inline code, uses the terminal theme's own ANSI colors. Yellow and cyan came from a fixed palette and glared on light themes.
- Code blocks and tables stay in the terminal font when the reader font is proportional, where each letter sat alone in its cell and the rows read as letter-spaced. Monospaced reader fonts still set them.
- **Leaf: Minimal Address Bar** works in `leaf browser` again. The address bar hides until the pointer is at the top of the page, and switching the setting reaches open panes, where the bar stayed on all the time (#119).
- The Nix package builds again on current nixpkgs, where linking failed with `library not found for -lsqlite3`. `package.nix` now provides SQLite (#116).
- Opening a large diff is faster: pairing the changed lines of a block now takes about a third of the time it did, so a patch with tens of thousands of changed lines shows sooner (#117).
- Choose a reader font from the installed families with **Leaf: Reader Font…** in Rex or `leaf font list` and `leaf font select` in other terminals. Open readers reflow at the current reading position. `leaf font reset` brings back the default terminal font. Code blocks and tables use the reader font too, with each character kept in its column. `leaf font --pick` shows each font in open readers as you move to it, and `esc` puts the old one back (#111).
- Finding text with `f` checks each page in under half the time it took, so a search reaches a match sooner in a long document (#112).
- Large CSV and TSV files open in about half the time they took: fields are copied out of the file in one step instead of a character at a time, and each page's table is built as one piece of text instead of one per cell. The rows and pages read the same (#118).
- The SQL drawer suggests keywords as you type, table names after `FROM` and `JOIN`, and the columns of the tables a query names. `tab` or `enter` inserts the highlighted suggestion, `up` and `down` move through the list, and `esc` closes it.
- `leaf browser` scrolls and animates at up to 60 frames a second in a full Rex window, where it showed about 20. Panes an odd number of pixels wide or tall no longer redraw every frame through a blurring rescale, the page is read off the main thread, and frames show as soon as they arrive (#114).
- Videos in `leaf browser` play in the pane, YouTube included, where they showed as a black box. Animations and videos keep their full frame rate without input, where they dropped to 4 frames a second a moment after the last key or scroll. Frames are read and sent in overlapping steps, up to 120 a second, and a Retina pane scrolls at about 53 frames a second, up from 31. WebKit no longer holds pages near 60 frames a second on a 120Hz display (#115).
- Hovering in `leaf browser` works: menus open, links and buttons light up, and pages see the pointer move, where only clicks and drags reached them (#115).

## 0.20.0

- Open a SQLite database with `leaf data.db`. Browse tables and views in the spreadsheet grid, inspect columns with `i`, or press `x` to run read-only SQL. The active view refreshes when another process changes the database. The sidebar groups tables and views, and `t` hides it. Rebind viewer and text controls under `[keys.db]` and `[keys.db_input]`.
- Open a PostgreSQL URL in the same viewer. Leaf accepts the password in the URL or in `PGPASSWORD` and verifies the TLS certificate by default.
- CSV files with quoted separators in the first row open in the right columns and keep their delimiter after saving (#109).
- Switching Rex sessions hides the simulator pane from the previous session. Switching back shows it again (#108).
- When a simulator shuts down outside Leaf, its pane clears the last frame and tells you how to open it again.
- Markdown renders LaTeX math inline and as centered equations. Dollar and backslash delimiters, GitHub's inline math syntax, and `math`, `latex`, `tex`, and `katex` fences work offline (#107).
- The iPhone 17 Pro Max simulator shows its live screen through the cover glass on macOS 26.
- Linked image badges in Markdown show in the reader, including remote SVGs like the Sponsor, Website, and X badges in Leaf's README. Click a badge to open its link.
- `leaf browser` draws the browser in the terminal pane with Kitty graphics, instead of floating a window over it. It shows on iPhone and iPad in Rex, and no longer disappears during Mission Control or when switching sessions. It's the same browser as before, with its address bar, loading line, find bar and the composer for asking your agent about picked elements. Only rows the terminal hasn't seen are sent, so scrolling moves the rows already there and sends the ones that come into view, sharp. `cmd` shortcuts work when the terminal passes them on, and `alt+a`, `alt+c`, `ctrl+l` and the other keys in `[keys.browser]` stand in for the ones it keeps. Copying reaches the clipboard of the device you're on. `<select>` menus, right-click menus, page dialogs and file uploads open in the pane. Toolbar buttons light up under the pointer, and pasted text lands in order with what you type. It also runs in Ghostty, kitty and WezTerm. `leaf browser --overlay` opens the floating window as before (#100).
- `leaf browser --overlay` lines up with its floating Rex pane when entering or leaving fullscreen and when the left sidebar is open (#102).
- `leaf browser` restores its window if macOS hides it while its Rex pane is still visible. The page stays loaded (#99).
- On iPhone and iPad, the browser pane shows the page address and gives port-forwarding instructions for local dev servers.
- Open branch diffs pick up new untracked files along with edits to tracked files. Press `r` to reload on demand, or set `[diff] auto_refresh = false` to reload only by key. If saved line comments keep a diff from refreshing, the footer shows that the review is out of date (#101).

## 0.19.4

- `leaf sponsors` puts Lauren Wong in the newest sponsor spotlight.
- `--type` reads a file in a format its name doesn't show, such as a markdown file called `NOTES` or `README` (#97). `leaf --type md NOTES` and `leaf open --type html page` both work, and `--type` can go before or after the file. It takes `md`, `rst`, `html`, `txt` or a language name such as `py`. The file keeps the format when it reloads. PDF, EPUB, office files and pictures can't be forced, so naming one says to rename the file instead.
- `W` wraps long code lines in split and inline diffs, including the pull request Code tab (#98). Press it again to return to horizontal scrolling. Set `[diff] wrap = true` to open diffs with wrapping on.

## 0.19.3

- The simulator pane offers three phones: the iPhone Duo, the iPhone 18 Pro Max and the iPhone 17 Pro Max. `leaf sim list` and **Leaf: Open Simulator…** leave every other iPhone out. The 17 Pro Max is drawn on its silver model.

## 0.19.2

- `leaf open` reads any text file: source code, scripts, config files and logs open as code with line numbers, colored by the language their extension or name points to, such as `.py`, `.bat`, `.rs`, `Makefile` or `Dockerfile` (#74, #89). Long files are split into pages of 1,000 lines. A binary file gets a message saying so instead of noise.
- `leaf open` reads reStructuredText (`.rst`) as a formatted document, the way it reads markdown (#74, #90). Section titles, lists, literal and `code-block` blocks with their colors, notes and warnings, images, grid and simple tables, field lists, links and inline markup all show. Notes, tips and warnings get the same colored labels as GitHub alerts in markdown. Directives leaf doesn't know, such as `toctree`, are left out.
- Spreadsheets and CSV files (`.xlsx`, `.xls`, `.ods`, `.csv`, `.tsv` and the rest) open in a grid of cells instead of pages of tables. Column letters and row numbers frame it, the first row stays pinned as the header, and numbers line up on the right. Move with the arrows or `hjkl`, or click a cell; drag or hold shift to select a range, and the bottom line shows its count, sum and average. Clicking a column letter or row number selects the whole column or row. `/` finds text, `:` goes to a cell such as `B12`, `s` sorts by the column, `F` filters rows by the column, `y` copies the selection as tab-separated text, `[` and `]` switch sheets, and `<` and `>` resize a column. The cell bar shows a cell's whole text and, in Excel files, its formula. `[keys.sheet]` rebinds the keys (#91).
- CSV and TSV files can be edited in the grid. `e` or `f2` edits a cell, `x` empties the selection, `o` and `O` add rows, `D` deletes rows, `I` and `X` add and delete columns, and `u` and `U` undo and redo. `ctrl+s` saves, keeping the file's delimiter, line endings and byte order mark, and quoting only the fields that need it. Quitting with unsaved edits asks first. Excel and OpenDocument files stay read-only (#92).
- `@` in the spreadsheet grid asks your agent about the selected cells. The agent gets the file's path, the cell range, the header row and the selected cells as tab-separated text, then your question. A selection over 200 rows sends its first 200 (#93).
- Clicks on the simulator's screen land where you click. Before, every click on the iPhone and iPhone 16 models went to the spot mirrored top to bottom, so a tap on one control hit another, and clicks on the iPhone Air and 17 Pro models stopped at the cover glass and did nothing. Swipes from the side edges were the only touches that worked.

## 0.19.1

- `leaf sim install` now swaps **Leaf: Install Simulator…** for **Leaf: Open Simulator…** in Rex's palette right away. Before, the palette kept the old action until Rex's config was reloaded by hand, and picking it failed with "defines no action".

## 0.19.0

- `[plan] jump = "top"` makes `]`, `[` and the other block jumps in `leaf plan` scroll the block they land on to the top of the screen. The default, `"nearest"`, keeps scrolling only as far as it takes to show the block's first line.
- `[plan] scrolloff = 3` keeps that many rows below the cursor as it moves down in `leaf plan`, so the lines ahead stay in view. Like Vim's `scrolloff`, but only at the bottom edge, so a block a jump put at the top stays there. At most half the screen is kept; the default is 0.
- `leaf sponsors` shows everyone who sponsors leaf, biggest backers first: the newest sponsor in a spotlight and everyone else in a grid of round faces, drawn with Kitty graphics where the terminal supports them and half-block pixels elsewhere. Piped, it prints a plain list.
- `leaf browser` lines up with its pane when Rex puts the tab bar at the bottom (#87, #88). Tiled and floating panes used to sit a tab bar's height too high, and floating panes now keep the title area Rex leaves above them.
- **Leaf: Open Simulator…** in Rex's palette, or `leaf sim open <udid>` in a Rex pane, shows an installed iPhone simulator's live screen on a 3D iPhone, on macOS 13 or later with Xcode (#60). Click and drag on the screen to touch it, and type to type on it. Drag beside the phone to turn it, pinch to zoom, and press `cmd+0` to face it front. `shift+cmd+h` is Home and `cmd+l` locks it. A simulator leaf booted shuts down when its pane closes. `leaf sim list` shows the installed iPhones.
- `leaf sim install` downloads the 3D iPhones the pane draws on (about 11 MB, kept out of leaf itself). It lists them, asks first, checks each download, and turns on `[simulator] enabled` in `config.toml`. Until then the palette offers **Leaf: Install Simulator…** instead. The iPhone Air, 17 Pro and Pro Max, 16 and 16 Plus get their own models, and other iPhones share one.
- The iPhone Duo is drawn on a foldable model. `cmd+f` folds and opens it, and iOS moves between the cover screen and the wide inner one as it does on the device.
- `shift+cmd+a` asks your agent about the simulator's screen. Drag to mark part of it, type a question and press `enter`: leaf sends the question with a screenshot, the device and the marked region.
- Agents drive the simulator without screenshots. `leaf sim snapshot` prints the screen's elements from iOS accessibility, one short line each with a ref such as `@e3`. `-i` keeps only what can be acted on, and `--diff` prints only what changed. `leaf sim tap @e3`, `fill @e3 "text"`, `type`, `scroll down`, `wait "Welcome"`, `key cmd+a`, `button home`, `apps` and `launch Settings` act on it, and a snapshot waits for the screen to settle first. These work on any booted iPhone simulator, in a Leaf pane or not, except touches on the iPhone Duo, which need its pane.
- `leaf agent setup` installs a `leaf-sim` skill, so an agent knows how to drive the simulator.

## 0.18.4

- Rebind any view's keys in `config.toml`: the reader, its ink and bookmarks, the outline, the diff and its comments, overview and verdict, `leaf plan`, `leaf board` and `leaf pr`, each under its own `[keys.<view>]` table. Each line names an action and a key or a list of keys, such as `quit = ["q", "ctrl+q"]`. Actions left out keep their keys, an empty list unbinds one, and a new key given to one action is taken from the others. `?` and the hints at the bottom of each view show the keys as you set them. Text you type, such as comments, find and filters, keeps its own keys. The defaults are the keys leaf had before.
- `leaf config keys` prints every key table with each action, its default keys and what it does. `leaf config check` reads `config.toml` as leaf would, and `leaf config path` says where it is.
- A `config.toml` that doesn't read now stops `leaf diff`, `leaf review`, `leaf plan`, `leaf board` and `leaf pr` as it already stopped the reader, with a message naming the table, action and key. If the file breaks while `leaf pr` is open, the Code tab says so and stays closed.
- `[diff] layout = "split"` or `"inline"` sets the layout a diff opens in, over the one last used. `[outline] width` sets the outline sidebar's width when it opens.
- `leaf agent setup` installs a `leaf-config` skill, so an agent can rebind keys and change settings for you and check the file afterwards.
- A review that an agent in tmux opened beside itself delivers its verdict to the agent's pane again when tmux's session environment carries Rex's variables (#85). It used to fail with `block target "%N" not found` and copy the text to the clipboard instead.
- `t` opens an outline beside the text and `T` opens it over the text, in the reader and the diff viewer (#78). Either key closes what it opened or switches to the other form. Go to page moves from `t` to `:`.
- In the reader, the outline lists a PDF's bookmarks or an EPUB's table of contents, and the headings on the page when the document has none (#59). The marked entry follows the text as it scrolls, and moving in the outline scrolls the text to that entry.
- In a diff, the outline lists the files as a tree of folders. Each file shows its status, lines added and removed, and whether it's viewed (`✓`) or has a note (`●`). Moving to a file opens it with its name and first hunk at the top of the screen.
- In the outline, `j`/`k` and `g`/`G` move, `h`/`l` fold and open groups, and `/` filters by the typed characters in order, ignoring case. `tab` and `shift+tab` step between matches, `enter` goes to one, and `esc` cancels. `q` or `esc` closes the outline.
- `<` and `>` narrow or widen the outline sidebar by 4 columns, from 20 to 80, and dragging its right edge resizes it too. The width lasts the session.
- Opening the outline beside a paged document switches it to scroll mode and keeps the text you were reading at the top. When the terminal is too narrow for the sidebar, `t` says so instead of opening and closing it.
- Filtering the outline of a very large diff is fast: on 40,000 files a frame takes about 2.7 ms with a filter typed, in a release build.

## 0.18.3

- Rex's command palette has **Leaf: Open Whiteboard**, which starts a new board in the active pane's folder, beside it when the pane is busy.
- `ctrl+w` deletes the word before the cursor in `leaf plan` comments and in `leaf diff` file notes, like `alt+backspace`.
- In the diff viewer, `h` folds the file under the cursor down to its heading and `l` opens it again. Marking a file viewed with `w` folds it, unmarking opens it, and files already marked viewed open folded. A viewed file's heading is muted and says `✓ viewed`, whether it's folded or open, so a file you only folded out of the way still looks unread. A folded file that changes on reload opens again, and jumping to a file from the overview, the file picker or a comment opens it. Scrolling sideways moves to `H`/`L` (`←`/`→` still work outside a pull request's Code tab).

## 0.18.2

- `leaf browser` no longer flickers when focus moves between Rex panes, including between two browser panes: the page stays above Rex while Rex or another leaf pane is in front, and drops back to normal stacking when another app comes forward. A browser pane that another app's window overlaps, even a floating one, stays behind that window when another leaf pane is activated.
- After Rex's palette or a dialog closes over the browser, or Rex comes back to the front, the browser waits for the pane layout to settle before taking the keyboard, so it no longer takes focus from the pane you clicked.
- In `leaf browser`, unmodified keys (and characters typed with ⌥) typed into the address bar or a text field on the page stay there, even when Rex binds them; shortcuts with ⌘ or ⌃ still reach Rex. Bindings inside a Rex key mode are no longer forwarded. Typing `n` no longer switches tabs, and `enter` navigates again.
- Starting a multi-key Rex shortcut in `leaf browser` and then clicking into the address bar or a page field drops the shortcut, so the next letter is typed instead of completing or being swallowed by it.
- The browser lines up with its pane in Rex's compact density again: it no longer sits 1pt low and overflows the pane on the right.
- leaf finds Rex again in panes from Rex server preview.23 on, which set only `REX_BLOCK`, not `REX_SESSION`. Asking the agent, opening beside you, the browser, and Rex's theme and status all work there again.

## 0.18.1

- **Leaf: Minimal Address Bar** in Rex's command palette hides the browser's address bar until the pointer is at the top of the page. `cmd+l` brings it back. The page fills the pane the rest of the time.
- `leaf sponsor` opens leaf's sponsor page in the browser. Sponsor once, any amount, and your name and avatar go on leaf.dipxsy.app.

## 0.18.0

- On macOS 13 and later, **Leaf: Open Browser** opens a WebKit browser in a Rex pane beside you (`leaf browser [url]` opens it in the current pane instead, until it closes), built into leaf: nothing is installed in Applications. It follows the pane through splits, resizes, zoom and tab switches, steps aside for Rex's palette and Mission Control, and keeps Rex's shortcuts working. It has find, zoom and downloads, is light or dark like Rex, and the pane's label follows the page title. Opened without an address, it starts on a quiet page that lists the web servers running on this Mac.
- Point at any part of a page and ask your agent about it. The pointer button (or `shift+cmd+c`) picks elements with [React Grab](https://github.com/aidenybai/react-grab), including the React components and source files behind them on development builds; type a question and press `enter`. It goes to the agent picked with **Leaf: Choose Agent…**, in its pane if one is open. If not, leaf starts claude, codex, opencode, gemini, cursor-agent, grok, pi, qwen or copilot in a new pane beside the browser; other agents need their pane open first. Building leaf from source needs Apple's Swift toolchain for the browser.
- Read saved web pages: `leaf page.html` opens a local HTML file as a readable document, with its inline images. SVG images render sharp at the width they're shown.
- Posting a review comment to GitHub from the diff viewer no longer leaves the "posting" dialog stuck on screen after it succeeds.

## 0.17.3

- Zooming the board with a trackpad is smoother: each scroll step zooms less, and the sideways part of a zoom swipe no longer pans the board while it zooms. `option+↑` and `option+↓` zoom too.
- Drawing and zooming on the board keep up better in kitty-protocol terminals. Each frame goes to the terminal as compressed pixels, which terminals take in several times faster than PNG, and moving the mouse over the board without clicking no longer redraws it.
- Open Word documents (`.docx`), slide decks (`.pptx`) and spreadsheets (`.xlsx`, `.xls`, `.ods`, `.csv`, `.tsv`). leaf reads them itself on macOS and Linux, with no LibreOffice, Keynote or Numbers. Decks and documents show as designed, in their own fonts, colors and layout, and spreadsheets as a grid; `+`/`-` zoom, `o` switches to the terminal's font, and `i` paints the designed page in the terminal's colors. Decks show one slide per page with speaker notes, Word documents keep their pages, and `.xlsx`/`.xlsm` workbooks keep their cell styles, column widths and row heights.
- Configure the document reader's maximum width in `$XDG_CONFIG_HOME/leaf/config.toml` (default `~/.config/leaf/config.toml`). Omitted settings keep the 76-column layout.
- Keep the reading position within PDF and EPUB pages when resizing in scroll mode.
- `<` and `>` narrow or widen the reading column, and `=` fits it to the screen, so wide diagrams can be read without quitting.
- Diagrams and images no longer vanish after the terminal or pane is resized several times in quick succession.

## 0.17.2

- `leaf board` turns the terminal into a whiteboard you share with your agent. Draw boxes, diamonds, ellipses, arrows, lines, ink, text and frames; move, resize, turn, group and restyle them; and ask the agent to draw with `@`. Boards are plain `.excalidraw` files that also open on excalidraw.com, saved on every change and redrawn when the agent or anyone else edits the file. With no file named, a new board gets a fresh name like `board-misty-harbor.excalidraw`. `E` or `--export out.png` writes SVG or PNG.
- The board's header names the tool in hand and shows the ink, background, fill, line and width new things get, each with the key that changes it. `tab` and `shift+tab` step through the tools. `L` locks the canvas so it can't be panned or zoomed.
- Stroke and background colors are set separately: `1`–`6` set the stroke, and `B` steps the background through none, gray and the six colors. Both apply to the selection and to what you draw next, including frames.
- Arrows and lines let go near a shape snap onto its edge, so a connector drawn a little short still meets the shapes at both ends. Arrows stay attached as the shapes move.
- A selected shape can be dragged while a box, diamond, ellipse or frame tool is still active.
- `ctrl+c` quits the board even with something selected; `y` copies.
- In kitty-protocol terminals, the board picture no longer blinks while you draw. The old picture stays until the new one has had time to show, even when the new one is slow to upload, and a picture shown twice keeps both copies.
- If a new board can't be fully written, its half-written file is removed instead of being left behind.
- `leaf diff`, `leaf review` and the PR Code tab remember whether you last used the split or inline layout.
- `leaf pr` lists pull requests and issues assigned to you. `@` switches the list between All and Assigned.
- A finished job's log that GitHub failed to send (such as HTTP 503) is asked for again every few seconds while you're on it, instead of showing the error until you reopen it.
- `leaf pr` no longer posts an empty comment, or a reply that's only the quoted comment; the composer says why and stays open.
- Asking an agent about a selection sends the exact selected text, even beyond character 400 of a paragraph. Surrounding lines remain capped. Selections are fenced and marked as quoted document data, not instructions.

## 0.17.1

- Closing a review nobody asked for no longer pastes "closed without a verdict" into an unrelated agent pane; the notice goes only to the pane named with `--reply-to`.

## 0.17.0

- Step through pictures in a folder with the arrow keys, wrapping around at either end.

After an update, leaf shows the current version's notes once, over whatever
it opens first. Each release needs a `## <version>` section with one line
per change, starting with `- `.

## 0.16.4

- `d` and `u` scroll half a page in `leaf diff`, as the keys panel says; `ctrl+d` and `ctrl+u` still work.
- Scrolling back up in a diff keeps the first file's name on screen instead of stopping at its first line, and a file's name stays pinned at the top while its lines scroll under it.

## 0.16.3

- GitLab merge request patches use `glab` when available, then the API when `GITLAB_TOKEN` is set, and the page otherwise. Commit and comparison patches use the API when a token is set. A truncated or failed API patch no longer replaces the page patch.

## 0.16.2

- GitLab merge request, commit and comparison links open in `leaf diff`, on gitlab.com and on self-hosted instances, including ones whose host doesn't say `gitlab`: `GITLAB_HOST` names those, for opening a repository's remotes and for the `GITLAB_TOKEN` a private project needs, and never overrides a host that names itself GitHub. A merge request's patch is asked of `glab` first when it's installed; a commit's and a comparison's have no `glab` command, so all three are asked of the API when `GITLAB_TOKEN` is set (GitLab's page routes refuse a token), of the page itself otherwise, and of the page again when the API fails; both a token and `glab` go only to a host that names itself GitLab or that `GITLAB_HOST` names. Comments are still posted to GitHub only.
- Plans and local documents reload in place after file changes settle. Refresh waits while you write or select text.
- When an annotated plan block changes or has duplicate matches, Leaf keeps the reviewed snapshot until you send or clear its notes.
- Saved notes follow moved blocks when you reopen the plan.
- Live plan updates do not repeat startup notices.
- Saved review rounds follow the plan version you reviewed.
- Sending a review cannot overwrite an earlier round when history recording fails.
- Failed file loads wait five seconds before retrying unless the file changes again.
- PDF and EPUB replacements load in the background while you keep reading.
- Saved PDF and EPUB progress follows the replacement's page count.
- Diffs and change reviews refresh every second for local sources and every 10 seconds for GitHub, including a PR's Code tab.
- Unchanged diffs keep your position and notes.
- If your current diff line or file disappears, background refresh keeps your position nearby instead of jumping to the beginning.
- Changed annotated files keep their reviewed snapshot until you clear their line comments. You cannot post comments from stale snapshots to GitHub.
- Background diff reloads stay quiet. Manual reloads confirm unchanged content.
- Visible PR and issue pages and lists refresh every 10 seconds. Refresh keeps the selected item and waits for comments or text selections to finish; running job logs retain their five-second polling.
- Editing a comment on GitHub no longer changes which comment Leaf replies to.

## 0.16.1

- `leaf agent setup` installs Leaf's skills and plan hooks together, shows the planned changes, and reports each file written. Separate skill install and agent status/uninstall commands have been removed; use `leaf agent skill <name>` to print a skill.

## 0.16.0

- Review your agent's plans: `leaf plan plan.md` shows a plan block by block and line by line. `V` selects lines, `c` comments on them or on the cursor line, `B` the whole block, `x`/`r` remove or replace the selection or the block, `C` adds a note on the whole plan, and `S` sends one review with a verdict.
- Review your agent's changes: `leaf review` starts from an overview of every changed file. `V` selects lines to comment on with `c`, `F` notes a whole file, `M` the whole change, `w` marks a file viewed, and `S` sends one review.
- Agents can ask for a review themselves. In Rex, tmux or Herdr the review opens beside the agent, and your verdict comes back to it as its next message.
- `leaf hook install` sets up Claude Code, Codex, Antigravity, Grok Build, Cursor and Pi to hand you their plans before they build; OpenCode gets the skills, so it runs `leaf plan` and `leaf review` itself.
- `leaf skills install` teaches agents to use leaf.
- A resubmitted plan marks the blocks that changed since you last reviewed it, and `D` steps through them.
- `leaf diff` has the overview (`tab`), file and whole-change notes, and `S` to send everything as one review.
- Asking an agent about a selection (`@`) works in tmux and Herdr as well as Rex.
- `leaf pr` has two tabs, pull requests and issues, each one list newest first; a colored dot and the legend say whose it is — green yours, blue yours in someone else's repository, yellow someone else's in yours, grey the rest.
- Issues open in leaf now: read the summary and timeline, comment, reply to a comment quoting it, open the issue on GitHub, close it as completed or not planned, and reopen it.
- Pull requests and issues have a Comments tab: every comment and review in full, `j`/`k` to pick one, `enter` to reply quoting it, `c` to comment. The picked comment is marked with a blue `▶` and rail, there and in the Timeline.
- `R` in the `leaf pr` list reloads both tabs now rather than waiting.
- `tab` in the `leaf pr` list shows merged pull requests and closed issues, grouped by when they ended, with a twelve-week sparkline; `←/→` switch between pull requests and issues.
- Open a picture file on its own: leaf reads PNG, JPEG, GIF, WebP, SVG, HEIC and more, turns photos upright by their EXIF orientation, and `i` switches it between its own colors and the theme's.
- Pull requests have a Checks tab: every check by workflow with its duration, any Actions job's steps and log, and GitHub's re-runs: failed jobs, one job, or all jobs. The page refreshes while checks run.
- A markdown file that changes on disk is read again in place while you have it open.

## 0.15.2

- A calmer home screen: a greeting, today's reading time, the search and your documents, without the heat map, meters or fills.
- Recent documents in the folder you started in no longer repeat its path.

## 0.15.1

- The dithered look is now off by default. Turn it on with `leaf ui dither`, or "Leaf: Dither UI" in Rex's palette.
- After an update, leaf shows what changed once, like this.
- `leaf upgrade` and `leaf rex install` show each step as it runs, with download progress.

## 0.15.0

- A home screen: run `leaf` with nothing named to see today's reading time, your streak, a heat map and recent documents.
- leaf follows Rex theme switches at once.
- Each theme dithers in its own accent colors.
- The pull request header can be selected and copied like the body.
