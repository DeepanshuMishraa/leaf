# Writing an extension

An installed extension adds a command and a Rex action. For example, `hello` adds `leaf hello` and **Leaf: Hello**. It can print a report once or keep updating the view. Write it in any language that can read and write JSON. You don't need Rust, a Leaf fork or a Rex plugin.

The [Clock example](community/clock/) uses Python 3.9+ and the system time zone database. Check the interpreter it will use with `env PATH=/usr/bin:/bin python3 --version`. Clock isn't part of a default install. The [built-in extensions](builtin/) are different: they ship with Leaf, can open files and can use native views.

Working with a coding agent? `leaf agent skill leaf-extensions` prints the [authoring guide](../skills/leaf-extensions/SKILL.md). `leaf agent setup` installs it with the other skills.

## Try a local command

Create a folder named `hello` with these two files. `hello/extension.toml`:

```toml
id = "hello"
version = "1.0.0"
api = 1
author = "Example team"
description = "Greet someone by name. Needs Python 3."
executable = "hello.py"

[settings.name]
type = "string"
default = "world"
description = "Who to greet when no name is given."
```

`hello/hello.py`:

```python
#!/usr/bin/env python3
import json
import sys

request = json.loads(sys.stdin.readline())
name = " ".join(request["args"]) or request["settings"]["name"]
print(json.dumps({"text": f"Hello, {name}!"}), flush=True)
```

On Linux or macOS:

```sh
chmod +x hello/hello.py
leaf extension check ./hello
leaf extension install ./hello
leaf hello
leaf hello Ada
```

`check` validates the manifest and executable and prints the checksum and example settings. `install` copies the executable, not the entire folder. Neither runs it. Run `install ./hello` again to try a change. `leaf extension rollback hello` swaps the current and previous copies. `leaf extension remove hello` removes the managed copies, not your source or settings.

`leaf hello` and `leaf extension run hello` pass the same arguments and settings. `leaf open hello` reads a file instead. `leaf open extensions` opens the manager. Disabling a command hides it from help, Rex and the run picker. Enabling it brings it back.

In the file printed by `leaf config path`:

```toml
[extensions.hello]
name = "Ada"
```

`leaf config check` checks the values without calling your program. `leaf extension info hello --offline` prints the defaults. No table is required. The host applies defaults and then the person's overrides. Give explicit arguments priority in your program.

## API 1

Leaf starts the installed executable directly in its own directory. It writes one UTF-8 JSON line to stdin, then closes stdin. There are no command-line arguments. For example, `leaf hello Ada Lovelace` with default settings sends:

```json
{"api":1,"args":["Ada","Lovelace"],"settings":{"name":"world"}}
```

Write one JSON object per line to stdout. Flush each line. Each `text` replaces the whole view. A single `error` ends the command.

```json
{"text":"Hello, Ada Lovelace!"}
```

```json
{"error":"Choose a name with `leaf extension run hello NAME`."}
```

- A `text` line can also carry `progress`, an integer from 0 to 100, such as `{"text":"Downloading","progress":42}`. In a Rex pane Leaf reports the view as working with that progress, then done when the program exits successfully or error when it fails. Rex shows it on the tab, in the sidebar's activity and in notifications. The first nonblank line of the latest `text` is the status message.
- Each request and each output line can hold up to 64 KiB before the newline. Send the first snapshot within five seconds. Use nonblank plain text, with `\n` for line breaks and `\t` for tabs. Don't send ANSI escapes, other control characters or logs on stdout. Stderr isn't shown. Exit successfully after the last snapshot.
- Leaf owns keyboard input, resize and scrolling. `j`/`k`, the arrow keys and the mouse wheel scroll. `q`, `esc` or `ctrl+c` closes the view. When input or output isn't a terminal, Leaf prints the first snapshot and stops the process. Don't depend on receiving another request or on a shutdown callback.
- Only this command's settings and arguments are sent. Leaf clears the inherited environment and sets `PATH` to `/usr/bin:/bin` on Unix. On Windows it uses `SystemRoot` and its `System32` directory. Use a standalone executable on Windows. Don't depend on your interactive shell, a virtual environment or the working directory the person opened.
- A terminal that supports Program Resume (OSC 7577), such as Rex, can start `leaf <id> [args ...]` again after it restarts. Leaf reports the command itself, so there's nothing to add. Your program starts fresh and gets the same arguments and settings. It never sees the terminal's token.
- **This is not a sandbox.** A program can access files and the network as the current user. State any dependencies, data access and network use in the description or linked documentation. Don't store personal files in the install directory or request credentials through settings.
- Community commands cannot claim file types, URLs, built-in names or key bindings. No program runs on startup, config check, catalog refresh or file open. For Rex, run `leaf rex install` once on the client. Install the extension where it runs. In remote sessions that means the host.

