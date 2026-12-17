#!/bin/sh
# Installs leaf from its GitHub releases:
#
#   curl -fsSL https://leaf.dipxsy.app | sh
#
# Settings, as environment variables:
#   LEAF_VERSION=0.12.0           a release other than the newest
#   LEAF_INSTALL_DIR=/usr/local/bin   where the leaf command goes (default ~/.local/bin)
#   LEAF_PROFILE=standard         standard, reader or custom (no bundled extensions)
#
# The staged leaf checks its providers and replaces the host before it
# changes the active profile.
#
# Everything runs inside main(), called on the last line, so a download cut
# short never runs half a script.

set -eu

REPO="DeepanshuMishraa/leaf"
SOURCE_INSTALL="cargo install leaf-reader --locked --git https://github.com/$REPO"

say() { printf '%s\n' "$*"; }
fail() {
  printf 'leaf install: %s\n' "$*" >&2
  exit 1
}
has() { command -v "$1" >/dev/null 2>&1; }

fetch_to() { # url file
  if has curl; then
    curl --proto '=https' --tlsv1.2 -fsSL --retry 3 --retry-delay 2 -o "$2" "$1"
  elif has wget; then
    wget -q -O "$2" "$1"
  else
    fail "needs curl or wget to download leaf. Install one and run this again."
  fi
}

# The file a path names, with every symlink followed. Portable: macOS's
# readlink has no -f before macOS 12.3.
resolve() { # path → path
  path=$1
  hops=0
  while [ -L "$path" ] && [ "$hops" -lt 40 ]; do
    link=$(readlink "$path")
    case "$link" in
      /*) path=$link ;;
      *) path=$(dirname "$path")/$link ;;
    esac
    hops=$((hops + 1))
  done
  parent=$(cd -P "$(dirname "$path")" 2>/dev/null && pwd) || parent=$(dirname "$path")
  printf '%s/%s' "$parent" "$(basename "$path")"
}

# The release target for this machine, as the release workflow names archives.
target() {
  os=$(uname -s)
  arch=$(uname -m)
  case "$os" in
    Darwin)
      # A shell under Rosetta reports x86_64 on an arm64 Mac; the native build is better.
      if [ "$arch" = x86_64 ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = 1 ]; then
        arch=arm64
      fi
      case "$arch" in
        arm64 | aarch64) echo aarch64-apple-darwin ;;
        x86_64) echo x86_64-apple-darwin ;;
        *) fail "there's no prebuilt leaf for macOS on $arch. Build it from source: $SOURCE_INSTALL" ;;
      esac
      ;;
    Linux)
      if (ldd --version 2>&1 || true) | grep -qi musl; then
        fail "the prebuilt leaf needs glibc, and this Linux uses musl. Build it from source: $SOURCE_INSTALL"
      fi
      case "$arch" in
        x86_64 | amd64) echo x86_64-unknown-linux-gnu ;;
        aarch64 | arm64) echo aarch64-unknown-linux-gnu ;;
        *) fail "there's no prebuilt leaf for Linux on $arch. Build it from source: $SOURCE_INSTALL" ;;
      esac
      ;;
    *) fail "there's no prebuilt leaf for $os. Build it from source: $SOURCE_INSTALL" ;;
  esac
}

# The newest release's version, from where /releases/latest redirects.
latest() {
  if has curl; then
    url=$(curl --proto '=https' --tlsv1.2 -fsSLI -o /dev/null -w '%{url_effective}' \
      "https://github.com/$REPO/releases/latest") || fail "couldn't reach GitHub. Check the connection and run this again."
  else
    url=$(wget -q -S --spider "https://github.com/$REPO/releases/latest" 2>&1 |
      sed -n 's/^ *[Ll]ocation: *//p' | tail -n 1 | tr -d '\r') || true
  fi
  case "$url" in
    */releases/tag/v*) echo "${url##*/releases/tag/v}" ;;
    *) fail "no leaf release is published yet ($url). Build it from source: $SOURCE_INSTALL" ;;
  esac
}

sha256() { # file → hex digest
  if has sha256sum; then
    sha256sum "$1" | cut -d ' ' -f 1
  elif has shasum; then
    shasum -a 256 "$1" | cut -d ' ' -f 1
  elif has openssl; then
    openssl dgst -sha256 "$1" | sed 's/^.*= *//'
  else
    fail "needs sha256sum, shasum or openssl to check the download."
  fi
}

