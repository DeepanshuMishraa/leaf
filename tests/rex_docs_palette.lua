local actions, panes = {}, {}
local answer, reason, prompt
local function opened(spec)
  assert(spec.focus and spec.layout.block.label == "docs")
  panes[#panes + 1] = spec
end

rex = {
  exec = function() return { ok = true, stdout = "idle" } end,
  action = function(spec) actions[spec.name] = spec end,
  block = {
    call = function(_, method, args)
      assert(method == "process" and args.block_id == "original")
      return { foreground = { cwd = "/home/reader" } }
    end,
  },
  session = { new_split = opened, new_window = opened },
  ui = {
    input = function(spec)
      assert(not prompt, "Only ask once")
      prompt = spec
      return answer, reason
    end,
  },
}
dofile("lua/leaf/init.lua").setup({ bin = { "/bin/leaf" } })
local docs = actions.leaf_docs
assert(docs.title == "Leaf: Open Docs…" and docs.args.query == "string?")

local function open(text, why, ctx, args)
  panes, prompt, answer, reason = {}, nil, text, why
  docs.run(ctx or { block_id = "original" }, args)
  assert(#panes <= 1, "Opening documentation must not split twice")
  if not panes[1] then return nil end
  local pane = panes[1]
  if ctx == nil or ctx.block_id then
    assert(pane.anchor_id == "original" and pane.direction == "horizontal" and pane.side == "after")
    assert(pane.layout.block.options.cwd == "/home/reader")
  else
    assert(pane.anchor_id == nil and pane.label == "docs")
  end
  return pane.layout.block.options.command
end

local url = "https://example.org/docs?a=1&b=2#key-maps"
for _, query in ipairs({ "neovim", "neovim keymaps", "axum http handler", url }) do
  local command = open("  " .. query .. "  ")
  assert(prompt.title == "Open docs" and prompt.placeholder:find("URL"))
  assert(#command == 4 and command[1] == "/bin/leaf")
  assert(command[2] == "docs" and command[3] == "--docs-pane" and command[4] == query)
end

assert(open(nil, nil, {}, { query = url })[4] == url and not prompt)
local remote = open(url, nil, { block_id = "original", server = "remote" })
assert(remote[1] == "sh" and remote[2] == "-c" and not remote[3]:find(url, 1, true))
assert(remote[5] == "docs" and remote[6] == "--docs-pane" and remote[7] == url)
if package.config:sub(1, 1) == "/" then
  local bootstrap = assert(io.popen("sh tests/rex_bootstrap.sh", "w"))
  bootstrap:write(remote[3])
  assert(bootstrap:close())
end

assert(not open("   "))
for _, why in ipairs({ "cancelled", "timeout", "no_client" }) do
  assert(not open(nil, why), "Dismissing the prompt must not open a pane")
end
local ok, err = pcall(open, nil, "busy")
assert(not ok and err:find("already asking") and #panes == 0)
for _, why in ipairs({ "unsupported", "failed" }) do
  local fallback = open(nil, why)
  assert(#fallback == 3 and fallback[2] == "docs" and fallback[3] == "--docs-pane")
end
rex.ui = nil
assert(#open() == 3 and not prompt)

print("Open Docs asks for a name, topic or URL and opens one reader on the session host.")
