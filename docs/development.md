# Development

```sh
cargo test
cargo clippy
cargo check --locked --no-default-features --features packages --bins
```

See [Building and publishing extensions](../extensions/README.md#building-leaf) for the separate programs, release checks and catalog signing setup.

To compare two release binaries on Linux, run this from the repository root with Python 3:

```sh
python3 .github/bench.py ./before ./after --runs 5 --json measurements.json
```

The script alternates binaries and starts each run with a fresh home. It reports medians for time to the first frame in a 130 by 42 terminal, time from key presses to the resulting frames, CPU time through exit and peak resident memory. For board export, it times the whole command. It leaves the file cache warm. Use `--cases code,find,sheet` to run a subset. Add `--stress` for a 1 GiB log. Older builds need about 4 GiB of free memory for that case.

Pull requests build on Linux and Windows. When dependencies change on `main`, CI compiles them for pull requests, tests and all five release targets. It checks the caches twice a week for Rust updates and expired entries. If a cache is missing, Cargo builds from source.

To release: bump `version` in `Cargo.toml`, `package.nix` and the `ver` badge in `site/public/index.html`, add notes to `CHANGELOG.md` (the tests require them), run `cargo check`, commit, and push a matching tag (`git tag v0.12.0 && git push origin v0.12.0`). The workflow runs the tests, builds and runs all five packages, publishes the release and updates the Homebrew tap. The site deploys with `cd site && wrangler deploy`.
