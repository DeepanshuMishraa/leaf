#!/bin/sh
set -eu

bootstrap=$(cat)
host=$(mktemp -d)
trap 'rm -rf "$host"' EXIT
mkdir -p "$host/.cargo/bin"
for tool in grep uname; do
  ln -s "$(command -v "$tool")" "$host/$tool"
done
printf '%s\n' '#!/bin/sh' 'echo curl >> "$HOME/requests"' 'printf "%s" "$RELEASE"' > "$host/curl"
cat > "$host/cargo" <<'SH'
#!/bin/sh
echo "$*" >> "$HOME/installs"
if [ "$OFFLINE" = registry ]; then exit 1; fi
if [ "$4" = "--git" ] && [ "$OFFLINE" = yes ]; then exit 1; fi
/bin/cp "$HOME/program" "$HOME/.cargo/bin/leaf"
SH
printf '%s\n' '#!/bin/sh' 'printf "%s\n" "$@" > "$HOME/opened"' > "$host/program"
chmod +x "$host/cargo" "$host/curl" "$host/program"

run() {
  HOME="$host" PATH="$host" RELEASE="$1" OFFLINE="$2" /bin/sh -c "$bootstrap" leaf open "a b.md" </dev/null || return 1
  test "$(cat "$host/opened")" = "$(printf 'open\na b.md')"
}

repo=https://github.com/DeepanshuMishraa/leaf
registry="install leaf-reader"
tagged="$registry --locked --git $repo --tag v1.2.3"
unset LEAF_REX_INSTALL_SOURCE
mkdir -p "$host/.local/bin"
ln -s "$host/program" "$host/.local/bin/leaf"
run "$repo/releases/tag/v1.2.3" no
test ! -e "$host/installs"
rm "$host/.local/bin/leaf" "$host/opened"

run "$repo/releases/tag/v1.2.3" no
test "$(cat "$host/installs")" = "$registry"
test ! -e "$host/requests"

rm "$host/.cargo/bin/leaf" "$host/installs" "$host/opened"
if run "$repo/releases/tag/v1.2.3" registry; then exit 1; fi
test "$(cat "$host/installs")" = "$registry"
test ! -e "$host/requests"
rm "$host/installs"

for source in none unknown; do
  if LEAF_REX_INSTALL_SOURCE="$source" run "$repo/releases/tag/v1.2.3" no; then exit 1; fi
  test ! -e "$host/requests"
  test ! -e "$host/installs"
done

export LEAF_REX_INSTALL_SOURCE=github-first
run "$repo/releases/tag/v1.2.3" no
run "$repo/releases/tag/v1.2.4" no
test "$(cat "$host/installs")" = "$tagged"

rm "$host/.cargo/bin/leaf" "$host/installs" "$host/opened"
run "$repo/releases/tag/v1.2.3" yes
test "$(cat "$host/installs")" = "$(printf '%s\n%s' "$tagged" "$registry")"

rm "$host/.cargo/bin/leaf" "$host/installs" "$host/opened"
run "$repo/releases/tag/main" no
test "$(cat "$host/installs")" = "$registry"