main() {
  has tar || fail "needs tar to unpack leaf."
  has uname || fail "needs uname to tell which leaf to download."
  profile=${LEAF_PROFILE:-standard}
  provision=--install
  case "$profile" in
    standard | reader | custom) ;;
    *) fail "set LEAF_PROFILE to standard, reader or custom." ;;
  esac

  target=$(target)
  version=${LEAF_VERSION:-$(latest)}
  version=${version#v}

  # A leaf already on the PATH (from cargo install, say) is updated where it
  # is, so `leaf` keeps meaning the same file. LEAF_INSTALL_DIR overrides that.
  dest=""
  existing=$(command -v leaf 2>/dev/null || true)
  if [ -z "${LEAF_INSTALL_DIR:-}" ] && [ -n "$existing" ] && [ -f "$existing" ]; then
    # Builds before 0.12 have no `version` command; they print nothing here.
    current=$("$existing" version 2>/dev/null || true)
    if [ "$current" = "leaf $version" ] && [ -z "${LEAF_PROFILE:-}" ]; then
      say "leaf $version is already installed at $existing; it's the newest release."
      return 0
    fi
    real=$(resolve "$existing")
    case "$real" in
      */Cellar/leaf/*) fail "leaf at $existing was installed with Homebrew. Upgrade it with: brew upgrade leaf" ;;
    esac
    if [ -O "$real" ] && [ -w "$(dirname "$real")" ]; then
      dest=$real
      say "Updating ${current:-the leaf} at $existing to leaf $version"
    else
      say "Can't update $existing in place (another user owns it or its folder isn't writable); installing a new copy instead."
    fi
  fi
  if [ -z "$dest" ]; then
    dir=${LEAF_INSTALL_DIR:-$HOME/.local/bin}
    dest="$dir/leaf"
  fi
  dir=$(dirname "$dest")
  # Checked before downloading, so an unwritable folder fails fast.
  mkdir -p "$dir" 2>/dev/null || fail "couldn't create $dir. Pick another folder with LEAF_INSTALL_DIR=..."
  [ -w "$dir" ] || fail "can't write to $dir. Pick another folder with LEAF_INSTALL_DIR=..."
  dir=$(CDPATH='' cd -P "$dir" && pwd)
  dest="$dir/$(basename "$dest")"
  case "$(resolve "$dest")" in
    */Cellar/leaf/*) fail "leaf at $dest was installed with Homebrew. Upgrade it with: brew upgrade leaf" ;;
  esac
  if [ -e "$dest" ]; then
    if [ ! -f "$dest" ] || [ ! -O "$dest" ]; then
      fail "$dest isn't a file you own. Pick another folder with LEAF_INSTALL_DIR=..."
    fi
    if [ -z "${LEAF_PROFILE:-}" ]; then
      provision=--upgrade
      # Older releases have no profile command. Keep their self-contained build.
      if ! profile=$("$dest" extension profile </dev/null 2>/dev/null); then
        if "$dest" extension --help </dev/null 2>/dev/null | grep -q 'Usage: leaf extension'; then
          fail "couldn't read the profile from $dest. Run '$dest extension profile' and fix the error before updating."
        fi
        profile=linked
      fi
      case "$profile" in
        standard | reader | custom | linked) ;;
        *) fail "couldn't read the profile from $dest. Set LEAF_PROFILE to standard, reader or custom." ;;
      esac
    fi
  fi

  # Stage on the destination volume, so replacing leaf is a single rename.
  tmp=$(mktemp -d "$dir/.leaf-install.XXXXXX") || fail "couldn't create a folder in $dir."
  trap 'rm -rf "$tmp"' EXIT INT TERM

  # Decide from the release inventory, never by retrying a failed download
  # with another profile. Releases before profiles list only linked archives.
  release="https://github.com/$REPO/releases/download/v$version"
  sums="$tmp/SHA256SUMS"
  fetch_to "$release/SHA256SUMS" "$sums" ||
    fail "couldn't download the checksums for leaf $version. See https://github.com/$REPO/releases"
  if ! grep -Eq '[[:space:]]\*?leaf-(core|standard|reader|extension)-' "$sums"; then
    profile=linked
  fi
  case "$profile" in
    linked) archive="leaf-$target.tar.gz" ;;
    custom) archive="leaf-core-$target.tar.gz" ;;
    *) archive="leaf-$profile-$target.tar.gz" ;;
  esac
  expected=$(awk -v name="$archive" '
    { sub(/\r$/, ""); sub(/^\*/, "", $2) }
    NF == 2 && $2 == name && $1 ~ /^[[:xdigit:]]+$/ { print tolower($1) }
  ' "$sums")
  [ "${#expected}" -eq 64 ] || fail "the release has no readable checksum for $archive. Nothing was installed."
  if [ "$profile" = linked ]; then
    case "${LEAF_PROFILE:-}" in
      reader | custom) fail "leaf $version has no separate profiles. Unset LEAF_PROFILE to install it." ;;
    esac
  elif [ "${SUDO_UID:-0}" != 0 ]; then
    fail "extensions belong to your user account. Run this without sudo and choose a writable folder with LEAF_INSTALL_DIR=..."
  fi
  base="$release/$archive"
  say "Downloading leaf $version ($profile) for $target"
  fetch_to "$base" "$tmp/leaf.tar.gz" ||
    fail "couldn't download $base. Is $version a leaf release? See https://github.com/$REPO/releases"
  actual=$(sha256 "$tmp/leaf.tar.gz")
  [ "$expected" = "$actual" ] ||
    fail "the download doesn't match its published checksum (expected $expected, got $actual). Nothing was installed; run this again."

  tar -xzf "$tmp/leaf.tar.gz" -C "$tmp" || fail "couldn't unpack the download."
  if [ ! -f "$tmp/leaf" ] || [ -L "$tmp/leaf" ]; then
    fail "the download has no leaf binary in it."
  fi
  chmod 755 "$tmp/leaf"

  # Run once before installing, so a binary that can't start here is never put in place.
  if ! said=$("$tmp/leaf" version 2>&1); then
    if [ "$(uname -s)" = Linux ] && printf '%s' "$said" | grep -q 'libasound'; then
      fail "leaf needs the ALSA sound library, which isn't installed. Debian/Ubuntu: sudo apt install libasound2t64 (or libasound2); Fedora: sudo dnf install alsa-lib. Then run this again."
    fi
    fail "the downloaded leaf doesn't run on this machine: $said"
  fi
  [ "$said" = "leaf $version" ] || fail "the downloaded leaf reports \"$said\", not leaf $version. Nothing was installed."

  if [ "$profile" != linked ]; then
    if [ "$profile" = custom ]; then
      mkdir "$tmp/extensions"
    fi
    "$tmp/leaf" extension provision "$tmp/extensions" "$profile" "$provision" "$dest" ||
      fail "couldn't install the $profile profile at $dest. Check the error above and try again."
  elif ! mv -f "$tmp/leaf" "$dest"; then
    fail "couldn't put leaf in place at $dest. The leaf there, if any, is unchanged."
  fi

  say "Installed leaf $version to $dest"
  case "$target" in
    *-apple-darwin)
      if ! LEAF_PREPARE_REX_LINKS=1 "$dest" version >/dev/null; then
        quoted=$(printf '%s' "$dest" | sed "s/'/'\\\\''/g")
        printf "leaf: Leaf Links setup failed. Retry with: LEAF_PREPARE_REX_LINKS=1 '%s' version\n" "$quoted" >&2
      fi
      ;;
    *)
      LEAF_OFFER_TERMINAL_BROWSER=1 "$dest" version >/dev/null || true
      ;;
  esac
  case ":$PATH:" in
    *":$dir:"*)
      found=$(command -v leaf 2>/dev/null || true)
      found_real=$(resolve "$found")
      if [ -n "$found" ] && [ "$found_real" != "$(resolve "$dest")" ]; then
        say "Note: $found comes first on your PATH, so \`leaf\` still runs that one. Remove it, or put $dir earlier on your PATH."
      fi
      ;;
    *)
      say ""
      say "$dir isn't on your PATH yet. Add it:"
      say "  bash/zsh: echo 'export PATH=\"$dir:\$PATH\"' >> ~/.profile"
      say "  fish:     fish_add_path $dir"
      ;;
  esac
  say ""
  say "Run leaf --help to start. leaf upgrade installs new releases."
}

main "$@"
