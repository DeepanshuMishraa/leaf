local actions, plugin, block, sent = {}
local checks = {}
local creator = "app.dipxsy.leaf"
local listed = { creators = { {
  name = creator, plugin = creator,
  flavors = { { name = "docs", flavor = creator .. ".docs" } },
} } }

rex = {
  plugin = function(spec) plugin = spec end,
  action = function(spec) actions[spec.name] = spec.run end,
  bind = function() end,
  exec = function(argv, options)
    if argv[3] == "--block-args" then
      checks[#checks + 1] = { argv = argv, options = options }
      return { ok = options.stdin == '["--docs-pane","git log"]' }
    end
    return { ok = true, stdout = "document diff" }
  end,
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
rex.json = { encode = function(args) return '["' .. table.concat(args, '","') .. '"]' end }
local ctx = { block_id = "reader" }
actions.leaf_docs(ctx, { query = "git log" })
assert(#checks == 1 and table.concat(checks[1].argv, " ") == "/bin/leaf rex --block-args")
assert(checks[1].options.timeout == 5 and checks[1].options.env.PATH)
assert(block.flavor == creator .. ".docs" and block.options.command == nil)
assert(block.options.cwd == "/books")
assert(block.options.args[1] == "--docs-pane" and block.options.args[2] == "git log")
actions.leaf_stop(ctx)
assert(sent == "stop")
actions.leaf_ask(ctx, { question = "Why\nthis?" })
assert(sent == "ask Why this?")

actions.leaf_docs(ctx, { query = "--database-url=postgres://localhost/db" })
assert(#checks == 2 and table.concat(checks[2].argv, " ") == "/bin/leaf rex --block-args")
assert(checks[2].options.stdin == '["--docs-pane","--database-url=postgres://localhost/db"]')
assert(block.flavor == "com.superlogical.terminal.shell" and block.options.args == nil)

listed = nil
actions.leaf_docs(ctx, { query = "git log" })
assert(#checks == 2)
assert(block.flavor == "com.superlogical.terminal.shell")
assert(table.concat(block.options.command, " ") == "/bin/leaf docs --docs-pane git log")
rex.json = nil
leaf.setup({ resume = false })
assert(plugin.command[#plugin.command] == "--no-resume")
