-- From the repository root: lua tests/rex_simulator_palette.lua
local actions = {}
local devices, choice, dismissed, picker, command
local iphone = { id = "iphone-id", detail = "booted" }
local ipad = { id = "ipad-id", title = "iPad Air", detail = "" }
local pixel_8 = { id = "android-Pixel_8", detail = "" }
local pixel_9 = { id = "android-Pixel_9", detail = "booted" }
local adb_phone = { id = "adb-127.0.0.1:15555", detail = "booted" }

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

local open = actions.leaf_simulator
assert(open, "Run this test on macOS")
assert(actions.leaf_android_simulator == nil, "One action asks for the platform")

-- Answers each palette question in turn.
local answers, asked
rex.ui.pick = function(spec)
  asked[#asked + 1] = spec
  local answer = table.remove(answers, 1)
  if answer == nil then return nil, "cancelled" end
  return answer
end
local function run(...)
  command, asked, answers = nil, {}, { ... }
  return pcall(open, {}, {})
end

devices = { iphone, pixel_9, pixel_8 }
assert(run("android", pixel_8.id))
assert(asked[1].items[1].id == "ios" and asked[1].items[2].id == "android")
assert(asked[1].items[2].subtitle == "2 Android devices")
assert(#asked[2].items == 2 and asked[2].items[1] == pixel_9 and asked[2].items[2] == pixel_8)
assert(command[#command] == pixel_8.id, "A running AVD must not override the selection")

assert(run("ios"))
assert(#asked == 1 and command[#command] == iphone.id, "A sole iPhone opens without a second question")

assert(run())
assert(command == nil and #asked == 1, "Cancelling the platform must not open a pane")

assert(run("android"))
assert(command == nil and #asked == 2, "Cancelling the device must not open a pane")

devices = { iphone }
local ok, failure = run("android")
assert(not ok and failure:find("no Android device found", 1, true))

devices = { iphone, ipad, pixel_8 }
assert(run("ios", ipad.id))
assert(#asked[2].items == 2 and asked[2].items[2] == ipad)
assert(command[#command] == ipad.id, "An iPad can be selected alongside a running iPhone")

devices = { ipad }
assert(run("ios"))
assert(#asked == 1 and command[#command] == ipad.id, "A sole iPad opens directly")

devices = { iphone, adb_phone }
assert(run("android"))
assert(asked[1].items[2].subtitle == "1 Android device")
assert(#asked == 1 and command[#command] == adb_phone.id, "An adb-<serial> device belongs to Android")

actions.leaf_simulator({}, { udid = iphone.id })
assert(command[#command] == iphone.id)

print("Rex asks for iOS or Android, then a device, and opens a sole device directly.")
