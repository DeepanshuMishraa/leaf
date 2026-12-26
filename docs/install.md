# Install

```sh
curl -fsSL https://leaf.dipxsy.app | sh
```

Installs a prebuilt `leaf` to `~/.local/bin` for macOS 11+ or Linux (glibc 2.35+), x86_64 or arm64. The download is checked against its SHA-256. `LEAF_INSTALL_DIR` and `LEAF_VERSION` override the location and release. Linux needs the ALSA sound library (`libasound2t64` or `libasound2`).

Homebrew:

```sh
brew install deepanshumishraa/tap/leaf
```

<img src="../site/public/windows.svg" alt="" width="14" height="14"> Windows 10 or later, in PowerShell:

```powershell
irm https://leaf.dipxsy.app/install.ps1 | iex
```

Installs a prebuilt `leaf.exe` to `%LOCALAPPDATA%\Programs\leaf` and adds that folder to your `PATH`. The download is checked against its SHA-256. `$env:LEAF_INSTALL_DIR` and `$env:LEAF_VERSION` override the location and release. leaf needs the Microsoft Visual C++ runtime, which most Windows installs have. `leaf upgrade` doesn't run on Windows yet, so run the command again to update.

From source (Linux also needs `build-essential cmake pkg-config libclang-dev libasound2-dev libfontconfig1 zlib1g-dev`. On macOS, install CMake and the Xcode Command Line Tools. The iPhone Duo's hinge also needs Xcode's iOS Simulator SDK):

```sh
cargo install leaf-reader --locked --git https://github.com/DeepanshuMishraa/leaf
```

This builds `main` with the workspace crates and the versions in `Cargo.lock`. To build a release instead, add its tag, for example `--tag v0.22.0`. From a local checkout, run `cargo install --locked --path .`.

On Windows, build from source in a Visual Studio developer prompt with the C++ workload. mupdf also needs LLVM: set `LIBCLANG_PATH` to its `bin` folder and `CC` to its `clang-cl.exe`, since its C uses initializers MSVC 14.3x rejects. mupdf 0.8.0 doesn't compile with MSVC yet (messense/mupdf-rs#284); until a release fixes it, patch in a copy that defines `max_align_t` as `f64`, as `.github/windows-setup.sh` does for the release build. `leaf sim` runs on macOS only and the 3D model viewer on macOS and Linux. `leaf browser` opens Terminal Browser when `terminal-browser` is on `PATH`, but `leaf browser setup` can't run its installer there, and the WebKit browser is macOS only. leaf keeps its data under `%USERPROFILE%\.config\leaf` and `%USERPROFILE%\.local\share\leaf`.

`leaf upgrade` updates in place (Homebrew installs are left to `brew upgrade`). Shell completions are in `completions/` (fish: `leaf.fish`, zsh: `_leaf`, nushell: `leaf.nu`, PowerShell: `leaf.ps1`), in the repository and in every release archive. Homebrew installs the fish and zsh ones, and the Nix package installs all four.