## Manifest

The manifest is UTF-8 TOML, at most 64 KiB. Follow the example above. Unknown fields are errors.

| Field | Rule |
| --- | --- |
| `id` | Start with `a` to `z`, then lowercase ASCII letters, digits or `-`. At most 64 characters. No Leaf command, built-in ID or device name. |
| `version` | Three unsigned integers without leading zeros, such as `1.2.0`. |
| `api` | The integer `1`. |
| `author`, `description` | Nonempty, single-line strings. Use a stable publisher name. |
| `executable` | One filename, not a command or path. Start with an ASCII letter or digit. Use letters, digits, `.`, `_` or `-`, at most 128 characters. Don't end with `.` or use a device name, `listing.toml` or `extension.toml`. |
| `[settings.<key>]` | Optional. Same naming rules as IDs, with `_` also allowed. Each setting has `type`, a matching `default` and an optional `description`. |
| `[[prompts]]` | Optional, at most 8. Questions Rex's palette asks before it runs the command. Each has a `name` (same rules as setting names), a `title`, an optional `placeholder` and optional `choices`. |

Settings can be `string`, `boolean`, `integer` (signed 64-bit) or `number` (finite). Use `choices = ["12h", "24h"]` for distinct allowed strings including the default. Use `min` and `max` for inclusive numeric limits. For example:

```toml
[settings.interval]
type = "integer"
default = 10
min = 1
max = 60
description = "Seconds between snapshots."
```

The Rex palette passes no arguments. Use `[[prompts]]` to have **Leaf: <Id>** ask for them. It asks each question in order, in Rex's palette, and passes a nonempty answer as `--<name> <answer>`. A prompt with `choices` is a list to pick from. An empty answer passes nothing, so the program applies its own default. Cancelling a question runs nothing. On the command line the person passes the same flags. For example, [ytdl](community/ytdl/) asks for a URL, times and a format:

```toml
[[prompts]]
name = "url"
title = "YouTube URL"
placeholder = "https://www.youtube.com/watch?v=…"

[[prompts]]
name = "format"
title = "Format"
choices = ["mp4", "mp3"]
```

A Rex older than control API revision 17 can't ask, so the action runs without them. Have the program say what it needs in an `error`.

## Submit a pull request

Add `extensions/community/<id>/extension.toml` and `listing.toml`. Keep the author, source URL and ID stable. Link the source, documentation and issue tracker. For example:

```toml
source = "https://github.com/example/hello"
support = "https://github.com/example/hello/issues"
license = "MIT"
```

Choose one way to distribute the program:

1. **A single Unix script.** Include the executable named in the manifest in the same directory, as in [Clock](community/clock/). Commit the executable bit. It must be UTF-8 with a shebang. Omit `artifacts`. Publication pins the script to the merged commit for both Linux and macOS architectures.
2. **Author-hosted releases.** Keep your source, tests and releases in your repository. Add one `[artifacts.<target>]` table per supported target to `listing.toml`. Don't commit binaries to Leaf. The download must be a single executable, not an archive or installer. Use an HTTPS URL pinned to a version, full commit or digest. For `raw.githubusercontent.com` pin a full commit. Replace the example size and hash with the exact byte count and lowercase SHA-256 of the uploaded file.

```toml
[artifacts.x86_64-unknown-linux-gnu]
url = "https://github.com/example/hello/releases/download/v1.0.0/hello-linux-x64"
bytes = 123456
sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
```

The targets are `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-apple-darwin`, `aarch64-apple-darwin` and `x86_64-pc-windows-msvc`. Both distribution methods have a 64 MiB limit per program. Use regular files only. No symlinks or extra files. Keep any additional documentation and tests at the source URL.

