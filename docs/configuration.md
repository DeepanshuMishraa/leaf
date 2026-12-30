# Configuration

Run `leaf config path` to find the one file shared by all extensions. Settings don't install, enable or run anything. For example:

```toml
[extensions.clock]
timezone = "Asia/Kolkata"
format = "24h"
show_seconds = true
```

`leaf extension info clock` shows defaults. `leaf config check` checks installed extensions, including disabled ones, without starting them. An invalid `extensions.clock.format` stops Clock, not the reader. A table for an extension that isn't installed gets a warning and stays in the file.

The built-in sections below still work. You can also put their settings in `[extensions.reader]`, `[extensions.diff]`, `[extensions.git]`, `[extensions.plan]`, `[extensions.board]`, `[extensions.translate]` or `[extensions.sim]` (for `[simulator]`). Don't set the same key in both places. Keep `[keys.*]` and `[[agents]]` as they are. Older versions of Leaf don't know `[extensions.*]`. Update them before sharing this config.

`leaf config translate` prints a `[translate]` table to copy. If you write the key itself in `translate.key`, remove it before you share or commit the file.

Optional, at `$XDG_CONFIG_HOME/leaf/config.toml` (default `~/.config/leaf/config.toml`):

```toml
[simulator]
flat = true    # default false; draws a flat screen without downloading 3D models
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
pdf = "browser"    # "reader" (default) reflows a PDF to fit the terminal; "browser" opens it in `leaf browser` with its page layout
html = "browser"   # the same for .html, .htm, .xhtml and .xht files

[translate]   # `w` shows the page translated, both languages, or the original. Off until this table is set and `w` is pressed; the first press says where the text goes before sending anything
to = "zh-TW"   # the language, as a code or in words. Shared: a command takes it as {to}
command = ["trans", "-b", ":{to}"]   # engine = "cmd", the default: markdown on stdin, translation on stdout
# engine = "openai-compatible"   # or a chat completions API instead of a command:
# model = "gpt-4o-mini"
# url = "https://api.openai.com/v1"   # the default; `/chat/completions` is added. Ollama: "http://localhost:11434/v1"
# key = "$OPENAI_API_KEY"   # the key itself, or $NAME to read an environment variable; leave it out for a server that needs none. `key_env = "NAME"` is the older way and still works

[diff]
layout = "inline"   # "split" or "inline"; left out, a diff opens in the layout last used
wrap = false        # wrap long code lines when a diff opens, default false
auto_refresh = true # refresh open diffs in the background, default true
scrolloff = 0       # rows kept above and below the cursor in diffs, at most half the screen, default 0
ribbons = false     # join the two sides of each change in split diffs with curved bands; needs Kitty graphics and 96 columns, default false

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
