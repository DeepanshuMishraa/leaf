-- From the repository root: lua tests/rex_simulator_palette.lua
local actions = {}
local devices, choice, dismissed, picker, command
local iphone = { id = "iphone-id", detail = "booted" }
local pixel_8 = { id = "android-Pixel_8", detail = "" }
local pixel_9 = { id = "android-Pixel_9", detail = "booted" }

rex = {
  exec = function(args)
    if args[2] == "config" then return { ok = true, stdout = "true" } end
    if args[2] == "sim" then return { ok = true, stdout = "devices" } end
    return { ok = false }
  end,
  json = {
    decode = function(value)
      assert(value == "devices")
      return devices
    end,
  },
  action = function(action) actions[action.name] = action.run end,
  bind = function() end,
  session = {
    new_window = function(args) command = args.layout.block.options.command end,
  },
  ui = {
    pick = function(spec)
      picker = spec
      return choice, dismissed
    end,
  },
}
dofile("lua/leaf/init.lua").setup({ bin = { "leaf-test" } })

local open_android = assert(actions.leaf_android_simulator, "Run this test on macOS")

devices, choice = { iphone, pixel_9, pixel_8 }, pixel_8.id
open_android({})
assert(#picker.items == 2 and picker.items[1] == pixel_9 and picker.items[2] == pixel_8)
assert(command[#command] == pixel_8.id, "A running AVD must not override the selection")

command, choice, dismissed = nil, nil, "cancelled"
open_android({})
assert(command == nil, "Cancelling must not open a pane")

devices, picker = { iphone, pixel_9 }, nil
open_android({})
assert(picker == nil and command[#command] == pixel_9.id)

devices = { iphone }
local ok, failure = pcall(open_android, {})
assert(not ok and failure:find("no Android phone emulator", 1, true))

actions.leaf_simulator({}, { udid = iphone.id })
assert(command[#command] == iphone.id)

print("Rex chooses among Android devices, including running ones, and opens a sole device directly.")