Run `python3 -I .github/extension-catalog.py` from the repository root with Python 3.11+. In the PR, explain what runs, what it can access, which platforms you tested and how to reproduce the release. CI checks the records and release history without downloading or executing contributed programs. Maintainers review the publisher, source, permissions, release bytes and support policy. A merge publishes a listing, not an installation. Users still choose whether to trust the program.

Publish changes with a new version and another PR. Never replace the bytes of a published release. For an abandoned command, set `deprecated = true` at the top of `listing.toml`. To block a broken or unsafe version, add `withdrawn = ["1.0.0"]` there. Withdrawals are permanent. Don't delete listings or recycle IDs. A client learns about withdrawals when it refreshes the catalog, not while offline. Known withdrawals also block rollback.

## Building Leaf

`cargo build --locked` produces the portable `leaf`. `cargo build --locked --no-default-features --features core --bin leaf-core` builds the modular host. To try a Reader install from source on Unix:

```sh
cargo build --locked --no-default-features --features packages --bins
demo=$(mktemp -d)
mkdir "$demo/extensions"
cp target/debug/leaf-core "$demo/leaf"
cp target/debug/leaf-reader "$demo/extensions/reader"
export XDG_DATA_HOME="$demo/data" XDG_CONFIG_HOME="$demo/config"
"$demo/leaf" extension provision "$demo/extensions" reader
"$demo/leaf" extension list --installed
"$demo/leaf" README.md
```

Use a temporary shell for the demo. `provision` is an installer step. It accepts only the absolute `extensions` directory beside the staged host, after the installer checks the archive. Never point it at untrusted code. The normal installer copies the host to your bin directory as `leaf`. The install record is `$XDG_DATA_HOME/leaf/extensions/state.json`, by default `~/.local/share/leaf/extensions/state.json`. Don't edit or sync it.

For Standard, build `leaf-models` separately on macOS and Linux with `--features packages --bin leaf-models` **before** the `--no-default-features --features packages --bins` pass. This keeps Assimp and the model helper out of the other programs. The [release workflow](../.github/workflows/release.yml) stages the linked `leaf` first. [Packaging](../.github/package.py) builds the portable, Standard, Reader and core archives, individual provider downloads and their checksums. Built-ins use the host's exact release and target. The host checks SHA-256 when installing them. On Unix it reuses that check for an unchanged private file with the same device, inode, length and high-resolution change and modification times. Other files are hashed on launch. Community executables are hashed on every launch.

Run `cargo test --locked --workspace`, `cargo check --locked --no-default-features --features packages --bins`, `luac -p lua/leaf/init.lua`, `lua5.4 tests/rex_docs_palette.lua` and `python3 -I .github/extension-catalog.py`. On Linux and macOS, also run `cargo test --locked --no-default-features --features packages,models --bin leaf-models` to test the standalone viewer's arguments.

## Catalog setup for maintainers

1. Protect `main` and the publishing workflow with review. Limit writes to `extension-catalog` to the publisher. The workflow creates the branch on first publication.
2. Create an Ed25519 signing key outside this checkout. Set `LEAF_EXTENSION_PUBLIC_KEY` as a repository variable containing standard base64 of the **raw 32 public bytes**, not a PEM or DER file. Set `LEAF_EXTENSION_SIGNING_KEY` as an environment secret containing the unencrypted private PEM in the `extension-catalog` GitHub environment. Restrict that environment to `main`. Do not put the private key in a build, PR or log.
3. Run **Extension catalog** on `main` or merge a listing PR. It signs the exact JSON payload with Ed25519 and writes `index.json` to `extension-catalog`. The workflow run number is the revision. Subsequent listing changes don't need a Leaf release.
4. Build and release Leaf with the public variable set. `leaf extension list` verifies the signature and caches the index. `leaf extension list --offline` shows the cached revision and age. A bad signature or older revision doesn't replace a verified listing. Builds without a key cannot use catalog downloads. Local installs still work. Source builds need the same public value **at compile time** to read the public catalog.

If the local cache is damaged, `leaf extension list --repair` verifies a fresh download before replacing it. When the cached signature is still valid, the same revision, publisher, release and withdrawal checks apply. Repair doesn't install a program.
