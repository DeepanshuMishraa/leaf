local plugin = dofile("lua/leaf/init.lua")
local actions, bindings, panes, prompts, answer, queries

local function reload(items, state, simulator)
  actions, bindings, panes, prompts, answer, queries = {}, {}, {}, {}, nil, 0
  rex = {
    exec = function(args)
      assert(args[1] == "/client/leaf")
      if args[2] == "extension" then
        assert(table.concat(args, " ", 2) == "extension list --installed --json")
        queries = queries + 1
        return { ok = items ~= nil, stdout = "extensions" }
      elseif args[2] == "config" then
        assert(args[3] == "--simulator")
        return { ok = true, stdout = tostring(simulator == true) }
      end
      assert(args[2] == "rex" and args[3] == "state")
      return { ok = true, stdout = state or "document diff" }
    end,
    json = { decode = function(text)
      assert(text == "extensions")
      return items
    end },
    action = function(spec) actions[spec.name] = spec end,
    bind = function(key, name)
      assert(actions[name], "Bound a hidden action: " .. name)
      bindings[key] = name
    end,
    ui = { pick = function(prompt)
      prompts[#prompts + 1] = prompt
      if not answer then return nil, "cancelled" end
      return answer
    end },
    session = { new_window = function(pane)
      panes[#panes + 1] = pane.layout.block.options.command
    end },
  }
  local open = io.open
  io.open = function(path, ...)
    if path == "/System/Library/CoreServices/SystemVersion.plist" then
      return { close = function() end }
    end
    return open(path, ...)
  end
  plugin.setup({
    bin = { "/client/leaf" },
    keys = { board = "b", review_branch = "d", voice = "v", extension = "e" },
    ask_key = "a",
  })
  io.open = open
  assert(queries == 1 and #panes == 0 and #prompts == 0)
end

local function builtin(id, enabled)
  return { id = id, kind = "builtin", installed = true, enabled = enabled }
end

local reading = { "play", "stop", "faster", "slower", "next_sentence", "previous_sentence", "voice" }
local features = {
  reader = { "open", "reader_font" },
  docs = { "docs" },
  board = { "board" },
  browser = { "browser", "browser_bar" },
  sim = { "simulator", "simulator_install" },
  git = { "git" },
  diff = { "diff", "review_staged", "review_branch" },
  review = { "review_changes" },
  plan = { "review_plan" },
  agents = { "agent", "ask" },
  pr = { "pr" },
  aloud = reading,
}
for disabled in pairs(features) do
  local items = {}
  for id in pairs(features) do items[#items + 1] = builtin(id, id ~= disabled) end
  reload(items)
  for id, names in pairs(features) do
    for _, name in ipairs(names) do
      local hidden = id == disabled
      assert((actions["leaf_" .. name] == nil) == hidden, disabled .. ": " .. name)
    end
  end
  if disabled == "agents" then assert(not bindings.a)
  else assert(bindings.a == "leaf_ask", "A document or a diff still supports questions") end
end

reload({ builtin("reader", false), builtin("diff", false) })
assert(not actions.leaf_ask and not bindings.a)
reload({ builtin("sim", true), builtin("audio", false), builtin("reader", true), builtin("aloud", true) }, "document", true)
assert(actions.leaf_simulator and not actions.leaf_simulator_install)
assert(actions.leaf_play and bindings.v == "leaf_voice", "Playing a song is separate from reading aloud")
reload(nil)
assert(actions.leaf_board and bindings.b == "leaf_board" and not actions.leaf_extension)
reload("not a list")
assert(actions.leaf_board and not actions.leaf_extension)

local remote = { server = "host" }
local custom = {}
for id in pairs(features) do custom[#custom + 1] = builtin(id, false) end
reload(custom)
assert(not actions.leaf_ask and not actions.leaf_open and not actions.leaf_board)
assert(not pcall(actions.leaf_extension.run, {}) and #panes == 0)
actions.leaf_extension.run(remote)
assert(#panes == 1 and #prompts == 0, "A host can have commands even if the client has none")

reload({
  builtin("board", false),
  builtin("browser", true),
  { id = "local-tool", kind = "community", enabled = true, installed = true, description = "A\ncommand" },
  { id = "off", kind = "community", enabled = false, installed = true },
  { id = "missing", kind = "community", enabled = true, installed = false },
  { id = "--flag", kind = "community", enabled = true, installed = true },
  { id = "not; a command", kind = "community", enabled = true, installed = true },
})
assert(bindings.e == "leaf_extension" and not bindings.b)
local run = actions.leaf_extension.run
run({})
assert(#panes == 0 and #prompts == 1, "A sole extension still needs an explicit choice")
assert(#prompts[1].items == 1 and prompts[1].items[1].id == "local-tool")
assert(prompts[1].items[1].subtitle == "A command")
answer = "off"
run({})
assert(#panes == 0)
answer = "local-tool"
run({})
assert(#panes == 1 and #panes[1] == 4)
assert(table.concat(panes[1], " ") == "/client/leaf extension run local-tool")

run(remote)
assert(#panes == 2 and #prompts == 3 and queries == 1)
local host = table.concat(panes[2], " ")
assert(host:find('exec "$leaf" extension run', 1, true))
assert(not host:find("read -r id", 1, true))
assert(not host:find("local-tool", 1, true) and not host:find("/client/", 1, true))
assert(not host:find("cargo install", 1, true))
actions.leaf_browser_bar.run(remote)
assert(table.concat(panes[3], " ", 5) == "browser bar toggle")
actions.leaf_ui.run(remote)
assert(table.concat(panes[4], " ", 5) == "ui toggle")
rex.ui = nil
run({})
assert(table.concat(panes[5], " ") == "/client/leaf extension run")
local split
rex.session.new_split = function(spec) split = spec end
rex.block = { call = function(_, method, args)
  assert(method == "process" and args.block_id == "origin")
  return { foreground = { cwd = "/a b/$(not-run)" } }
end }
actions.leaf_manage_extensions.run({ block_id = "origin" })
assert(split.anchor_id == "origin" and split.focus)
local options = split.layout.block.options
assert(options.cwd == "/a b/$(not-run)" and table.concat(options.command, " ") == "/client/leaf extension manage")

reload({ builtin("docs", true), builtin("agents", true), builtin("aloud", true) }, "document")
local sent
local pid = 79
rex.block = { call = function(_, method, args)
  assert(args.block_id == "manual")
  if method == "program_status" then
    return { records = { { id = "leaf/reader", owner = { pid = 79 } } } }
  elseif method == "process" then
    return { foreground = { name = "leaf", pid = pid } }
  elseif method == "write" then
    sent = args.data
  else
    error(method)
  end
end }
rex.session.list_blocks = function() return { blocks = {} } end
actions.leaf_play.run({ block_id = "manual" })
assert(sent == "\27[24~play\r")
sent, pid = nil, 80
assert(not pcall(actions.leaf_play.run, { block_id = "manual" }) and not sent)

reload({})
assert(not actions.leaf_board and not actions.leaf_browser and not actions.leaf_open)
actions.leaf_manage_extensions.run(remote)
local manage = table.concat(panes[1], " ")
assert(manage:find('extension manage', 1, true))
assert(not manage:find("/client/", 1, true) and not manage:find("cargo install", 1, true))
reload({ { id = "models", installed = true, enabled = true, opens_files = true, kind = "builtin" } })
assert(actions.leaf_open and not actions.leaf_reader_font and not actions.leaf_voice)

print("Rex respects built-in switches and runs only the chosen extension on the session host.")
