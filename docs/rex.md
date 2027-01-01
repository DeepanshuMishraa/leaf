# Rex

```sh
leaf rex install
```

Adds Leaf to Rex's command palette (`cmd+shift+p`, or `ctrl+shift+p` on Windows): open documents, look up documentation with **Leaf: Open Docs…**, review diffs, browse PRs, pick an agent and control reading aloud. Remote sessions work too. On Windows the plugin goes in `%AppData%\rex`, beside Rex's `init.lua`.

If you installed `github:DeepanshuMishraa/leaf` with mise, run `leaf` after `mise upgrade`. Leaf updates the plugin and replaces an old version path in `init.lua`, even if `mise prune` already removed that version. It uses mise's `global` or `latest` link when it points to the running Leaf.

If you share `init.lua` across Macs or Linux machines, run `leaf rex install` once on each machine to put the plugin beside the config. The block uses `os.getenv("HOME")` for paths under your home directory, so the same layout works with different usernames.

## Leaf blocks

Run `leaf rex install` on the session host. On macOS and Linux with [Rex's external block API](https://www.superlogical.com/rex/changelog) (tested with Rex Server 1.1.0-preview.5), `rex block types` lists `app.dipxsy.leaf`. Use the palette or run `leaf` as usual. At a shell prompt the view opens over the pane and closing it returns you to the shell. A palette action replaces an open reader or diff, but opens beside a busy pane.

From a shell in Rex, try these in a Leaf checkout:

```sh
b=$(rex block new app.dipxsy.leaf.open '{"args":["examples/code.md"],"cwd":"'"$PWD"'"}')
rex block call -b "$b" leaf_context
rex block call -b "$b" reader_command '{"command":"stop"}'
rex capture -b "$b" --trim
rex block call -b "$b" reader_command '{"command":"quit"}'
```

`cwd` is an absolute directory on the host. `args` are the words after the view name, not a shell command. `open` without arguments shows Home. It also handles books, pictures, office files, tables, databases, audio and models. Other views include `docs` (use `["--here","rust"]`), `board`, `git`, `diff`, `pr`, `mr`, `plan`, `review`, `design`, `browser`, `sim`, `play`, `sponsors`, `agents`, `font`, `voices` and `extension`. Leaf uses `preview` and `question` for Markdown links and browser selections.

Rex owns the block, keyboard and mouse input, dimensions and lifetime. Its external plugins draw on a terminal surface. Leaf runs the same viewer on a private tty, without a shell. A graphics-capable client is still needed for pictures and canvases. `rex capture` shows text, not those graphics. With no client attached, size the block first, for example `rex block call -b "$b" resize '{"columns":100,"rows":30}'`.

`leaf_context` reports the view, directory and active reader. `reader_command` accepts `play`, `stop`, `next`, `previous`, `faster`, `slower`, `voices`, `voice NAME`, `ask [QUESTION]` and `quit`. Only `ask` and `quit` apply to a diff.

Rex restores eligible blocks from their options and Leaf's latest snapshot. This keeps the file picked from Home and the path a new board chose. Agent reviews, community commands, temporary panels and database connections with credentials are not replayed. Use the foreground `leaf` command for private arguments such as `--database-url`, not a block's saved options. Set `resume = false` in `setup` to turn off block restoration.

## Terminal fallback

On older Rex versions, on Windows or when the host doesn't offer the requested Leaf block, the palette uses terminal panes. Commands in other terminals, scripts and redirected input or output still work as before.

On a remote host, Rex looks for `leaf` on `PATH` and in `~/.cargo/bin`. If it finds neither, opening a document or diff uses `cargo install leaf-reader` from the host's configured registry. That version may be older. Set `LEAF_REX_INSTALL_SOURCE` in the remote host's environment to choose how to install:

- `registry` (default) uses only the configured Cargo registry. Rex does not try GitHub if installation fails.
- `github-first` uses `curl` to find the latest published GitHub release and asks Cargo to build that tag with `--locked`. If that fails, Rex tries the registry.
- `none` requires you to install Leaf on the host first.

**Panes come back after a restart.** Leaf tells Rex how to open each view again with Program Resume (OSC 7577). When the Rex server restarts, a reader, diff, pull request, Git workspace, whiteboard, docs page, design canvas, simulator or community command comes back in its pane. A document opens on the page you left. Bare `leaf board` comes back as the board it created, and the home screen as the document you picked from it. Quitting a view clears the report, so a pane you closed stays closed. `leaf review`, `leaf plan` and agent commands never come back, since the agent that waited for them is gone. Commands that change something, such as `leaf upgrade` or `leaf extension install`, don't either. Pipes, Postgres URLs and `--database-url` are never reported. `leaf rex install` adds Rex trust rules for the common shapes: `leaf`, `leaf <file>`, `leaf open <file>`, `leaf [open] --browser <file>`, `leaf [open] --reader <file>`, `leaf diff`, `leaf pr [number]` or `leaf mr [number]`, `leaf git [path]`, `leaf board <file>` and `leaf docs --here <query>` for queries of up to four words made of letters, digits and `_ . - @ : /`. A `./` or `../` path is reported from the root, so it matches too. Add your own `resume.trust` rule for others. To leave them out, add `resume = false` to the `setup` call in the block `leaf rex install` wrote, such as `setup({ bin = { "/usr/local/bin/leaf" }, resume = false })`. Updates and `leaf rex install` keep it.

**Leaf: Manage Extensions…** opens the manager in a pane. Each enabled community command on the client gets its own action, such as **Leaf: Clock**. Disable or remove it to hide the action. **Leaf: Run Extension…** lists enabled community commands on the session host. In a remote session a direct action runs that ID on the host, using its installed program and configuration. Use the picker for commands installed only on the host. These actions never install Leaf or transfer a program from your computer. A command whose manifest lists `[[prompts]]`, such as **Leaf: Ytdl**, asks them in the palette first and runs with the answers. While a community command runs, its tab shows it working, with its progress when it sends one, then done or failed.

**In a session on a remote host,** **Open Browser** and **Open Simulator…** run on the host and show in your pane, since the terminal draws them. The simulator's host must be a Mac. Run `leaf sim install` for 3D device models or use flat mode. **Open Simulator…** there lists no devices in the palette: leaf asks in the pane, by number, when the host has more than one simulator. Run `leaf sim open` on the host to do the same by hand. A client that isn't a Mac still offers **Open Simulator…** for such sessions. On a Windows client, **Ask Agent About Selection** is `shift+ctrl+a`; `ask_key` in `setup` changes it.

**Markdown links.** Leaf includes the Leaf Links helper app for macOS 13 or later. Leaf prepares it during install or update, or on first use after a Homebrew or Cargo install. Run `leaf rex links on` to make it the default Markdown app and open Markdown paths you `cmd`-click in Rex beside the focused pane in the current local session. The next successful preview replaces the previous one. macOS may ask for permission to let Leaf Links read the active Rex session. Files open in the previous Markdown app when Rex isn't in front or Leaf can't open a preview. `leaf rex links off` restores the previous default if Leaf Links is still the default. With `[links] placement = "floating"` in the configuration, the preview opens in a floating pane over the window and takes the focus. `q` closes it, and Rex's **Float Pane** (`alt+cmd+enter`) docks it into the layout.

## With a declarative Rex config

If Home Manager or another tool owns Rex's `init.lua`, run `leaf rex install --plugin-only` to install or update the plugin beside it without changing the config. The `plugins/leaf` directory must be writable. Load the plugin from your own config (adjust the paths if needed):

```lua
local home = os.getenv("HOME")
dofile(home .. "/.config/rex/plugins/leaf/init.lua").setup({ bin = { home .. "/.local/bin/leaf" } })
```

Leave out Leaf's managed-block markers and the `-- leaf palette state:` comment so Leaf does not try to write palette state into your config. Run the same command after updating Leaf, and restart Rex if the palette still shows the old actions.

## With Amber

With [Amber](https://github.com/rawnly/amber) installed, add Leaf to your Rex config instead:

```lua
-- leaf palette state: idle

local amber = dofile(os.getenv("HOME") .. "/.local/share/rex/amber/amber.lua")

amber.setup({
  plugins = {
    {
      "DeepanshuMishraa/leaf",
      main = "leaf",
      -- Installs the leaf release matching this checkout, like the install script.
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
