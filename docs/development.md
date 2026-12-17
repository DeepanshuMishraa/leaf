# Development

```sh
cargo test --locked --workspace
cargo clippy --workspace --all-targets
cargo check --locked --no-default-features --features packages --bins
```

The root package wires the binaries to the app, PDF and model crates. All workspace members run by default. To run the Rust extension tests and Rex palette checks from CI:

```sh
cargo test --locked -p leaf-app --lib -- extstore:: extcatalog:: extmanifest:: extension:: extview::
lua5.4 tests/rex_docs_palette.lua
```

See [Building and publishing extensions](../extensions/README.md#building-leaf) for the separate programs, release checks and catalog signing setup.

Normal builds use the checked-in Highlights lexer. After updating `vendor/highlights/highlights.wasm`, regenerate the Rust file from the repository root and commit both files:

```sh
cargo install wasm2rs --version '=0.7.0' --locked
wasm2rs --entry-exports=highlight --named-exports --named-imports --reentrant-imports --call-depth-limit=128 \
  vendor/highlights/highlights.wasm vendor/highlights/highlights.rs
cargo test --locked -p leaf-app --lib -- syntax::
```

To compare two release binaries on Linux, run this from the repository root with Python 3:

```sh
python3 .github/bench.py ./before ./after --runs 5 --json measurements.json
```

The script alternates binaries and starts each run with a fresh home. It reports medians for time to the first frame in a 130 by 42 terminal, time from key presses to the resulting frames, CPU time through exit and peak resident memory. For board export, it times the whole command. It leaves the file cache warm. Use `--cases code,find,sheet` to run a subset. Add `--stress` for a 1 GiB log. Older builds need about 4 GiB of free memory for that case.

Pull requests build on Linux and Windows. When dependencies change on `main`, CI compiles them for pull requests, tests and all five release targets. It checks the caches twice a week for Rust updates and expired entries. If a cache is missing, Cargo builds from source.

To release: bump `version` under `[workspace.package]` in `Cargo.toml` and the `ver` badge in `site/public/index.html`, add notes to `CHANGELOG.md` (the tests require them), run `cargo check`, commit, and push a matching tag (`git tag v0.12.0 && git push origin v0.12.0`). The workflow runs the tests, builds and runs all five packages, publishes the release and updates the Homebrew tap. The site deploys with `cd site && wrangler deploy`.
