# leaf

leaf is a terminal reader (PDF, EPUB, Markdown, HTML, Office files, pictures, web articles), a diff and pull request reviewer, a whiteboard, and a set of tools agents use to hand work to a person. In Rex on macOS it also opens a WebKit browser and an iOS Simulator in a pane. The Rust crate `leaf-reader` (edition 2024) builds the portable `leaf` or a host and separate built-in extensions, with native macOS helpers written in Swift and a Lua plugin for Rex.

This is a Rust project. Don't use Bun, Node or npm for it. The only JavaScript is the website in `site/`.

## Where things are

- `src/main.rs` and `src/core.rs` start the portable and modular builds. `src/lib.rs` registers the PDF and model backends. `src/app.rs` owns dispatch and top-level usage. `src/native.rs` connects native entry points. A provider uses `crate::executable()` to start the host again.
- `extensions/builtin/mod.rs`: the registry of first-party features, commands, platforms, providers and file routes. Their views and keys are in `extensions/builtin/<id>/`. Shared modules stay in `src/`.
- `src/extension.rs`, `src/extension/picker.rs`, `src/extstore.rs`, `src/extmanifest.rs`, `src/extcatalog.rs`, `src/extview.rs`: extension commands, picker, local state, settings schema, signed catalog and text views. Community contributions go in `extensions/community/<id>/`. See `extensions/README.md`. Never run a contributed program as part of listing or validation.
- `src/config.rs` and `src/keymap.rs`: `config.toml`, and the key tables every view can rebind.
- `src/*.swift`, `src/browser/`, `src/duo-hinge.m`: the macOS helpers. `crates/leaf-assets/build.rs` compiles them (see below), and `src/helper.rs` unpacks them at run time.
- `extensions/builtin/sim/`: `leaf sim`. `src/simagent.swift` is the helper side of agent driving.
- `lua/leaf/init.lua`: Rex's command palette actions. `src/plugin.rs` embeds and installs it.
- `skills/*/SKILL.md`: the skills leaf installs for coding agents. `src/skills.rs` embeds them.
- `completions/_leaf`, `completions/leaf.fish`, `completions/leaf.nu`, `completions/leaf.ps1`: shell completions, written by hand.
- `tests/`: integration tests. Most tests are unit tests inside each module.
- `site/`: leaf.dipxsy.app, a Cloudflare Worker with static files. It's excluded from the crate.
- `vendor/`: third-party files leaf embeds (React Grab, syntax highlight queries). Don't edit them.

## Checking a change

```sh
cargo fmt --all
cargo clippy --workspace --all-targets   # add no new warnings; a few old ones exist
cargo test --locked --workspace
```

CI builds the portable binary, checks the modular commands and tests the extension modules on pull requests. The full `cargo test --locked --workspace` runs at release time. Run it yourself. For extension changes also run `cargo check --locked --no-default-features --features packages --bins` and `luac -p lua/leaf/init.lua`.

For Models changes on Linux or macOS, also run `cargo check --locked --no-default-features --features packages,models --bin leaf-models`. The minimal build skips this provider.

Swift and Objective-C:

- `crates/leaf-assets/build.rs` compiles the helpers with `xcrun swiftc`. Locally, a failed compile is only a cargo warning ("…failed to compile; it will be unavailable in this build"), and leaf then ships without that pane. In CI it fails the build. After editing a `.swift` file, look for that warning, or typecheck directly:

  ```sh
  xcrun swiftc -swift-version 5 -target arm64-apple-macos13.0 -parse-as-library -typecheck src/pane.swift src/rex-layout.swift src/scrcpy.swift src/simulator.swift src/simagent.swift src/pane-output.swift src/sim-surface.swift
  xcrun swiftc -swift-version 5 -target arm64-apple-macos13.0 -typecheck src/browser.swift src/rex-layout.swift src/browser/main.swift src/browser/surface.swift src/pane-output.swift
  ```

- A new Swift file must be added to its helper's `sources` in `build.rs`.

Lua: check syntax with `luac -p lua/leaf/init.lua`.

leaf builds for macOS (arm64, x86_64) and Linux (x86_64, arm64). Code that only works on macOS must still compile elsewhere: gate it with `cfg` and say so at run time, as `leaf sim` does.

## How the code is written

