<div align="center">

<img src="site/public/apple-touch-icon.png" alt="leaf" width="112" height="112">

# leaf

Read PDFs, Markdown, office files and web articles in the terminal, review diffs and pull requests, sketch on a whiteboard, and review your coding agent's plans.

<a href="https://leaf.dipxsy.app/sponsor"><img src="https://img.shields.io/badge/Sponsor-%E2%9D%A4-db61a2?style=for-the-badge&logo=githubsponsors&logoColor=white" alt="Sponsor"></a>
<a href="https://leaf.dipxsy.app"><img src="https://img.shields.io/badge/Website-leaf.dipxsy.app-2f7d4f?style=for-the-badge&logo=googlechrome&logoColor=white" alt="Website"></a>
<a href="https://x.com/dipxsyy"><img src="https://img.shields.io/badge/@dipxsyy-000000?style=for-the-badge&logo=x&logoColor=white" alt="@dipxsyy on X"></a>

</div>

## Install

```sh
curl -fsSL https://leaf.dipxsy.app | sh
```

Installs a prebuilt `leaf` to `~/.local/bin` for macOS 11+ or Linux (glibc 2.35+), x86_64 or arm64. The download is checked against its SHA-256. `LEAF_INSTALL_DIR` and `LEAF_VERSION` override the location and release. Linux needs the ALSA sound library (`libasound2t64` or `libasound2`).

Homebrew:

```sh
brew install deepanshumishraa/tap/leaf
```

<img src="site/public/windows.svg" alt="" width="14" height="14"> Windows 10 or later, in PowerShell:

```powershell
irm https://leaf.dipxsy.app/install.ps1 | iex
```

Installs a prebuilt `leaf.exe` to `%LOCALAPPDATA%\Programs\leaf` and adds that folder to your `PATH`. The download is checked against its SHA-256. `$env:LEAF_INSTALL_DIR` and `$env:LEAF_VERSION` override the location and release. leaf needs the Microsoft Visual C++ runtime, which most Windows installs have. `leaf upgrade` doesn't run on Windows yet, so run the command again to update.

From source (Linux also needs `build-essential cmake pkg-config libclang-dev libasound2-dev libfontconfig1 zlib1g-dev`. On macOS, install CMake and the Xcode Command Line Tools. The iPhone Duo's hinge also needs Xcode's iOS Simulator SDK):

```sh
cargo install leaf-reader
```

On Windows, build from source in a Visual Studio developer prompt with the C++ workload. mupdf also needs LLVM: set `LIBCLANG_PATH` to its `bin` folder and `CC` to its `clang-cl.exe`, since its C uses initializers MSVC 14.3x rejects. mupdf 0.8.0 doesn't compile with MSVC yet (messense/mupdf-rs#284); until a release fixes it, patch in a copy that defines `max_align_t` as `f64`, as `.github/windows-setup.sh` does for the release build. `leaf sim` runs on macOS only and the 3D model viewer on macOS and Linux. `leaf browser` opens Terminal Browser when `terminal-browser` is on `PATH`, but `leaf browser setup` can't run its installer there, and the WebKit browser is macOS only. leaf keeps its data under `%USERPROFILE%\.config\leaf` and `%USERPROFILE%\.local\share\leaf`.

`leaf upgrade` updates in place (Homebrew installs are left to `brew upgrade`). Shell completions are in `completions/` (fish: `leaf.fish`, zsh: `_leaf`, nushell: `leaf.nu`, PowerShell: `leaf.ps1`).

## Extensions

New installs from the shell and PowerShell scripts use **Standard**. It comes with every built-in extension for your platform. Keep using `leaf book.pdf`, `leaf diff`, `leaf board`, `leaf git`, `leaf play` and the other commands as before. External tools, accounts and simulator models still need their usual setup.

For **Reader** (text, code, Markdown, HTML, reStructuredText, PDF and EPUB) or **Custom** (start with no viewers), choose a profile when you install:

```sh
curl -fsSL https://leaf.dipxsy.app | LEAF_PROFILE=reader sh
curl -fsSL https://leaf.dipxsy.app | LEAF_PROFILE=custom sh
```

In PowerShell set `$env:LEAF_PROFILE = "reader"` or `"custom"` before running the installer. Unset it with `Remove-Item Env:LEAF_PROFILE` afterwards. Run the installer as the person who uses Leaf, not with `sudo`. The extensions live in that user's data folder.

```sh
leaf open extensions              # search by name, author or status
leaf extension list --installed   # local only, including disabled extensions
leaf extension info board         # what it does and how to open it
leaf extension disable board
leaf extension enable board
leaf extension remove models      # remove the 3D viewer, not your files
leaf extension install models     # get it for this version of Leaf
```

`leaf open extensions` and `leaf extension manage` open the same manager. Type to filter, use the arrows to move, `enter` to see actions and `esc` to go back. `ctrl+r` refreshes the catalog. Disabling an extension hides its commands and blocks new launches. It doesn't close an open view. Upgrades keep disabled and removed extensions that way. Some features share a program. For example, `docs`, `web`, `pictures`, `aloud` and `translate` can each use the reader program without enabling the others. Removing the last of them and `reader` removes that program.

`leaf extension profile` prints the install type. `leaf extension profile reader`, `standard` or `custom` applies that preset to the installed built-ins. It doesn't download missing tools or remove files. For a modular install it also selects the archive used by `leaf upgrade`. Use `leaf extension install <id>` for an individual addition.

Cargo, Homebrew, Nix, the portable archive and upgrades from older releases keep a single **linked** binary. You can disable its built-ins, but not delete their code individually. To switch to separate programs, use the installer with `LEAF_PROFILE=standard` in a folder you own, outside your package manager. Standard uses more disk space than the linked build because the programs include some of the same libraries.

### Community extensions

