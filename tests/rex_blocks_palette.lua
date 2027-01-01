local actions, plugin, block, sent = {}
local creator = "app.dipxsy.leaf"
local listed = { creators = { {
  name = creator, plugin = creator,
  flavors = { { name = "docs", flavor = creator .. ".docs" } },
} } }

rex = {
  plugin = function(spec) plugin = spec end,
  action = function(spec) actions[spec.name] = spec.run end,
  bind = function() end,
  exec = function() return { ok = true, stdout = "document diff" } end,
  call = function(method)
    assert(method == "block_creator.list")
    return listed
  end,
  block = {
    call = function(name, method, args)
      assert(name == creator and args.block_id == "reader")
      if method == "leaf_context" then return { cwd = "/books", reader = "document" } end
      assert(method == "reader_command" and args.data == nil)
      sent = args.command
      return {}
    end,
  },
  session = {
    new_split = function(spec) block = spec.layout.block end,
  },
}

local leaf = dofile("lua/leaf/init.lua")
leaf.setup({ bin = { "/bin/leaf" } })
assert(plugin.name == creator and table.concat(plugin.command, " ") == "/bin/leaf rex --blocks")
local ctx = { block_id = "reader" }
actions.leaf_docs(ctx, { query = "git log" })
assert(block.flavor == creator .. ".docs" and block.options.command == nil)
assert(block.options.cwd == "/books")
assert(block.options.args[1] == "--docs-pane" and block.options.args[2] == "git log")
actions.leaf_stop(ctx)
assert(sent == "stop")
actions.leaf_ask(ctx, { question = "Why\nthis?" })
assert(sent == "ask Why this?")

listed = nil
actions.leaf_docs(ctx, { query = "git log" })
assert(block.flavor == "com.superlogical.terminal.shell")
assert(table.concat(block.options.command, " ") == "/bin/leaf docs --docs-pane git log")
leaf.setup({ resume = false })
assert(plugin.command[#plugin.command] == "--no-resume")