- **Modules** start with a `//!` comment that says what the module is and how it fits with the rest. Keep one concept per module. Put logic on the module's main type, not in a utils file.
- **Comments** explain why, or what isn't obvious from the code. Don't narrate the code.
- **Tests** live in `#[cfg(test)] mod tests` at the bottom of the module. Name them as sentences about behavior, such as `refs_survive_the_next_snapshot_and_new_elements_get_new_numbers`. Add or change a test with each behavior change. A test that fails because of a real bug stays failing; don't bend it to pass.
- **Errors** in a domain get a `thiserror` enum. Anything that can fail at run time returns an error with a message, not a panic.
- **Messages to the person** start with `leaf: ` on stderr. Each says what happened, why if known, what was left untouched, and what to do next, naming the exact command. For example: "@e3 (button "General") isn't on the screen now. Run `leaf sim snapshot` to see what is."
- **Platform calls**: private Apple frameworks are looked up by name at run time, and a missing one becomes a message, not a crash. Never block the AppKit main thread on Rex, `simctl` or a lock. Do that work off it (`Rex.background`, a global queue) and come back on the main queue.

## Writing

The README, `docs/`, CHANGELOG, skills, messages and comments share one voice:

- Plain, concrete words and short sentences, in the present tense.
- Say what something does, not how it feels. No marketing words.
- No em dashes. Use a period or a comma.
- Name keys, commands, flags and settings in backticks: `leaf sim snapshot`, `shift+cmd+a`, `[simulator] enabled`.

Match the surrounding text before adding to it.

## When you add…

- **A subcommand:**
  1. Add it to its feature in `extensions/builtin/mod.rs`, its dispatch and the usage text in `src/app.rs` or its module's `USAGE`. Reserve the name in `.github/extension-catalog.py`.
  2. Add it to all four completion files.
  3. Add it to its page in `docs/`, and to the README's command list if it's a main command.
  4. If agents use it, add it to the matching skill.
  5. Add a CHANGELOG entry.
- **A key:** add it to the view's `actions!` table, with its default keys and what it does. `leaf config keys`, the help screens and `config.toml` pick it up from there.
- **A setting:**
  1. Add a field with a serde default in `config.rs`.
  2. Validate it in `config::load`, so `leaf config check` reports a bad value.
  3. Document it in `docs/configuration.md`.
- **A skill:**
  1. Write `skills/<name>/SKILL.md`, and list it in `SKILLS` in `src/skills.rs` and in the skill names in `extensions/builtin/agents/hook.rs`.
  2. Make sure the front matter is valid YAML. A `: ` inside the description breaks it.
  3. Know that installed copies carry a stamp, so an edit reaches people's agents with the next release.
- **A Rex palette action** goes in `lua/leaf/init.lua`. When the Lua needs to know something leaf decides (a setting, a list), have it ask `leaf` through `rex.exec`, as `leaf config --simulator` does. Don't reimplement Rust logic in Lua.
- **A dependency:** add it with `cargo add` and keep default features off where the crate allows. Check that it builds on Linux too.

## Trying things by hand

- `cargo run -- <args>` runs leaf, for example `cargo run -- examples/sample.epub`.
- The `--overlay` browser and simulator panes need Rex. Their default Kitty graphics panes work in any terminal with Kitty graphics outside tmux. Without a pane, `leaf sim` still drives any booted simulator headless:

  ```sh
  xcrun simctl boot <udid>
  xcrun simctl bootstatus <udid> -b
  ```

  Wait about 30 seconds more before the first `leaf sim snapshot`. Reading the screen while iOS boots can leave its accessibility stuck until a reboot.
- Shut down any simulator you booted. Put back any setting you changed in it.

## Changelog and releases

- Every change a person would notice gets a bullet under `## Unreleased` in `CHANGELOG.md`.
  - Describe the behavior from their side, with keys and commands in backticks and the PR number, such as `(#87)`.
  - leaf shows these notes in its "What's new" dialog (`src/news.rs`).
  - A test requires a section for the current version.
- Release only when asked; the steps are in `docs/development.md`.
- The site deploys with `wrangler deploy` from `site/`. It's production, so ask first.

## Git

- Commit subjects are `type(scope): Capitalized imperative summary`.
  - Types: `feat`, `fix`, `docs`, `perf`, `chore`.
  - The scope is the area: `sim`, `config`, `outline`, `browser`, `plan`.
  - Use bullets in the body when a commit does several things.
  - Releases are `chore(release): Release X.Y.Z`.
- Work on a feature branch and open pull requests against `main`.
- Review bots (cubic, CodeRabbit) comment on pull requests.
  - Check each finding against the code. Fix the valid ones in a commit named like `fix(sim): Answer CodeRabbit's review`.
  - Reply with a reason on any you skip.
