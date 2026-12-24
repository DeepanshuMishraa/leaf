# Extensions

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

## Community extensions

`leaf extension list` checks the signed catalog. Use `--offline` to read its last verified copy or `--json` for scripts. `leaf extension info clock` shows the author, source, supported platforms, checksum and settings. `leaf extension install clock` asks before downloading the program. **Community programs run as you, not in a sandbox.** Check the source first. A signature and checksum verify the listing and download, not what the program does.

If Leaf reports a damaged catalog cache, run `leaf extension list --repair`. It downloads and verifies the catalog before replacing the unreadable copy. It still rejects an older revision or a changed release when the cached signature is valid. Repair doesn't install or update any program.

Installing Clock adds `leaf clock` to `leaf --help` and **Leaf: Clock** to the Rex palette. Try it from this checkout without a catalog on macOS or Linux. It needs time zone data and Python 3.9 or later at `/usr/bin/python3` or `/bin/python3`. Leaf doesn't search your shell's `PATH`.

```sh
leaf extension check ./extensions/community/clock
leaf extension install ./extensions/community/clock
leaf clock --timezone Asia/Kolkata
```

The optional `ytdl` example downloads a YouTube video as mp4 or mp3, whole or a clip. It needs Python 3.9 or later, yt-dlp and ffmpeg, which it looks for in `/opt/homebrew/bin`, `/usr/local/bin`, `~/.local/bin` and `/usr/bin`. It saves to `~/Downloads` unless you set `output_dir` under `[extensions.ytdl]`. **Leaf: Ytdl** asks for the URL, start, end and format in the Rex palette.

```sh
leaf extension install ./extensions/community/ytdl
leaf ytdl --url https://youtu.be/jNQXAC9IVRw --start 0:02 --end 0:06 --format mp3
```

`leaf extension run` opens a picker. `leaf extension run clock` still works. `q` closes the view. An installed command takes precedence over a file with the same name. Use `leaf open clock` or `leaf ./clock` for the file. Use `leaf open ./extensions` for a path named `extensions`.

`leaf extension update clock` checks for a listed release. For a local install, install the folder again instead. `leaf extension rollback clock` switches to the previous verified copy; `leaf extension remove clock` removes both copies and keeps your settings.

A new Leaf release can reserve a name that one of your extensions already uses. The built-in command takes the name, and `leaf extension list` shows the extension as `blocked`. Your other extensions keep working. `leaf extension remove <name>`, with the blocked extension's name, removes it and leaves the built-in command. If the name is a built-in feature, such as `board`, that feature then reads `[extensions.board]`, so delete any settings there that were for the extension. Leaf refuses a new extension with a reserved name.

If Leaf saves an install or removal but can't delete an old program, close any panes still using it and run `leaf extension cleanup`. This retries only pending deletions. It keeps the active and rollback copies.

To build a command with a coding agent, run `leaf agent setup` to install the [leaf-extensions skill](../skills/leaf-extensions/SKILL.md), or `leaf agent skill leaf-extensions` to print it. The skill walks through a working command, settings, local checks and a catalog submission.

To contribute a command, see [Writing an extension](../extensions/README.md). A pull request adds a folder under `extensions/community/`. Publication makes it discoverable, not preinstalled. A build without a catalog verification key still supports local folders and built-ins.
