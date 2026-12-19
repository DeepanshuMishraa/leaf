-- From the repository root: lua5.4 tests/rex_browser_palette.lua
local actions, command = {}, nil
rex = {
  exec = function() return { ok = true, stdout = "idle" } end,
  action = function(spec) actions[spec.name] = spec.run end,
  session = {
    new_window = function(spec) command = spec.layout.block.options.command end,
  },
}
dofile("lua/leaf/init.lua").setup({ bin = "leaf" })
local open = assert(actions.leaf_browser)

open({})
assert(#command == 2 and command[1] == "leaf" and command[2] == "browser")
for _, url in ipairs({
  "http://localhost:3000", "https://example.org/a?b=1&c=2", "http://user@example.org:8080/",
  "http://[::1]:3000/", "http://[::1]/", "http://example.org:65535", "./local demo.html", "./setup", " ./leading space.html",
}) do
  open({}, { url = url })
  assert(#command == 3 and command[3] == url)
end

open({}, { url = "  https://example.org/  " })
assert(command[3] == "https://example.org/")

open({ server = "remote" }, { url = "https://example.org" })
assert(command[#command - 1] == "browser" and command[#command] == "https://example.org")

for _, url in ipairs({
  "setup", "install", "bar", "--webkit", "--overlay", "--check",
  "   ", "a\nb", "https:///path", "HTTP://", "http://bad host/",
  " http://bad host/", "http://:80", "http://user@:80/", "http://user@/", "http://[]/",
  "http://[::1]garbage/", "http://example.org:bad/", "http://example.org:99999/", "http://example.org:80:80/",
}) do
  command = nil
  local ok, err = pcall(open, {}, { url = url })
  assert(not ok and err:find("destination") and not command, url)
end