`leaf extension list` checks the signed catalog. Use `--offline` to read its last verified copy or `--json` for scripts. `leaf extension info clock` shows the author, source, supported platforms, checksum and settings. `leaf extension install clock` asks before downloading the program. **Community programs run as you, not in a sandbox.** Check the source first. A signature and checksum verify the listing and download, not what the program does.

If Leaf reports a damaged catalog cache, run `leaf extension list --repair`. It downloads and verifies the catalog before replacing the unreadable copy. It still rejects an older revision or a changed release when the cached signature is valid. Repair doesn't install or update any program.

Installing Clock adds `leaf clock` to `leaf --help` and **Leaf: Clock** to the Rex palette. Try it from this checkout without a catalog on macOS or Linux. It needs time zone data and Python 3.9 or later at `/usr/bin/python3` or `/bin/python3`. Leaf doesn't search your shell's `PATH`.

```sh
leaf extension check ./extensions/community/clock
leaf extension install ./extensions/community/clock
leaf clock --timezone Asia/Kolkata
```

`leaf extension run` opens a picker. `leaf extension run clock` still works. `q` closes the view. An installed command takes precedence over a file with the same name. Use `leaf open clock` or `leaf ./clock` for the file. Use `leaf open ./extensions` for a path named `extensions`.

`leaf extension update clock` checks for a listed release. For a local install, install the folder again instead. `leaf extension rollback clock` switches to the previous verified copy; `leaf extension remove clock` removes both copies and keeps your settings.

If Leaf saves an install or removal but can't delete an old program, close any panes still using it and run `leaf extension cleanup`. This retries only pending deletions. It keeps the active and rollback copies.

To build a command with a coding agent, run `leaf agent setup` to install the [leaf-extensions skill](skills/leaf-extensions/SKILL.md), or `leaf agent skill leaf-extensions` to print it. The skill walks through a working command, settings, local checks and a catalog submission.

To contribute a command, see [Writing an extension](extensions/README.md). A pull request adds a folder under `extensions/community/`. Publication makes it discoverable, not preinstalled. A build without a catalog verification key still supports local folders and built-ins.

## Reading

