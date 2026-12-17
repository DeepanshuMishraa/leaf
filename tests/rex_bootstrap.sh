#!/bin/sh
set -eu

bootstrap=$(cat)
host=$(mktemp -d)
trap 'rm -rf "$host"' EXIT
mkdir -p "$host/.cargo/bin"
for tool in grep uname; do
  ln -s "$(command -v "$tool")" "$host/$tool"
done
printf '%s\n' '#!/bin/sh' 'printf "%s" "$RELEASE"' > "$host/curl"
cat > "$host/cargo" <<'SH'
#!/bin/sh
echo "$*" >> "$HOME/installs"
if [ "$4" = "--git" ] && [ "$OFFLINE" = yes ]; then exit 1; fi
/bin/cp "$HOME/program" "$HOME/.cargo/bin/leaf"
SH
printf '%s\n' '#!/bin/sh' 'printf "%s\n" "$@" > "$HOME/opened"' > "$host/program"
chmod +x "$host/cargo" "$host/curl" "$host/program"

run() {
  HOME="$host" PATH="$host" RELEASE="$1" OFFLINE="$2" /bin/sh -c "$bootstrap" leaf open "a b.md"
  test "$(cat "$host/opened")" = "$(printf 'open\na b.md')"
}

repo=https://github.com/DeepanshuMishraa/leaf
registry="install leaf-reader --locked"
tagged="$registry --git $repo --tag v1.2.3"
run "$repo/releases/tag/v1.2.3" no
run "$repo/releases/tag/v1.2.4" no
test "$(cat "$host/installs")" = "$tagged"

rm "$host/.cargo/bin/leaf" "$host/installs" "$host/opened"
run "$repo/releases/tag/v1.2.3" yes
test "$(cat "$host/installs")" = "$(printf '%s\n%s' "$tagged" "$registry")"

rm "$host/.cargo/bin/leaf" "$host/installs" "$host/opened"
run "$repo/releases/tag/main" no
test "$(cat "$host/installs")" = "$registry"
