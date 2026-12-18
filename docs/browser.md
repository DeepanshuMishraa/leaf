# Browser

**Open Browser** (or `leaf browser [url]`) launches [Terminal Browser](https://terminal-browser.com/) when it's installed. The Rex action opens it beside the focused pane. From the shell, Leaf opens it in the current pane. Terminal Browser has Chromium tabs, DevTools and page actions through `terminal-browser action`.

Leaf offers to install Terminal Browser after an interactive install or upgrade. If you decline, Leaf remembers your choice and shows `leaf browser setup` so you can ask again. When Terminal Browser is installed, Leaf skips the prompt and shows `leaf browser` to open it. If the installer can't ask, Leaf offers on the first interactive browser launch.

In a Rex pane opened by `leaf browser`, press `ctrl+g`, click the React Grab icon, or choose **Send to agent** from the page menu. Hover to see the outline, then select an element. Leaf opens a question box at the bottom of the browser pane. Press Enter to send the question and element context to the agent chosen under **Leaf: Choose Agent…**, or Esc to cancel.

`leaf open --browser report.pdf` opens a local file in the browser, keeping its page layout. To open every local PDF or HTML file this way, set `pdf = "browser"` or `html = "browser"` under `[reader]` in `config.toml`, and `leaf open --reader <file>` reads one in the reader again. See [Reading](reading.md).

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