See the [terminal document reader guide](https://leaf.dipxsy.app/terminal-document-reader) for a walkthrough of opening PDFs, Markdown and arXiv papers.

```sh
leaf open paper.pdf
leaf open notes.md
leaf open talk.pptx
leaf open https://example.com/post
leaf --type md NOTES       # read a file in a format its name doesn't show
leaf                       # pick a recent or nearby document
```

Supports PDF, EPUB, Markdown (GitHub extensions, wikilinks, Mermaid, LaTeX math) and MDX, reStructuredText, saved HTML, pictures, Word, PowerPoint, Excel/ODS and CSV/TSV, and plays audio files. Any other text file (source code, scripts, config, logs) opens as code, colored by its language. `--type` reads a file in a format its name doesn't show: `leaf --type md NOTES` reads a markdown file called `NOTES`, and `--type py` colors a script as Python. It takes `md`, `rst`, `html`, `txt` or a language name, and the file keeps the format when it reloads. Links to PDFs, arXiv papers and raw Markdown open as such; other pages go through Readability.

Pictures opened on their own, including SVGs, start fitted to the pane. Scroll over a picture to zoom and drag it to pan. Use `alt+scroll` to pan vertically or `alt+left` and `alt+right` to pan sideways. On macOS, where Option+arrow often sends `alt+b` and `alt+f`, those pan too. Press `+` or `=` to zoom in, `-` to zoom out, and `0` to reset. In Rex, `cmd++` and `cmd+-` zoom the picture along with the terminal text. The same zoom keys work on Office pages shown as designed, where scrolling moves through the page.

Leaf renders TeX math offline in Markdown. Use `$…$`, `\(…\)`, or GitHub's `` $`…`$ `` for inline math. Use `$$…$$`, `\[…\]`, or a `math`, `latex`, `tex`, or `katex` fence for a display equation. Try `leaf open examples/math.md`.

- `←/→` page, `j/k` scroll, `g/G` first/last, `f` find, `?` all keys, `q` quit
- `m` marks a page or paragraph, and `'` lists bookmarks
- Drag to select and copy; `y` highlights, `d` draws, `@` asks your agent about the selection
- `a` reads aloud with Microsoft Edge's online voices; `s` picks a voice
- `<`/`>` narrow or widen the column, `i` toggles painted images

Spreadsheets and CSV files open in a grid of cells, with column letters, row numbers and the first row pinned as the header. Move with the arrows or `hjkl`, or click a cell. Drag, or hold shift, to select a range, and the bottom line shows its count, sum and average. Click a column letter or row number to select the whole column or row. `/` finds, `:` goes to a cell such as `B12`, `s` sorts by the column, `F` shows only rows whose cell in the column holds some text, `y` copies the selection as tab-separated text, `@` asks your agent about the selected cells, `[`/`]` switch sheets and `<`/`>` resize the column. The cell bar at the top shows a cell's whole text, and its formula in Excel files. Sorting and filtering change only the view.

CSV and TSV files can be edited. `e` (or `f2`) edits the cell and `enter` keeps it, `x` empties the selected cells, `o`/`O` add a row below or above, `D` deletes the selected rows, `I` adds a column and `X` deletes the selected columns. `u` undoes and `U` redoes. Nothing is written until `ctrl+s` saves, which keeps the file's delimiter, line endings and quoting; quitting with unsaved edits asks first. Excel and OpenDocument files are only read.

Images use the Kitty, iTerm2 or Sixel protocol, falling back to half blocks. Reading place, bookmarks, highlights and drawings are saved in `~/.local/share/leaf/leaf.db`. Local files reload when they change.

### Documentation

```sh
leaf docs neovim
leaf docs neovim keymaps
leaf docs axum http handler
leaf docs react useEffect
leaf docs https://neovim.io/doc/user/lua-guide/#lua-guide-mappings
```

`leaf docs` works from any folder, including `~`. It opens the publisher's page in Leaf's reader. In Rex, tmux and Herdr, it opens a pane on the right. Run `leaf docs --here neovim` to stay in this pane. Without a terminal, `--here` prints the matching source links. If several projects share a name, use `↑` and `↓` to choose one, `enter` to open it or `esc` to cancel.

In Rex, press `cmd+shift+p` (`ctrl+shift+p` on Windows) and choose **Leaf: Open Docs…**. Type `neovim`, `axum http handler` or a URL and press `enter`. If Rex can't show the prompt, Leaf asks in the new pane.

Press `F` to search the manual's topics, or `f` to find text on the open page. Click a link on the same site to read it in Leaf. `H` and `L` go back and forward. Drag over a passage and press `@`. Type a question such as “Why would I use `vim.keymap.set` here?” and press `enter`. Your agent gets the selection, the surrounding lines and the source link. Run `leaf agents` to choose the agent.

Leaf looks up names in the [DevDocs](https://devdocs.io/) catalog, npm, PyPI, crates.io, Debian's command manuals and GitHub. You can name a repository as `owner/repo`. Leaf doesn't read your project's dependencies or choose a version from them. Topic coverage depends on the manual's index and links. If a name isn't listed, pass an HTTP or HTTPS link to the page, Markdown file or PDF. Pages that require JavaScript or a login may need `leaf browser <url>` instead.

### Audio

```sh
leaf play song.mp3
leaf play interview.m4a
leaf play daft punk one more time                   # the best match on YouTube Music
leaf play https://youtu.be/dQw4w9WgXcQ
leaf play https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT
```

Audio files play in the terminal: MP3, AAC and ALAC (`.m4a`, `.m4b`), FLAC, WAV, AIFF, CAF, Ogg Vorbis and Matroska audio (`.mka`). A live spectrum moves with the sound, and the whole track's waveform is the seek bar: click or drag it to jump. The title, artist and album come from the file's tags.

`leaf play` plays from the web: a YouTube, YouTube Music, SoundCloud or Bandcamp link, or words to search YouTube Music for. It needs [yt-dlp](https://github.com/yt-dlp/yt-dlp) and ffmpeg (`brew install yt-dlp ffmpeg`). Sound starts as soon as yt-dlp finds the track, while the track downloads to a temporary folder. Once it's downloaded, the waveform and captions show and seeking is instant. A kept track is copied into leaf's cache, and playing the same link or search again opens it without going online. `s` keeps the track or not, and the footer shows `kept` or `not kept`. Tracks start kept. A track that isn't kept is deleted when the player closes or switches tracks. Tracks are saved in `~/Library/Caches/leaf/audio` on macOS, or `~/.cache/leaf/audio` (`$XDG_CACHE_HOME`) on Linux, and the 60 most recent are kept. Spotify's audio only plays in Spotify's apps, so a Spotify song link plays the same song from YouTube Music, found by its title and artist.

On macOS 26 and later, captions show the phrase being spoken, with the word being said marked. They come from macOS's own speech recognition, on the device, read from the file a little ahead of playback. The first time, macOS may download the speech model for your language.

- `space` plays or pauses, `←/→` seek 5 seconds, `H`/`L` seek 30, `g` goes back to the start
- `]` goes round the speeds 1×, 1.5× and 2×; `[` and `>` step slower or faster, from 0.5× to 4×; `=` goes back to 1×. The pitch stays the same.
- `↑/↓` or the scroll wheel change the volume, `c` shows or hides captions, `?` all keys, `q` quits
- `t` opens the library beside the player: every saved track, newest first. `j/k` or `↑/↓` move, `enter` or a click plays the track, and `t` or `esc` closes it. Other keys still reach the player.

Every key can be rebound under `[keys.audio]` and `[keys.audio_library]` in `config.toml`; `leaf config keys` lists them.

### SQLite databases

Open a local SQLite file with `leaf data.db` or `leaf open data.sqlite3`. The sidebar groups regular tables under Tables and saved queries under Views. Press `t` or click **Hide sidebar** to collapse it. Press `Tab` to switch focus between the sidebar and grid. In a narrow pane, `t` opens a full-width list. Use `[` and `]` to switch tables, and `i` to inspect column types, defaults and primary keys. Browse 200 rows at a time with `-` and `+`. Use `/` to find text in the current batch and `y` to copy the selected cells.

Press `x` to open the SQL drawer. The first draft starts with a query for the current table, and `X` starts a fresh one. `ctrl+o` inserts the selected grid column's name. As you type, the drawer suggests SQL keywords, table names after `FROM` and `JOIN`, and the columns of tables you have opened. Press `tab` or `enter` to insert a suggestion, `up` and `down` to pick another, and `esc` to close the list. `ctrl+r` runs one read-only SQL statement and shows up to 200 result rows in the same grid. `esc` returns to the table. The current view refreshes as other programs commit changes. Press `L` to pause live refresh or `r` to refresh on demand. Rebind viewer actions and grid navigation under `[keys.db]`. Rebind text controls such as Enter and Backspace under `[keys.db_input]`. Run `leaf config keys` to see the defaults, or press `?` in the viewer to see your active bindings.

Try [bookshop.db](examples/bookshop.db) or [transit.sqlite3](examples/transit.sqlite3). The [database tour](examples/database-tour.md) has keys to try, join and aggregation queries, and a live refresh demo.

### PostgreSQL databases

Open a PostgreSQL URL with `leaf open 'postgresql://reader@db.example.com/catalog'`. Use `postgres://` or `postgresql://`. A password in the URL takes precedence over `PGPASSWORD`. Percent-encode characters such as `@` in a URL password. To keep the entire URL out of command arguments, set `DATABASE_URL` and run `leaf open --database-url`.

The connection verifies the TLS certificate and hostname by default. Use `sslrootcert=/path/to/ca.pem` in the URL or set `PGSSLROOTCERT` for a private CA. Use `sslmode=disable` for a trusted local connection. Use a read-only database role for shared or production databases.

PostgreSQL uses the same grid and SQL drawer. Leaf reuses the connection as you switch tables or move between 200-row batches. Press `r` to refresh the schema and active view, or `L` to turn on polling every five seconds. Remote polling starts paused.

### Reader fonts

Leaf uses your terminal font by default. In Rex, choose **Leaf: Reader Font…**
from the command palette and search the installed font families. Rex opens a
Leaf picker when its palette picker is unavailable or the reader is on a
remote host. From any terminal, use the same setting:

```sh
leaf font list
leaf font select "IBM Plex Serif"
leaf font select ibm-plex-serif
leaf font reset
leaf font --pick
```

The list marks your current choice, and it is saved for documents you open later on the same machine. `leaf font --pick` searches the fonts in the terminal and shows each one in open readers as you move to it. `enter` keeps it and `esc` puts the old one back. Open readers check for changes four times a second. Custom
fonts work in the reflowable reader when the terminal supports direct Kitty
graphics, including Rex and Ghostty. If the graphics or selected font are
unavailable, Leaf uses the terminal font. Code blocks and tables use the reader
font with each character in its terminal column, so their columns still line
up. Paragraphs with inline equations and original-layout pages keep their own
layout.

### Configuration

Run `leaf config path` to find the one file shared by all extensions. Settings don't install, enable or run anything. For example:

```toml
[extensions.clock]
timezone = "Asia/Kolkata"
format = "24h"
show_seconds = true
```

`leaf extension info clock` shows defaults. `leaf config check` checks installed extensions, including disabled ones, without starting them. An invalid `extensions.clock.format` stops Clock, not the reader. A table for an extension that isn't installed gets a warning and stays in the file.

The built-in sections below still work. You can also put their settings in `[extensions.reader]`, `[extensions.diff]`, `[extensions.git]`, `[extensions.plan]`, `[extensions.board]`, `[extensions.translate]` or `[extensions.sim]` (for `[simulator]`). Don't set the same key in both places. Keep `[keys.*]` and `[[agents]]` as they are. Older versions of Leaf don't know `[extensions.*]`. Update them before sharing this config.

Optional, at `$XDG_CONFIG_HOME/leaf/config.toml` (default `~/.config/leaf/config.toml`):

```toml
[simulator]
flat = true    # default false; draws a flat screen without downloading phone models
stay_awake = false          # keep an Android device awake while plugged in
turn_screen_off = false     # turn off the physical screen while mirroring
# screen_off_timeout = 600  # temporary device screen timeout in seconds
power_off_on_close = false  # turn the physical screen off when the pane closes
scrcpy_args = []            # extra scrcpy server settings, for example ["max_fps=30"]

[reader]
max_width = 100   # reading column width, default 76
max_image_rows = 60   # tallest an inline figure or equation gets, in rows, default 28
colorful_markdown = true   # terminal palette colors for heading levels and links, default false
hide_link_urls = true   # hide URLs printed after clickable link labels, default false

[translate]   # `w` shows the page translated, both languages, or the original. Off until this table is set and `w` is pressed; the first press says where the text goes before sending anything
to = "zh-TW"   # the language, as a code or in words. Shared: a command takes it as {to}
command = ["trans", "-b", ":{to}"]   # engine = "cmd", the default: markdown on stdin, translation on stdout
# engine = "openai-compatible"   # or a chat completions API instead of a command:
# model = "gpt-4o-mini"
# url = "https://api.openai.com/v1"   # the default; `/chat/completions` is added. Ollama: "http://localhost:11434/v1"
# key_env = "OPENAI_API_KEY"   # the name of the environment variable holding the key, never the key; leave it out for a server that needs none

[diff]
layout = "inline"   # "split" or "inline"; left out, a diff opens in the layout last used
wrap = false        # wrap long code lines when a diff opens, default false
auto_refresh = true # refresh open diffs in the background, default true

[outline]
width = 40   # the outline sidebar's width when it opens, 20 through 80, default 32

[links]
placement = "floating"   # where `leaf rex links` opens a cmd-clicked Markdown path: "beside" the focused pane (default), or "floating" over the window

[plan]
jump = "top"   # where ], [ and other block jumps in leaf plan leave the block: "top" of the screen, or "nearest" (default), scrolling the least
scrolloff = 3   # rows kept below the cursor as it moves down in leaf plan, at most half the screen, default 0

[board]
background = "#fff8e7"
foreground = "#26345b"

# Rebind keys. Each line names an action and one key or a list of them.
# Actions you leave out keep their keys; an empty list unbinds one.
[keys.reader]
quit = ["q", "ctrl+q"]
scroll_down = ["j", "down", "ctrl+e"]
pen = []

[keys.diff]
next_file = ["]", "n", "tab"]
reload = "R"        # rebind the default reload key, r

[keys.board]
tool_box = "R"

[keys.git]
stage = "s"
commit = "ctrl+k"

# Another keyboard layout: the characters it types, and the Latin keys in the same places.
[keys.layout]
"йцукенгшщзхъ" = "qwertyuiop[]"
"фывапролджэ" = "asdfghjkl;'"
"ячсмитьбю" = "zxcvbnm,."
```

`leaf board` uses the terminal's colors by default. Under `[board]`, set `background` or `foreground` to a hex color (`#RGB` or `#RRGGBB`). With only `background`, leaf picks black or white ink for contrast. With only `foreground`, it keeps the terminal background. The ink replaces near-black strokes and text. Other colors keep their hue and adjust to dark backgrounds. These settings apply to pictures and Braille dots, not the toolbar, status bar, saved board or exports.

`leaf config keys` prints each view's configurable actions and default keys, ready to copy. Text fields keep the characters you type unless you bind them directly to a shortcut.

Keys are written as `q`, `G`, `ctrl+d`, `alt+enter`, `shift+tab`, `space`, `enter`, `esc`, `tab`, `up`, `pagedown`, `home`, `f1` and so on. A key an action didn't have before is taken from any other action that had it, so each key does one thing; restating an action's defaults changes nothing. A reader color can't share a key with a `[keys.ink]` action, since ink keys come first while a stroke is picked. `?` lists the keys as you set them.

`[keys.layout]` makes the keys work while another keyboard layout is on. Each row gives the characters that layout types, then the Latin keys in the same places, in any number of rows. A typed character that no action is bound to then acts as its Latin key, in every view with a key table: with the rows above, `о` scrolls down as `j` does. A letter's capital acts as the shifted key of a US keyboard, so `Й` is `Q` and `Ж` is `:`; a row can place a capital elsewhere. Text you type, such as comments and find, stays as typed.

Add your own commands to `leaf git` with `[[git.commands]]`. Each shows under `:` and can have a key. `run` goes to `sh` in the worktree, with `{oid}`, `{branch}`, `{path}` and `{root}` replaced, quoted, for the selection. Leaf shows what it prints, or gives it the terminal with `terminal = true`:

```toml
[[git.commands]]
name = "open on GitHub"
run = "gh browse {oid}"
key = "ctrl+o"

[[git.commands]]
name = "log graph"
run = "git log --graph --oneline --all | less"
terminal = true
```

`leaf config check` reads the file as leaf would. A file that doesn't read stops the reader, `leaf diff`, `leaf review`, `leaf plan`, `leaf board` and `leaf pr` with a message naming the line. If it breaks while `leaf pr` is open, opening the Code tab shows the error instead and `leaf pr` stays as it was. A misspelled action lists the actions its table has, and a misspelled key says how to write one. `leaf config path` prints where the file is.

## Git workspace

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

### Review another revision

Press `m` to comment on a file or selection, `M` to read notes, `@` to ask a question and `S` to review the destination and send feedback. Sending a review records a checkpoint. Press `B` for a checkpoint without an agent. `R` shows what changed since the checkpoint, including full reversions. `enter` returns to the live change when one exists. Staging alone doesn't count as a revision. Checkpoints and drafts live in memory for the current session. A branch or HEAD change requires a fresh review.

Agents can run `leaf git handoff "Retry fix" --checks "cargo test passed"` in the target worktree. Add `--reply-to PANE` to suggest a return pane, and `--message "fix(retry): Stop after three tries"` to suggest a commit message. Leaf shows the task above the list, labels the checks as reported, and fills an empty commit draft with the message. Use `:` and search for `suggest` to request a commit proposal. The agent reads `leaf git status --json`, inspects `git diff` and pipes JSON into `leaf git propose`.

```json
{"groups":[{"message":"Limit retries","hunks":["ID from status"]}]}
```

IDs cover unambiguous hunks in modified, unstaged text files. Leaf scans up to 256 such files and 32 MiB of patches. Press `6` to inspect proposals and unassigned changes. Press `space` and confirm to stage one group. Previous staging stays in place. Handoff metadata and proposals are saved under Leaf's data directory for this worktree and branch. No agent or account is needed to use Git locally.

## Diffs

```sh
leaf diff                  # working tree against HEAD, including untracked files
leaf diff --staged
leaf diff --branch         # working tree, including untracked files, against the merge base
leaf diff main...HEAD
leaf diff changes.patch
leaf diff https://github.com/owner/repo/pull/12
```

Side-by-side by default; `i` switches to one column. `c` comments on a line or range, `ctrl+enter` sends it to your agent, `ctrl+g` posts it to GitHub. GitLab merge requests work too (via `glab` or `GITLAB_TOKEN`). `leaf comments --json` exports saved comments.

Press `/`, type text and press `enter` to search added, removed and context lines across all files, including folded ones. Search ignores case. Every match is highlighted. The current one is underlined and the footer shows its position, such as `2/5`. `n` and `N` jump to the next and previous match. `esc` clears the search and restores `n` and `N` to moving between files. With the outline open, `/` filters its entries instead.

Press `e` on a line in a local diff to open it in your editor. In Rex, Herdr and tmux, the editor opens to the right of Leaf in the same tab. The diff updates as you save. Quitting the editor closes its pane. In a plain terminal, the editor takes over until you quit it.

Leaf uses `$EDITOR`, then `$VISUAL`. If neither is set, Leaf looks for `vi`, then `nvim` (Notepad on Windows). If the editor is missing, Leaf shows an error and keeps the diff open. Try `EDITOR=nvim leaf diff` or `EDITOR="code --wait" leaf diff`. To bind the action to `x` instead of `e`, set `edit = "x"` under `[keys.diff]` in `config.toml`.

Leaf opens the working file at the new line number, even for staged changes and revision ranges. On a removed line, it uses the replacement or a nearby surviving line in the same hunk. An empty file opens at line one. Editing is unavailable for deleted files, patch files and remote reviews.

`W` toggles code line wrapping in both layouts, including in a pull request's Code tab. With wrapping off, `H` and `L` scroll sideways.

Press `r` to reload a diff, or rebind it with `[keys.diff] reload`. Leaf also checks for local changes about once a second. Set `[diff] auto_refresh = false` to refresh by key only. Automatic refresh waits while you're typing a comment or selecting lines. If a file with saved line comments changes, Leaf keeps the reviewed snapshot until you clear those comments.

## Pull requests and issues

```sh
leaf pr                    # your open PRs and issues
leaf pr 12
leaf pr owner/repo#12
```

Tabs for summary, timeline, comments, code and checks. Merge, approve, comment, close and re-run jobs from the terminal. Needs `gh` signed in.

In Rex, the tab and session picker show the open pull request's state: a spinner while checks run, an error when one fails, blocked when it conflicts with or is behind its base, and done when it's ready to merge. leaf reads the pull request again every 10 seconds, so the state follows CI.

### Forgejo

Forgejo does not require `gh`. In a Forgejo checkout, `leaf pr` lists that repository's pull requests and issues. `leaf pr 12` opens a pull request; a full `/pulls/12` or `/issues/12` link works from any folder. Browse the summary, timeline, comments and diff. Forgejo is read-only in Leaf, and its checks are not loaded yet. Press `o` to open the item in your browser.

Leaf recognizes `codeberg.org` without setup. For a self-hosted Forgejo, set `FORGEJO_HOST` to its HTTPS origin, including the port if needed. Installations under a URL subpath are not supported. HTTPS uses your system's trusted certificates. `FORGEJO_TOKEN` is optional for public repositories. For private repositories, set it to a token with `read:repository` and `read:issue` access. Leaf sends it only to the exact configured origin (or `https://codeberg.org` if `FORGEJO_HOST` is unset).

```sh
export FORGEJO_HOST=https://forge.example.org
leaf pr https://forge.example.org/owner/repo/pulls/12
leaf pr https://forge.example.org/owner/repo/issues/7
leaf diff https://forge.example.org/owner/repo/pulls/12
```

`leaf diff` and the Code tab try `fj` first, then the Forgejo API. `fj` can use its own login to fetch a diff, but the PR and issue pages use the API and don't read `fj`'s login.

## Whiteboard

```sh
leaf board [file.excalidraw]
```

An Excalidraw-compatible board in the terminal. `@` asks your agent, which draws by editing the file; its changes appear live. `E` exports SVG and PNG. In Rex, **Leaf: Open Whiteboard** in the command palette starts one in the pane's folder.

If the file changes on disk while you edit, leaf keeps that file and switches to a separate `.excalidraw` draft beside it. The footer names the draft, and leaf prints its path when you quit. If the draft can't be written, make the board's folder writable and press `q` to retry and quit.

## Design canvas

```sh
leaf design new hero.leaf     # tokens and two starter artboards
leaf design hero.leaf         # open the canvas (macOS)
```

Your agent writes designs as `.leaf` files: plain HTML and CSS, with design tokens in `<style data-leaf-tokens>` and each screen in a `<leaf-artboard id="…" width="…">`. Artboards with the same `group` sit in one row, so several takes line up side by side. `leaf design` opens them on a canvas pane, beside the agent when the agent runs it. The canvas reloads when the file changes.

Scroll to zoom at the pointer, drag to pan, `+` and `-` to zoom, `0` to fit everything and `]` to step through artboards. Click a layer to inspect its size, spacing, colors and the tokens behind them; `i` shows its CSS rules. `esc` selects the parent, `enter` the first child and `tab` the next sibling. `c` opens a comment box on the selected layer: `enter` saves, `shift+enter` or `alt+enter` starts a new line and `esc` cancels. `S` sends every new comment to the agent in one message, with each layer's selector, HTML and styles. `?` lists every key.

The title, zoom, layer details, comment box and messages are terminal text, in your terminal's font and theme. The canvas is see-through: the terminal's own background shows behind the artboards.

`leaf design check` lists artboards, tokens and problems, `leaf design tree` outlines an artboard's layers, `leaf design comments` prints the comments, and `leaf design shot` saves artboards as PNG (macOS). Scripts in a design don't run.

## Choose an agent for questions

Run `leaf agents` or **Leaf: Choose Agent…** in Rex. **Any agent pane**
finds an open agent automatically, including Antigravity (`agy`).

Add other CLIs by executable name in `~/.config/leaf/config.toml`. For example,
add this if `fx` on your machine is the coding agent.

```toml
[[agents]]
name = "fx"
start = ["fx", "{prompt}"]
```

Leaf detects configured agents in open Rex, tmux and Herdr panes. The picker
looks up the executable in `start` when configured and uses `name` for entries
without `start`. In Rex, if a selected agent has no open pane, Leaf can run
its `start` command in a new split. The first item is the
executable. Leaf replaces `{prompt}` in the remaining arguments with the
question and its context, keeping each argument intact. Leave out `start`
to send only to an open pane for a custom agent. A built-in such as `agy`
keeps its launch command unless you supply a new `start` command.

## Margin: review your agent's plans and changes

The [coding agent review guide](https://leaf.dipxsy.app/review-coding-agent-plans) walks through setting up plan hooks, sending a verdict and reviewing the resulting Git diff.

```sh
leaf agent setup           # install skills and plan hooks for agents found here
leaf plan plan.md
leaf review --branch
```

Your agent hands you a plan or a diff, you leave notes on lines, blocks or files, and `S` sends one review back as its next message. In `leaf plan`, Mermaid diagrams are drawn in place: `c` on a diagram comments on its source lines, `m` switches them to their source to comment on single lines, and `o` opens one in the reader to zoom. Hooks are installed for Claude Code, Codex, Cursor, Grok Build, Antigravity and Pi; OpenCode uses the skills. When an agent opens a review it appears in a pane beside it (needs Rex, tmux or Herdr).

## Rex

```sh
leaf rex install
```

Adds Leaf to Rex's command palette (`cmd+shift+p`, or `ctrl+shift+p` on Windows): open documents, look up documentation with **Leaf: Open Docs…**, review diffs, browse PRs, pick an agent and control reading aloud. Remote sessions work too. On Windows the plugin goes in `%AppData%\rex`, beside Rex's `init.lua`.

**Panes come back after a restart.** Leaf tells Rex how to open each view again with Program Resume (OSC 7577). When the Rex server restarts, a reader, diff, pull request, Git workspace, whiteboard, docs page, design canvas, simulator or community command comes back in its pane. A document opens on the page you left. Bare `leaf board` comes back as the board it created, and the home screen as the document you picked from it. Quitting a view clears the report, so a pane you closed stays closed. `leaf review`, `leaf plan` and agent commands never come back, since the agent that waited for them is gone. Commands that change something, such as `leaf upgrade` or `leaf extension install`, don't either. Pipes, Postgres URLs and `--database-url` are never reported. `leaf rex install` adds Rex trust rules for the common shapes: `leaf`, `leaf <file>`, `leaf open <file>`, `leaf diff`, `leaf pr [number]`, `leaf git [path]`, `leaf board <file>` and `leaf docs --here <query>` for queries of up to four words made of letters, digits and `_ . - @ : /`. A `./` or `../` path is reported from the root, so it matches too. Add your own `resume.trust` rule for others. To leave them out, add `resume = false` to the `setup` call in the block `leaf rex install` wrote, such as `setup({ bin = { "/usr/local/bin/leaf" }, resume = false })`. Updates and `leaf rex install` keep it.

**Leaf: Manage Extensions…** opens the manager in a pane. Each enabled community command on the client gets its own action, such as **Leaf: Clock**. Disable or remove it to hide the action. **Leaf: Run Extension…** lists enabled community commands on the session host. In a remote session a direct action runs that ID on the host, using its installed program and configuration. Use the picker for commands installed only on the host. These actions never install Leaf or transfer a program from your computer.

**In a session on a remote host,** **Open Browser** and **Open Simulator…** run on the host and show in your pane, since the terminal draws them. The simulator's host must be a Mac. Run `leaf sim install` for 3D phone models or use flat mode. **Open Simulator…** there lists no devices in the palette: leaf asks in the pane, by number, when the host has more than one simulator. Run `leaf sim open` on the host to do the same by hand. A client that isn't a Mac still offers **Open Simulator…** for such sessions. On a Windows client, **Ask Agent About Selection** is `shift+ctrl+a`; `ask_key` in `setup` changes it.

**Markdown links.** Leaf includes the Leaf Links helper app for macOS 13 or later. Leaf prepares it during install or update, or on first use after a Homebrew or Cargo install. Run `leaf rex links on` to make it the default Markdown app and open Markdown paths you `cmd`-click in Rex beside the focused pane in the current local session. The next successful preview replaces the previous one. macOS may ask for permission to let Leaf Links read the active Rex session. Files open in the previous Markdown app when Rex isn't in front or Leaf can't open a preview. `leaf rex links off` restores the previous default if Leaf Links is still the default. With `[links] placement = "floating"` in the configuration, the preview opens in a floating pane over the window and takes the focus. `q` closes it, and Rex's **Float Pane** (`alt+cmd+enter`) docks it into the layout.

**Open Browser** (or `leaf browser [url]`) launches [Terminal Browser](https://terminal-browser.com/) when it's installed. The Rex action opens it beside the focused pane. From the shell, Leaf opens it in the current pane. Terminal Browser has Chromium tabs, DevTools and page actions through `terminal-browser action`.

Leaf offers to install Terminal Browser after an interactive install or upgrade. If you decline, Leaf remembers your choice and shows `leaf browser setup` so you can ask again. When Terminal Browser is installed, Leaf skips the prompt and shows `leaf browser` to open it. If the installer can't ask, Leaf offers on the first interactive browser launch.

In a Rex pane opened by `leaf browser`, press `ctrl+g`, click the React Grab icon, or choose **Send to agent** from the page menu. Hover to see the outline, then select an element. Leaf opens a question box at the bottom of the browser pane. Press Enter to send the question and element context to the agent chosen under **Leaf: Choose Agent…**, or Esc to cancel.

On macOS 13+, `leaf browser --webkit [url]` opens Leaf's built-in browser. Leaf also uses WebKit when Terminal Browser is missing. Its start page lists local dev servers. The browser runs off screen and the terminal draws it with Kitty graphics, bar, dialogs and all. It shows on iPhone and iPad in Rex too, and stays put through Mission Control and session switches. Only rows of the pane the terminal hasn't seen are sent, so a scroll sends the rows that come into view. It also works in Ghostty, kitty and WezTerm, outside tmux.

In WebKit, click, scroll, type and paste as in Safari. Its `cmd` shortcuts work when the terminal passes `cmd` on: `cmd+l` address, `cmd+r` reload, `cmd+[` and `cmd+]` back and forward, `cmd+f` find, `cmd+=`, `cmd+-` and `cmd+0` zoom, `shift+cmd+c` point, `cmd+w` close. For the `cmd` keys a terminal keeps for itself, and terminals that don't report `cmd`:

| Key | Does |
| --- | --- |
| `ctrl+l` | type an address, `localhost:3000` or search words |
| `ctrl+r` | reload |
| `alt+left`, `alt+right` | back, forward |
| `ctrl+f` | find on the page |
| `alt+p` | point at part of the page to ask your agent about it |
| `alt+a`, `alt+c`, `alt+x`, `alt+z` | select all, copy, cut, undo |
| `alt+=`, `alt+-`, `alt+0` | zoom |
| `ctrl+q`, `ctrl+c` | close |

Change these under `[keys.browser]`. Copying puts the text on the clipboard of the device you're on, phone included. `<select>` menus and right-click menus open as lists over the page. A page's alerts, confirmations and prompts, and its requests to upload files, open as dialogs in the pane; uploads take a path on the Mac.

To point at UI, press `alt+p` (or the pointer button in the bar), click elements with [React Grab](https://github.com/aidenybai/react-grab), type a question in the card at the bottom and press `enter`. It goes to your agent.

`leaf browser --overlay [url]` opens the earlier browser instead: a native window floating over the Rex pane, on the Mac only. **Minimal Address Bar** in the palette hides its address strip.

A blank WebKit pane? Run it with a log and attach the file to an issue. Use `LEAF_BROWSER_LOG=/tmp/leaf-browser.log leaf browser --webkit https://example.com`. The log records what Leaf found out about the terminal, the size it asked for, how the page was captured, and which frames were sent and drawn. Runs are appended to the same file.

**Open Simulator…** in Rex asks for iOS or Android, then opens one of that platform's installed simulators on a 3D phone in a pane on macOS 13 or later. A sole device opens directly. If several are installed, choose one from the picker, which lists running devices first. A failed launch leaves its error in the pane. Scroll or press `cmd+=` and `cmd+-` to zoom the phone. The floating window also supports pinch-to-zoom. Hold Option while scrolling to rotate it. Run `leaf sim install` or pick **Install Simulator…** in Rex, then choose **iPhone (iOS)** or **Android** to download that platform's models and enable the pane. For scripts, use `leaf sim install --platform ios --yes` or `leaf sim install --platform android --yes`. Use `leaf sim open --2d` (also `--flat`) or set `[simulator] flat = true` to open a flat screen without downloading models. Set `[simulator] enabled = true` to enable the Rex palette entry without running the installer. The Duo stays on its cover screen in flat mode.

On a Mac with scrcpy installed, Leaf uses it to mirror connected Android devices. Pass `--stay-awake`, `--turn-screen-off`, `--screen-off-timeout <seconds>`, `--power-off-on-close`, or `--scrcpy-arg <key=value>` to `leaf sim open`. These options apply when the pane uses scrcpy. Leaf keeps control of the server settings that its connection depends on.


- **iOS** uses Xcode and lists the iPhone Duo, iPhone 18 Pro Max and iPhone 17 Pro Max. Press `cmd+f` to fold or open the Duo.
- **Android** uses Android Emulator and SDK Platform-Tools. Install both in Android Studio's SDK Manager and create a phone in Device Manager. Set `ANDROID_HOME` if your SDK is outside `~/Library/Android/sdk` and its tools are outside your PATH. Leaf draws the emulator on a Galaxy S26 Ultra. Leaf streams the display from the emulator's local gRPC service, which it turns on with a token when it starts the emulator. Leaf uses ADB screen capture at a few frames a second if gRPC is unavailable or Android can't hide its own rounded corners from the stream. ADB handles input on both.

Run `leaf sim list` to find a device ID, then `leaf sim open <id>` in a Rex pane. Leaf draws the phone in the terminal with Kitty graphics, so Rex keeps focus and handles its pane shortcuts. Large panes scale the live picture to keep it responsive. Use `leaf sim open --overlay <id>` for the floating window. Android IDs start with `android-`. Leaf starts an Android emulator without a separate window. Closing the pane stops the emulator, including one that was already running.

Agents use `leaf sim snapshot` to read accessibility elements and `leaf sim tap @e3`, `fill`, `scroll`, `wait` and `launch` to drive either platform. The same commands also work on a booted device outside Rex. See `leaf sim help` and the `leaf-sim` skill.

### 3D models

Run `leaf open model.glb` in a Kitty graphics terminal such as Ghostty or kitty outside tmux. It works on Linux and macOS 13 or later. On macOS, the same command also works in a local Rex pane, and Rex lists models under **Leaf: Open Document…**. Drag or use the arrow keys to orbit, shift-drag to pan, and scroll or press `+` / `-` to zoom. Press `0` to fit the model, `w` to toggle wireframe, and `esc` to return to the shell.

The bundled Assimp importer reads GLB, glTF, FBX, OBJ, STL, PLY, 3MF, and [other formats](https://github.com/assimp/assimp/blob/v6.0.6/doc/Fileformats.md). Linux draws static triangle meshes with material colors and base-color textures in software. On macOS, Leaf also uses the system importers for formats such as USDZ, Alembic, and SceneKit files. Keep textures and other sidecar files with the model. Use `leaf open --model FILE` for ambiguous or extensionless files.

### With Amber

With [Amber](https://github.com/rawnly/amber) installed, add Leaf to your Rex config instead:

```lua
-- leaf palette state: idle

local amber = dofile(os.getenv("HOME") .. "/.local/share/rex/amber/amber.lua")

amber.setup({
  plugins = {
    {
      "DeepanshuMishraa/leaf",
      main = "leaf",
      -- Installs the leaf release matching this checkout, like the install script above.
      build = [[LEAF_VERSION=$(awk -F'"' '/^version/ {print $2; exit}' Cargo.toml) sh site/public/install.sh]],
    },
  },
})
```

Run `amber install`: it clones the plugin, installs the matching `leaf` command and reloads Rex. `amber update` keeps both in step. Loading the config alone does not install.

Add `-- leaf palette state: idle` at the top of your Rex `init.lua` if you already use Amber with Leaf. Leaf updates that comment and reloads Rex as documents and diffs open or close. Ask Agent About Selection appears while a document or diff is open, and reading actions appear while a document is open.

- Already ran `leaf rex install`? Run `leaf rex uninstall` first, or the palette lists Leaf twice.
- Installed leaf with Homebrew? Leave out `build` and update it with `brew upgrade`.
- leaf not on the default path (`~/.local/bin`, `~/.cargo/bin`, Homebrew)? Pass its location: `opts = { bin = { "/path/to/leaf" } }`.

## Development

```sh
cargo test
cargo clippy
cargo check --locked --no-default-features --features packages --bins
```

See [Building and publishing extensions](extensions/README.md#building-leaf) for the separate programs, release checks and catalog signing setup.

To compare two release binaries on Linux, run this from the repository root with Python 3:

```sh
python3 .github/bench.py ./before ./after --runs 5 --json measurements.json
```

The script alternates binaries and starts each run with a fresh home. It reports medians for time to the first frame in a 130 by 42 terminal, time from key presses to the resulting frames, CPU time through exit and peak resident memory. For board export, it times the whole command. It leaves the file cache warm. Use `--cases code,find,sheet` to run a subset. Add `--stress` for a 1 GiB log. Older builds need about 4 GiB of free memory for that case.

Pull requests build on Linux and Windows. When dependencies change on `main`, CI compiles them for pull requests, tests and all five release targets. It checks the caches twice a week for Rust updates and expired entries. If a cache is missing, Cargo builds from source.

To release: bump `version` in `Cargo.toml`, `package.nix` and the `ver` badge in `site/public/index.html`, add notes to `CHANGELOG.md` (the tests require them), run `cargo check`, commit, and push a matching tag (`git tag v0.12.0 && git push origin v0.12.0`). The workflow runs the tests, builds and runs all five packages, publishes the release and updates the Homebrew tap. The site deploys with `cd site && wrangler deploy`.
