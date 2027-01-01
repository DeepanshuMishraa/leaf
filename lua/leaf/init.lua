-- leaf for Rex: read documents in a pane, ask an agent pane about a
-- selection, review diffs, and read aloud in a voice picked from the palette.
--
-- `leaf rex install` loads this from Rex's config (~/.config/rex/init.lua,
-- or %AppData%\rex\init.lua on Windows):
--
--   dofile("/path/to/plugins/leaf/init.lua").setup({ bin = { "/path/to/leaf" } })
--
-- Rex runs these actions on this machine even for a session on a remote
-- host; their pane and block calls go to the host. So a pane opened there
-- runs leaf there. Leaf blocks accept reader_command. Terminal panes use
-- the bootstrap below and receive F12, one command line, and enter.

local M = {}

local SHELL = "com.superlogical.terminal.shell"
local TERMINAL = "com.superlogical.terminal"
local LEAF = "app.dipxsy.leaf"
local RECORD = "leaf/reader"
local DIFF_RECORD = "leaf/diff"
-- Asks the agent pane about the selection, in a document or a diff. `cmd`
-- is the Mac's key; a Windows client uses `ctrl`. `setup` takes `ask_key` to
-- change it.
local WINDOWS = os.getenv("OS") == "Windows_NT"
local ASK_KEY = WINDOWS and "shift+ctrl+a" or "shift+cmd+a"
local WAKE = "\27[24~"

-- Where this machine looks for leaf and rex. A Windows client keeps the PATH
-- it has, since these are Unix folders; `bin` names its leaf.exe. Actions in
-- a session on a remote host run leaf on that host.
local DEFAULT_PATH = table.concat({
  (os.getenv("HOME") or "") .. "/.local/bin",
  (os.getenv("HOME") or "") .. "/.cargo/bin",
  "/opt/homebrew/bin",
  "/usr/local/bin",
  "/usr/bin",
  "/bin",
}, ":")

local HOST_LEAF = [[
leaf=$(command -v leaf 2>/dev/null || true)
if [ -z "$leaf" ] && [ -x "$HOME/.local/bin/leaf" ]; then
  leaf="$HOME/.local/bin/leaf"
fi
[ -n "$leaf" ] || leaf="$HOME/.cargo/bin/leaf"
]]

-- Runs leaf on the host, installing it with cargo when it isn't there.
local BOOTSTRAP = HOST_LEAF .. [[
if [ ! -x "$leaf" ]; then
  install_source=${LEAF_REX_INSTALL_SOURCE:-registry}
  case "$install_source" in
    registry|github-first) ;;
    none)
      printf 'Automatic installation is off. Install Leaf on the host and retry.\n'
      printf 'Press enter to close.'; read -r _; exit 1 ;;
    *)
      printf 'Set LEAF_REX_INSTALL_SOURCE to registry, github-first or none on the host and retry.\n'
      printf 'Press enter to close.'; read -r _; exit 1 ;;
  esac
  cargo=$(command -v cargo 2>/dev/null || echo "$HOME/.cargo/bin/cargo")
  if [ ! -x "$cargo" ]; then
    printf 'leaf isn'"'"'t on %s, and cargo isn'"'"'t either.\n' "$(uname -n)"
    printf 'Install Rust from https://rustup.rs, then retry. Or install Leaf on the host first.\n'
    printf 'Press enter to close.'; read -r _; exit 1
  fi
  install_leaf() {
    if [ "$install_source" = github-first ]; then
      repo=https://github.com/DeepanshuMishraa/leaf
      if command -v curl >/dev/null 2>&1 &&
         release=$(curl -q --proto '=https' -fsSIL --max-time 10 -o /dev/null -w '%{url_effective}' "$repo/releases/latest"); then
        tag=${release##*/}
        if [ "$release" = "$repo/releases/tag/$tag" ] && printf '%s\n' "$tag" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+$'; then
          printf 'Installing leaf %s on %s with Cargo…\n' "$tag" "$(uname -n)"
          "$cargo" install leaf-reader --locked --git "$repo" --tag "$tag" && return 0
        fi
      fi
      printf 'Could not install the GitHub release. The registry version may be older.\n'
    fi
    printf 'Installing leaf on %s from the Cargo registry…\n' "$(uname -n)"
    "$cargo" install leaf-reader
  }
  if ! install_leaf; then
    printf '\nleaf couldn'"'"'t be built here. The output above says why.\n'
    printf 'Press enter to close.'; read -r _; exit 1
  fi
fi
exec "$leaf" "$@"
]]

-- Trust rules for the commands leaf reports with OSC 7577 (Program Resume),
-- so Rex starts a reader, diff, pull request, Git workspace, whiteboard or
-- docs page again after it restarts. Each rule trusts one command shape with
-- nothing after it. Others, such as a diff with options, need your own rule.
-- `setup({ resume = false })` leaves them out.
local function trust_resume()
  if WINDOWS or type(rex.set) ~= "function" or type(rex.match) ~= "table" then return end
  local match = rex.match
  local home = os.getenv("HOME")
  local file = { match.name }
  if home ~= nil and home ~= "" and type(match.under) == "function" then
    local ok, under = pcall(match.under, home)
    if ok then file[#file + 1] = under end
  end
  local rules = {
    ["leaf-home"] = { { "leaf" } },
    ["leaf-diff"] = { { "leaf", "diff" } },
    ["leaf-git"] = { { "leaf", "git" } },
    ["leaf-pr"] = { { "leaf", "pr" }, { "leaf", "pr", match.id }, { "leaf", "mr" }, { "leaf", "mr", match.id } },
  }
  -- `leaf docs --here` reports one argument per word of its query. A word
  -- with characters `match.name` refuses, such as `get()`, needs your own rule.
  rules["leaf-docs"] = {}
  for words = 1, 4 do
    local docs = { "leaf", "docs", "--here" }
    for _ = 1, words do docs[#docs + 1] = match.name end
    rules["leaf-docs"][words] = docs
  end
  for i, path in ipairs(file) do
    rules["leaf-file-" .. i] = { { "leaf", path } }
    rules["leaf-open-" .. i] = { { "leaf", "open", path } }
    -- `leaf open --browser report.pdf` and the like pick a viewer for one file.
    rules["leaf-viewer-" .. i] = {
      { "leaf", "--browser", path },
      { "leaf", "--reader", path },
      { "leaf", "open", "--browser", path },
      { "leaf", "open", "--reader", path },
    }
    rules["leaf-git-" .. i] = { { "leaf", "git", path } }
    rules["leaf-board-" .. i] = { { "leaf", "board", path } }
  end
  for name, commands in pairs(rules) do
    for n, command in ipairs(commands) do
      local key = "resume.trust." .. name .. (n > 1 and ("-" .. n) or "")
      local ok, err = pcall(rex.set, key, { command = command })
      if not ok then rex.log("warn", "leaf: couldn't add " .. key .. ": " .. tostring(err)) end
    end
  end
end

function M.setup(opts)
  opts = opts or {}
  local bin = opts.bin or { "leaf" }
  if type(bin) == "string" then bin = { bin } end
  if opts.resume ~= false then trust_resume() end
  local env = {}
  if opts.path ~= nil or not WINDOWS then env.PATH = opts.path or DEFAULT_PATH end

  local function argv(...)
    local out = {}
    for _, part in ipairs(bin) do out[#out + 1] = part end
    for _, part in ipairs({ ... }) do out[#out + 1] = part end
    return out
  end

  if rex.plugin and not WINDOWS then
    local command = argv("rex", "--blocks")
    if opts.resume == false then command[#command + 1] = "--no-resume" end
    rex.plugin{ name = LEAF, command = command }
  end

  local function leaf_block(view, args, dir)
    if not view or type(rex.call) ~= "function" then return end
    local ok, listed = pcall(rex.call, "block_creator.list", {})
    if not ok then return end
    for _, creator in ipairs(listed and listed.creators or {}) do
      if creator.name == LEAF and creator.plugin == LEAF then
        for _, item in ipairs(creator.flavors or {}) do
          if item.name == view then
            local options = { cwd = dir }
            if args and #args > 0 then
              local checked, result = pcall(function()
                return rex.exec(argv("rex", "--block-args"), {
                  env = env, stdin = rex.json.encode(args), timeout = 5,
                })
              end)
              if not checked or not result or not result.ok then return end
              options.args = args
            end
            return { flavor = item.flavor, options = options }
          end
        end
      end
    end
  end

  -- The command for a pane: this machine's leaf, or the host's.
  local function pane_command(ctx, ...)
    if ctx.server == nil then return argv(...) end
    local out = { "sh", "-c", BOOTSTRAP, "leaf" }
    for _, part in ipairs({ ... }) do out[#out + 1] = part end
    return out
  end

  local function file_path(url)
    if type(url) ~= "string" then return nil end
    local path = url:match("^file://[^/]*(/.*)$")
    if path == nil then return nil end
    path = path:gsub("%%(%x%x)", function(hex)
      return string.char(tonumber(hex, 16))
    end)
    -- A Windows path comes as /C:/Users/...
    return path:match("^/(%a:/.*)$") or path
  end

  -- Where the program in front works, which is right for a reader too; or
  -- else what the shell last reported.
  local function cwd(ctx)
    if ctx.block_id == nil then return nil end
    if rex.plugin and not WINDOWS then
      local view = rex.block.call(LEAF, "leaf_context", { block_id = ctx.block_id })
      if view and view.cwd then return view.cwd end
    end
    local info = rex.block.call(TERMINAL, "process", { block_id = ctx.block_id })
    if type(info) == "table" and type(info.foreground) == "table"
      and type(info.foreground.cwd) == "string" and info.foreground.cwd ~= "" then
      return info.foreground.cwd
    end
    local pwd = rex.block.call(TERMINAL, "pwd", { block_id = ctx.block_id })
    if type(pwd) ~= "table" then return nil end
    return file_path(pwd.pwd)
  end

  local function layout_for(label, command, dir, view, args)
    local block = leaf_block(view, args, dir)
    if block then
      block.label = label
      return { block = block }
    end
    local options = { command = command }
    if dir ~= nil and dir ~= "" then options.cwd = dir end
    return { block = { flavor = SHELL, label = label, options = options } }
  end

  local function open_pane(ctx, label, command, dir, view, args)
    local layout = layout_for(label, command, dir, view, args)
    if ctx.block_id == nil then
      local _, err = rex.session.new_window{ label = label, layout = layout, focus = true }
      if err ~= nil then error("leaf: couldn't open a tab: " .. tostring(err), 0) end
      return
    end
    local _, err = rex.session.new_split{
      anchor_id = ctx.block_id,
      direction = "horizontal",
      side = "after",
      focus = true,
      layout = layout,
    }
    if err ~= nil then error("leaf: couldn't open a pane: " .. tostring(err), 0) end
  end

  -- Runs leaf in the pane the palette was called from: typed at its prompt,
  -- or in place of the document it shows; beside it when it's busy. On a
  -- remote host, a new pane beside, which can install leaf there first.
  local function place(ctx, label, view, ...)
    if ctx.server ~= nil or ctx.block_id == nil then
      open_pane(ctx, label, pane_command(ctx, view, ...), cwd(ctx), view, { ... })
      return
    end
    local merged = { REX_SESSION = ctx.session_id or "" }
    for key, value in pairs(env) do merged[key] = value end
    local command = argv("rex", "place", ctx.block_id, label, "--", view, ...)
    if rex.plugin and not WINDOWS then
      local result, err = rex.exec(command, { env = merged, timeout = 15 })
      if not result or not result.ok then
        error((result and result.stderr) or "leaf: couldn't open a block: " .. tostring(err), 0)
      end
      return
    end
    local _, err = rex.exec.start(command, { env = merged, detach = true })
    if err ~= nil then
      error("leaf: couldn't start leaf (" .. tostring(err) .. "). Install it with `cargo install leaf-reader --locked --git https://github.com/DeepanshuMishraa/leaf`.", 0)
    end
  end

  -- A picker floating over the window, like Rex's own; it closes when its
  -- program exits.
  local function popover(ctx, label, dir, view, ...)
    local command = pane_command(ctx, view, ...)
    local _, err = rex.session.new_layer{
      bounds = { 0.22, 0.1, 0.56, 0.62 },
      focus = true,
      layout = layout_for(label, command, dir, view, { ... }),
    }
    if err ~= nil then error("leaf: couldn't open the picker: " .. tostring(err), 0) end
  end

  -- Asking in Rex's palette -------------------------------------------------
  --
  -- Rex 17 and later can ask a question in its own command palette
  -- (`rex.ui.pick` or `rex.ui.input`). Pickers fall back to leaf's popover when
  -- no app can show the question or the Rex here is older. leaf prints the
  -- rows as JSON. On a remote host the files and agents are the host's, so
  -- those keep the popover, which runs leaf there.

  -- Reasons a prompt couldn't be shown, for which leaf's own picker stands in.
  local FALL_BACK = { unsupported = true, failed = true }

  -- Whether this Rex has palette prompts at all, checked before listing
  -- anything slow, so an older Rex goes straight to leaf's picker.
  local function can_ask()
    return type(rex.ui) == "table" and type(rex.ui.pick) == "function"
  end

  -- The answer; or nil and a reason, `fallback` when leaf's picker should ask.
  local function ask(spec)
    if type(rex.ui) ~= "table" then return nil, "fallback" end
    local prompt = rex.ui.pick
    if spec.items == nil then prompt = rex.ui.input end
    if type(prompt) ~= "function" then return nil, "fallback" end
    local answer, reason, detail = prompt(spec)
    if answer ~= nil then return answer end
    if FALL_BACK[reason] then
      if detail ~= nil then rex.log("warn", "leaf: palette prompt failed: " .. tostring(detail)) end
      return nil, "fallback"
    end
    if reason == "busy" then
      error("leaf: Rex is already asking something else. Answer or close that, then try again.", 0)
    end
    -- cancelled, timeout, or no app connected to answer: nothing to do.
    return nil, reason
  end

  -- What leaf prints as JSON for `...`, or nil and why it couldn't.
  local function leaf_json(...)
    local result = rex.exec(argv(...), { env = env, timeout = 15 })
    if result == nil then return nil, "leaf didn't start" end
    if not result.ok then
      local why = (result.stderr or ""):gsub("^%s+", ""):gsub("%s+$", "")
      return nil, why ~= "" and why or "leaf exited with an error"
    end
    local ok, value = pcall(rex.json.decode, result.stdout or "")
    if not ok or type(value) ~= "table" then
      return nil, "leaf printed something that isn't a list (" .. tostring(value) .. ")"
    end
    return value
  end

  -- Asks with the rows `leaf <command> --list` prints; `fallback` when the
  -- palette can't ask or the list didn't come, so leaf's picker still opens.
  local function ask_from(command, spec)
    if not can_ask() then return nil, "fallback" end
    local items, err = leaf_json(command, "--list")
    if items == nil then
      rex.log("warn", "leaf: couldn't list " .. command .. ": " .. tostring(err))
      return nil, "fallback"
    end
    spec.items = items
    return ask(spec)
  end

  -- Browses for a document in the palette, from `dir`: folders open in place,
  -- and a path or link can be typed. The target; or nil and a reason.
  -- A first listing that fails (the pane's folder is gone, say) hands over to
  -- leaf's home screen; a later one keeps the folder shown and says why.
  local function pick_document(dir)
    if not can_ask() then return nil, "fallback" end
    local listing, err = leaf_json("open", "--list", dir, "--recent")
    if listing == nil then
      rex.log("warn", "leaf: couldn't list " .. tostring(dir) .. ": " .. tostring(err))
      return nil, "fallback"
    end
    local title = listing.title
    while true do
      if listing.kind == "document" then return listing.target end
      local answer, reason = ask{
        title = title,
        placeholder = "Filter, or type a path or a link",
        items = listing.items,
        allow_other = true,
      }
      if answer == nil then return nil, reason end
      local next_path
      if type(answer) == "table" then
        local text = (answer.text or ""):match("^%s*(.-)%s*$")
        if text:match("^[Hh][Tt][Tt][Pp][Ss]?://") then return text end
        if text == "" then return nil, "cancelled" end
        local first = text:sub(1, 1)
        -- On Unix a backslash is part of a file name, and `a:` is a folder name.
        local absolute = first == "/" or first == "~"
          or (WINDOWS and (first == "\\" or text:match("^%a:[/\\]") ~= nil))
        next_path = absolute and text or (listing.dir .. "/" .. text)
      elseif answer:sub(1, 4) == "dir:" then
        next_path = answer:sub(5)
      else
        return (answer:gsub("^open:", ""))
      end
      local next_listing, next_err = leaf_json("open", "--list", next_path)
      if next_listing == nil then
        title = tostring(next_err):gsub("^leaf: ", "")
      else
        listing, title = next_listing, next_listing.title
      end
    end
  end

  -- Readers -----------------------------------------------------------------

  -- A pane shows a leaf document (or, with `diffs`, a diff) while the record
  -- leaf left is owned by the process in front.
  local function reader_in(block_id, diffs)
    local native = rex.plugin and rex.block.call(LEAF, "leaf_context", { block_id = block_id })
    if native then
      if native.reader == "document" or (diffs and native.reader == "diff") then
        return { block_id = block_id, native = true }
      end
      return nil
    end
    local status = rex.block.call(TERMINAL, "program_status", { block_id = block_id })
    if type(status) ~= "table" or type(status.records) ~= "table" then return nil end
    local record
    for _, r in ipairs(status.records) do
      if r.id == RECORD or (diffs and r.id == DIFF_RECORD) then record = r end
    end
    if record == nil then return nil end
    local info = rex.block.call(TERMINAL, "process", { block_id = block_id })
    local front = type(info) == "table" and info.foreground or nil
    -- Rex on Windows names a process by its file.
    if type(front) ~= "table" or (front.name ~= "leaf" and front.name ~= "leaf.exe") then return nil end
    local owner = record.owner
    if type(owner) == "table" and owner.pid ~= front.pid then return nil end
    return { block_id = block_id }
  end

  -- The focused pane when it is a reader, or else the first reader in the session.
  local function find_reader(ctx, diffs)
    if ctx.block_id ~= nil then
      local here = reader_in(ctx.block_id, diffs)
      if here ~= nil then return here end
    end
    local listed = rex.session.list_blocks{ session_id = ctx.session_id }
    if type(listed) ~= "table" or type(listed.blocks) ~= "table" then return nil end
    for _, block in ipairs(listed.blocks) do
      if block.block_id ~= nil and block.block_id ~= ctx.block_id then
        local found = reader_in(block.block_id, diffs)
        if found ~= nil then return found end
      end
    end
    return nil
  end

  local NO_READER = "leaf: no document is open in a Leaf pane in this session."
    .. " Open one with Leaf: Open Document, then try again."

  local function tell(reader, line)
    local clean = line:gsub("[%c]", " ")
    local payload = reader.native and { command = clean } or { data = WAKE .. clean .. "\r" }
    payload.block_id = reader.block_id
    local _, err = rex.block.call(reader.native and LEAF or TERMINAL,
      reader.native and "reader_command" or "write", payload)
    if err ~= nil then
      error("leaf: couldn't reach the Leaf pane (" .. tostring(err) .. "). The document is unchanged.", 0)
    end
  end

  local function focus(block_id)
    rex.session.focus_block{ block_id = block_id }
  end

  -- Rex loads the palette on the client. Older versions of leaf don't have
  -- an extension list, so keep their built-in actions.
  local extensions = type(rex.json) == "table"
    and leaf_json("extension", "list", "--installed", "--json")
  local builtins, commands = {}, {}
  local opens_files = false
  for _, item in ipairs(extensions or {}) do
    if type(item) == "table" and type(item.id) == "string" then
      local active = item.enabled == true and item.installed == true
      if item.kind == "builtin" then
        builtins[item.id] = active
        if active and item.opens_files then opens_files = true end
      elseif item.kind == "community" and active and #item.id <= 64 and item.id:match("^[a-z][a-z0-9-]*$") then
        commands[#commands + 1] = {
          id = item.id,
          title = item.id,
          subtitle = type(item.description) == "string" and item.description:gsub("%c", " ") or "",
          prompts = type(item.prompts) == "table" and item.prompts or {},
        }
      end
    end
  end

  local function on_mac()
    local file = io.open("/System/Library/CoreServices/SystemVersion.plist", "r")
    if file == nil then return false end
    file:close()
    return true
  end

  local function enabled(feature)
    return not feature or not extensions or builtins[feature] == true
      or (feature == "open" and (opens_files or builtins.reader == true))
      or (feature == "sim" and not on_mac())
  end

  local function action(feature, spec)
    if not enabled(feature) then return end
    rex.action(spec)
    local key = opts.keys and opts.keys[spec.name:match("^leaf_(.+)$")]
    if key then rex.bind(key, spec.name) end
  end

  -- Opening -----------------------------------------------------------------

  action("browser", {
    name = "leaf_browser",
    title = "Leaf: Open Browser",
    description = "Open Terminal Browser in a pane beside this one, or use WebKit on macOS if it isn't installed.",
    category = "Leaf",
    keywords = "leaf browser web webkit safari website url localhost",
    args = { url = "string?" },
    run = function(ctx, args)
      -- The terminal draws the browser, so on a remote host it runs there
      -- and shows here, if the host is a Mac.
      local url = args and args.url
      if url ~= nil and url ~= "" then
        -- The first argument to leaf browser can also select a command or mode.
        -- A file with a reserved name can still be opened as ./setup, for example.
        if url == "setup" or url == "install" or url == "bar" or url:sub(1, 1) == "-" then
          error("leaf: expected a browser destination, not a command or option.", 0)
        end
        local trimmed = url:match("^%s*(.-)%s*$")
        if url:find("%c") or trimmed == "" then
          error("leaf: invalid browser destination.", 0)
        end
        local lower = trimmed:lower()
        if lower:match("^https?:") then
          -- The host sits after any user information and before any port.
          local authority = lower:match("^https?://([^/?#]*)") or ""
          local hostport = authority:match("^.*@(.*)$") or authority
          local host, rest
          if hostport:sub(1, 1) == "[" then
            host, rest = hostport:match("^%[([^%]]+)%](.*)$")
          else
            host, rest = hostport:match("^([^:]*)(.*)$")
          end
          local port = rest and (rest == "" and "" or rest:match("^:(%d*)$"))
          if not host or host == "" or not port or (port ~= "" and tonumber(port) > 65535)
            or trimmed:find("%s") then
            error("leaf: invalid browser destination.", 0)
          end
          url = trimmed
        end
        open_pane(ctx, "browser", pane_command(ctx, "browser", url), cwd(ctx), "browser", { url })
      else
        open_pane(ctx, "browser", pane_command(ctx, "browser"), cwd(ctx), "browser")
      end
    end,
  })

  -- The simulator pane runs on macOS only, and only once `leaf sim install`
  -- has downloaded its models and set `[simulator] enabled = true` in
  -- leaf's config. Until then the palette offers the install instead; after
  -- it, leaf has Rex reload this file.
  -- Asks leaf, which reads config.toml with its own TOML parser, so any
  -- way of writing `[simulator] enabled = true` counts the same here.
  local function simulator_enabled()
    local result = rex.exec(argv("config", "--simulator"), { env = env, timeout = 5 })
    return result ~= nil and result.ok and (result.stdout or ""):match("^%s*true") ~= nil
  end

  -- Rex closes command panes when their program exits. Leave a failed
  -- launch visible so the person can read the error before dismissing it.
  local function hold_on_failure(command)
    local out = { "/bin/sh", "-c", [[
"$@"
status=$?
if [ "$status" -ne 0 ]; then
  printf '\nPress Enter to close.'
  read -r _
fi
exit "$status"
]], "leaf" }
    for _, word in ipairs(command) do out[#out + 1] = word end
    return out
  end

  local function open_simulator(ctx, udid)
    open_pane(ctx, "simulator", hold_on_failure(argv("sim", "open", udid)), cwd(ctx), "sim", { "open", udid })
  end

  -- In a session on a remote host the pane draws the simulator itself (the
  -- terminal shows it wherever the client is), and the host picks the
  -- device: it can't be listed from here. pane_command puts its words last,
  -- so the udid can follow them. Not table.unpack: Rex runs Lua 5.1, which
  -- doesn't have it.
  local function open_simulator_on_host(ctx, udid)
    local command = pane_command(ctx, "sim", "open")
    if udid ~= nil and udid ~= "" then command[#command + 1] = udid end
    open_pane(ctx, "simulator", hold_on_failure(command), cwd(ctx), "sim", { "open", udid })
  end

  -- What to create for each platform when none of its devices is installed.
  local PLATFORMS = {
    { id = "ios", title = "iOS", icon = "iphone", noun = "iPhone or iPad simulator",
      missing = "Create an iPhone Duo, iPhone 18 Pro Max, iPhone 17 Pro Max or iPad in Xcode" },
    { id = "android", title = "Android", icon = "smartphone", noun = "Android device",
      missing = "Connect a phone with ADB or create one in Android Studio’s Device Manager" },
  }

  local function platform_of(item)
    if type(item.id) == "string" and (item.id:sub(1, 8) == "android-" or item.id:sub(1, 4) == "adb-") then
      return "android"
    end
    return "ios"
  end

  -- Asks for iOS or Android, then for one of that platform's devices. A sole
  -- device opens without the second question. The udid, or nil when the
  -- person cancelled.
  local function pick_simulator()
    local fail = "Rex couldn't show the simulator picker. Run `leaf sim list`, then"
      .. " `leaf sim open <udid>` in a pane."
    if not can_ask() then
      error("leaf: picking a simulator needs Rex 17 or later. Run `leaf sim list`, then"
        .. " `leaf sim open <udid>` in a pane.", 0)
    end
    local items, err = leaf_json("sim", "--list")
    if items == nil then error("leaf: couldn't list simulators: " .. tostring(err), 0) end
    local by_platform = { ios = {}, android = {} }
    for _, item in ipairs(items) do
      local list = by_platform[platform_of(item)]
      list[#list + 1] = item
    end
    local choices = {}
    for _, platform in ipairs(PLATFORMS) do
      local count = #by_platform[platform.id]
      choices[#choices + 1] = {
        id = platform.id,
        title = platform.title,
        icon = platform.icon,
        subtitle = count == 1 and ("1 " .. platform.noun) or (count .. " " .. platform.noun .. "s"),
      }
    end
    local chosen, reason = ask{ title = "Open simulator", placeholder = "Choose a platform", items = choices }
    if reason == "fallback" then error("leaf: " .. fail, 0) end
    if type(chosen) ~= "string" then return nil end
    local platform
    for _, candidate in ipairs(PLATFORMS) do
      if candidate.id == chosen then platform = candidate end
    end
    if platform == nil then return nil end
    local devices = by_platform[platform.id]
    if #devices == 0 then
      error("leaf: no " .. platform.noun .. " found. " .. platform.missing
        .. ", then run Leaf: Open Simulator… again.", 0)
    end
    if #devices == 1 then return devices[1].id end
    local picked
    picked, reason = ask{
      title = "Open " .. platform.noun,
      placeholder = "Search " .. platform.noun .. "s",
      items = devices,
    }
    if reason == "fallback" then error("leaf: " .. fail, 0) end
    if type(picked) == "string" then return picked end
    return nil
  end

  -- A client with the extension enabled can open a simulator on a remote
  -- host whether or not this client has the simulator set up.
  local can_install = enabled("sim") and on_mac()
  local set_up = can_install and simulator_enabled()
  do
    action("sim", {
      name = "leaf_simulator",
      title = "Leaf: Open Simulator…",
      description = "Open an iPhone, iPad or Android simulator in a pane beside this one."
        .. " Your agent can tap, swipe and type on it with `leaf sim`.",
      category = "Leaf",
      keywords = "leaf simulator ios iphone ipad xcode android emulator adb pixel galaxy device app simctl 3d",
      args = { udid = "string?" },
      run = function(ctx, args)
        local udid = args and args.udid
        if ctx.server ~= nil then
          open_simulator_on_host(ctx, udid)
          return
        end
        if not on_mac() then
          error("leaf: simulators run on a Mac. Open this in a session on a Mac host.", 0)
        end
        if not set_up then
          error("leaf: no simulator is set up on this Mac yet. Run Leaf: Install Simulator… first,"
            .. " or open this in a session on a Mac host that has one.", 0)
        end
        if udid == nil or udid == "" then udid = pick_simulator() end
        if udid ~= nil then open_simulator(ctx, udid) end
      end,
    })
  end
  if can_install and not set_up then
    action("sim", {
      name = "leaf_simulator_install",
      title = "Leaf: Install Simulator…",
      description = "Download 3D models for iPhone and iPad (iOS) or Android."
        .. " Leaf: Open Simulator… opens them here after install.",
      category = "Leaf",
      keywords = "leaf simulator ios iphone ipad xcode android emulator install download 3d models",
      run = function(ctx)
        if ctx.server ~= nil then
          error("leaf: Install Simulator… downloads the 3D models on this Mac. In a session on a remote host,"
            .. " run `leaf sim install` in a pane there.", 0)
        end
        -- Kept open after leaf exits, so its last words can be read.
        local command = { "/bin/sh", "-c",
          '"$@"; status=$?; printf \'\\nPress enter to close.\'; read -r _; exit $status',
          "leaf-sim-install" }
        for _, word in ipairs(argv("sim", "install")) do command[#command + 1] = word end
        open_pane(ctx, "simulator install", command, cwd(ctx))
      end,
    })
  end

  if extensions then
    local function open_local_extension(ctx, label, ...)
      open_pane(ctx, label, argv("extension", "--rex-pane", ...), cwd(ctx), "extension", { "--rex-pane", ... })
    end

    local function run_extension(ctx, id, args)
      args = args or {}
      local params = { "--rex-pane", "run", id }
      for _, arg in ipairs(args) do params[#params + 1] = arg end
      if ctx.server ~= nil then
        local run = HOST_LEAF .. 'exec "$leaf" extension run "$@"'
        local command = { "sh", "-c", run, "leaf", id }
        for _, arg in ipairs(args) do command[#command + 1] = arg end
        open_pane(ctx, id or "extension", hold_on_failure(command), cwd(ctx), "extension", params)
      elseif id then
        local command = argv("extension", "--rex-pane", "run", id)
        for _, arg in ipairs(args) do command[#command + 1] = arg end
        open_pane(ctx, id, command, cwd(ctx), "extension", params)
      else
        open_local_extension(ctx, "extension", "run")
      end
    end

    -- The palette passes no arguments, so it asks the questions the
    -- extension's manifest lists under `prompts`, in order. A nonempty answer
    -- becomes `--<name> <answer>`. Without palette prompts, or when one can't
    -- be shown, the extension runs without them and says what it needs.
    -- Returns nil when the person cancels.
    local function prompt_args(command)
      local args = {}
      if #command.prompts == 0 or not can_ask() then return args end
      for _, prompt in ipairs(command.prompts) do
        if type(prompt) == "table" and type(prompt.name) == "string" and type(prompt.title) == "string" then
          local spec = {
            title = command.id .. ": " .. prompt.title,
            placeholder = type(prompt.placeholder) == "string" and prompt.placeholder or nil,
          }
          if type(prompt.choices) == "table" and #prompt.choices > 0 then
            spec.items = prompt.choices
          end
          local answer, reason = ask(spec)
          if reason == "fallback" then return args end
          if answer == nil then return nil end
          if type(answer) == "string" and answer:match("%S") then
            args[#args + 1] = "--" .. prompt.name
            args[#args + 1] = answer:match("^%s*(.-)%s*$")
          end
        end
      end
      return args
    end

    for _, command in ipairs(commands) do
      local id = command.id
      local title = id:gsub("-", " "):gsub("%f[%w]%l", string.upper)
      action(nil, {
        name = "leaf_extension_" .. id:gsub("-", "_"),
        title = "Leaf: " .. title,
        description = command.subtitle,
        category = "Leaf",
        keywords = "leaf extension community " .. id,
        run = function(ctx)
          local args = prompt_args(command)
          if args == nil then return end
          run_extension(ctx, id, args)
        end,
      })
    end

    action(nil, {
      name = "leaf_manage_extensions",
      title = "Leaf: Manage Extensions…",
      description = "List, install, update or remove extensions on the session host.",
      category = "Leaf",
      keywords = "leaf extension community list install remove update enable disable",
      run = function(ctx)
        if ctx.server ~= nil then
          local manage = HOST_LEAF .. 'exec "$leaf" extension manage'
          open_pane(ctx, "extensions", hold_on_failure({ "sh", "-c", manage, "leaf" }), cwd(ctx), "extension", { "--rex-pane", "manage" })
          return
        end
        open_local_extension(ctx, "extensions", "manage")
      end,
    })
    action(nil, {
      name = "leaf_extension",
      title = "Leaf: Run Extension…",
      description = "Choose an enabled community extension installed on the session host.",
      category = "Leaf",
      keywords = "leaf extension community installed run",
      run = function(ctx)
        if ctx.server ~= nil then
          return run_extension(ctx)
        end
        if #commands == 0 then
          error("leaf: no installed community extensions are enabled."
            .. " Run `leaf extension list --installed` to see what is installed.", 0)
        end
        local id, reason = ask{
          title = "Run extension",
          placeholder = "Search enabled community extensions",
          items = commands,
        }
        if reason == "fallback" then
          return run_extension(ctx)
        end
        for _, item in ipairs(commands) do
          if item.id == id then
            local args = prompt_args(item)
            if args == nil then return end
            return run_extension(ctx, id, args)
          end
        end
      end,
    })
  end

  action("open", {
    name = "leaf_open",
    title = "Leaf: Open Document…",
    description = "Open leaf's home in this pane: today's reading, a heat map of the days you read,"
      .. " and a search over recent documents and this folder's PDFs, EPUBs, markdown and office files.",
    category = "Leaf",
    keywords = "leaf pdf markdown epub word powerpoint excel slides spreadsheet read document article book file picker",
    args = { target = "string?" },
    run = function(ctx, args)
      local target = args.target or ""
      -- Nothing named: browse in Rex's palette; or leaf's home screen, in
      -- this pane (beside it when busy), when the palette can't ask.
      if target == "" then
        if ctx.server == nil then
          local picked, reason = pick_document(cwd(ctx) or os.getenv("HOME") or "/")
          if picked == nil and reason ~= "fallback" then return end
          target = picked or ""
        end
        if target == "" then
          place(ctx, "leaf", "open")
          return
        end
      end
      place(ctx, target:match("([^/\\]+)$") or "leaf", "open", target)
    end,
  })

  action("docs", {
    name = "leaf_docs",
    title = "Leaf: Open Docs…",
    description = "Read documentation by name, topic or URL in a pane beside this one.",
    category = "Leaf",
    keywords = "leaf docs documentation help manual reference api lookup topic url",
    args = { query = "string?" },
    run = function(ctx, args)
      local query = (args and args.query or ""):match("^%s*(.-)%s*$")
      if query == "" then
        local answer, reason = ask{
          title = "Open docs",
          placeholder = "Name and optional topic, or URL",
          confirm = "Open docs",
        }
        if answer == nil and reason ~= "fallback" then return end
        query = answer and answer:match("^%s*(.-)%s*$")
        if query == "" then return end
      end
      open_pane(ctx, "docs", pane_command(ctx, "docs", "--docs-pane", query), cwd(ctx), "docs", { "--docs-pane", query })
    end,
  })

  action("board", {
    name = "leaf_board",
    title = "Leaf: Open Whiteboard",
    description = "Start a new whiteboard in this pane's folder (beside it when busy)."
      .. (enabled("agents") and " Press @ on the board to ask your agent to draw." or ""),
    category = "Leaf",
    keywords = "leaf whiteboard board excalidraw sketch draw diagram canvas",
    run = function(ctx)
      place(ctx, "board", "board")
    end,
  })

  action("git", {
    name = "leaf_git",
    title = "Leaf: Git Workspace",
    description = "Inspect worktrees and revisions, stage individual lines or hunks and preview the next commit.",
    category = "Leaf",
    keywords = "leaf git status diff stage commit branch worktree stash review push",
    run = function(ctx)
      place(ctx, "git", "git")
    end,
  })

  action("diff", {
    name = "leaf_diff",
    title = "Leaf: Review Diff",
    description = "Review the working tree, a revision, a patch, or a GitHub link in this pane."
      .. (enabled("agents") and " Comments go to the agent pane with ctrl+enter." or ""),
    category = "Leaf",
    keywords = "leaf diff review pull request patch git changes",
    args = { target = "string?" },
    run = function(ctx, args)
      local target = args.target
      if target ~= nil and target ~= "" then
        place(ctx, "diff", "diff", target)
      else
        place(ctx, "diff", "diff")
      end
    end,
  })

  action("diff", {
    name = "leaf_review_staged",
    title = "Leaf: Review Staged Changes",
    description = "Review what's staged for the next commit in this pane.",
    category = "Leaf",
    keywords = "leaf diff staged index commit review",
    run = function(ctx) place(ctx, "staged", "diff", "--staged") end,
  })

  action("diff", {
    name = "leaf_review_branch",
    title = "Leaf: Review This Branch",
    description = "Review this branch against its base branch in this pane.",
    category = "Leaf",
    keywords = "leaf diff branch pull request pr review",
    run = function(ctx) place(ctx, "branch", "diff", "--branch") end,
  })

  action("plan", {
    name = "leaf_review_plan",
    title = "Leaf: Review Plan…",
    description = "Review a Markdown plan block by block: comment on, remove or replace blocks,"
      .. " add a global note, and send one review with a verdict to the agent pane.",
    category = "Leaf",
    keywords = "leaf plan review margin spec design agent approve request changes",
    args = { target = "string" },
    run = function(ctx, args)
      place(ctx, args.target:match("([^/\\]+)$") or "plan", "plan", args.target)
    end,
  })

  action("review", {
    name = "leaf_review_changes",
    title = "Leaf: Review Changes",
    description = "Review the working tree file by file, starting from an overview of every file:"
      .. " notes on lines, files and the whole change go to the agent pane as one review.",
    category = "Leaf",
    keywords = "leaf review margin changes files agent approve request changes overview",
    args = { target = "string?" },
    run = function(ctx, args)
      local target = args.target
      if target ~= nil and target ~= "" then
        place(ctx, "review", "review", target)
      else
        place(ctx, "review", "review")
      end
    end,
  })

  action("pr", {
    name = "leaf_pr",
    title = "Leaf: Pull Requests & Issues",
    description = "Your open pull requests and issues across GitHub, or your GitLab merge"
      .. " requests in a GitLab checkout, newest first, in this pane. Pick one to read its"
      .. " summary and timeline; pull requests also show a diff and can be merged, closed,"
      .. " approved or commented, and issues can be commented on, replied to, closed or"
      .. " reopened.",
    category = "Leaf",
    keywords = "leaf pr pull request issue issues github gitlab merge requests review merge squash rebase checks timeline branch",
    args = { target = "string?" },
    run = function(ctx, args)
      local target = args.target
      if target ~= nil and target ~= "" then
        place(ctx, "pr", "pr", target)
      else
        place(ctx, "pull requests & issues", "pr")
      end
    end,
  })

  action("agents", {
    name = "leaf_agent",
    title = "Leaf: Choose Agent…",
    description = "Pick which installed agent CLI gets questions about a selection in a Leaf"
      .. " document or diff. If the agent can start with a question, Leaf can open it in a new split.",
    category = "Leaf",
    keywords = "leaf agent claude codex opencode gemini agy antigravity grok pi cursor default send ask picker",
    run = function(ctx)
      if ctx.server == nil then
        local picked, reason = ask_from("agents", {
          title = "Send questions to",
          placeholder = "Search installed agents",
        })
        if picked ~= nil then
          local result = rex.exec(argv("agents", "--set", picked), { env = env, timeout = 5 })
          if result == nil or not result.ok then
            error("leaf: couldn't save the agent (" .. tostring(result and result.stderr)
              .. "). Questions still go to the agent picked before.", 0)
          end
          return
        end
        if reason ~= "fallback" then return end
      end
      popover(ctx, "Agent", cwd(ctx), "agents")
    end,
  })

  action("reader", {
    name = "leaf_reader_font",
    title = "Leaf: Reader Font…",
    description = "Choose an installed font for reading documents in Leaf.",
    category = "Leaf",
    keywords = "leaf reader font typeface typography terminal",
    run = function(ctx)
      if ctx.server == nil then
        local picked, reason = ask_from("font", {
          title = "Reader font",
          placeholder = "Search installed fonts",
        })
        if picked ~= nil then
          local result = rex.exec(argv("font", "select", picked), { env = env, timeout = 15 })
          if result == nil or not result.ok then
            error((result and result.stderr) or "leaf: couldn't save the reader font", 0)
          end
          return
        end
        if reason ~= "fallback" then return end
      end
      popover(ctx, "Reader font", cwd(ctx), "font", "--pick")
    end,
  })

  -- While a document or a diff is open --------------------------------------------
  --
  -- Rex can't hide an action per pane, so these are only defined while leaf
  -- shows something on this machine: leaf reloads Rex's config when what's
  -- open changes, and this asks it what that is ("document diff", or "idle").

  local function open_kinds()
    local result = rex.exec(argv("rex", "state"), { env = env, timeout = 5 })
    local kinds = {}
    if result ~= nil and result.ok then
      for word in (result.stdout or ""):gmatch("%a+") do kinds[word] = true end
    end
    return kinds
  end

  local open = open_kinds()
  open.document = open.document and (opens_files or enabled("reader") or enabled("docs"))
  open.diff = open.diff and enabled("diff")

  -- Rex's palette has no checkbox, so the title says whether the page is
  -- drawn edge to edge. `leaf browser bar toggle` saves the choice, every
  -- open WebKit pane picks it up, and leaf reloads this config so the
  -- title follows. Off unless leaf says it's on.
  local minimal_bar = open.minimal == true
  action("browser", {
    name = "leaf_browser_bar",
    title = minimal_bar and "Leaf: Minimal Address Bar ✓" or "Leaf: Minimal Address Bar (Off)",
    description = minimal_bar
      and "Leaf's WebKit address bar stays hidden until the pointer is at the top of the page, or you press cmd+l."
        .. " Run to show it all the time."
      or "Leaf's WebKit address bar is always visible. Run to hide it until the pointer is at the top of the page.",
    category = "Leaf",
    keywords = "leaf browser address bar url chrome toolbar hide hover minimal compact omnibox",
    run = function(ctx)
      if ctx.server ~= nil then
        open_pane(ctx, "browser bar", pane_command(ctx, "browser", "bar", "toggle"), cwd(ctx))
        return
      end
      -- Detached: switching reloads this config, which would stop a command
      -- this action is still waiting on.
      local _, err = rex.exec.start(argv("browser", "bar", "toggle"), { env = env, detach = true })
      if err ~= nil then
        error("leaf: couldn't switch the address bar (" .. tostring(err) .. "). It is unchanged.", 0)
      end
    end,
  })

  if enabled("agents") and (open.document or open.diff) then
    action("agents", {
      name = "leaf_ask",
      title = "Leaf: Ask Agent About Selection",
      description = "Ask the agent pane about the selection in a Leaf document or diff, sent with"
        .. " the file, the page or side, the line numbers and the lines around it."
        .. " Without question, leaf asks you to type one. In leaf itself: @ or ctrl+enter.",
      category = "Leaf",
      keywords = "leaf agent claude codex agy antigravity grok pi selection ask quote explain diff",
      args = { question = "string?" },
      run = function(ctx, args)
        local question = args.question or ""
        local reader = find_reader(ctx, true)
        if reader == nil then
          error("leaf: no document or diff is open in a Leaf pane in this session.", 0)
        end
        tell(reader, "ask " .. question)
        if question == "" then focus(reader.block_id) end
      end,
    })
    rex.bind(opts.ask_key or ASK_KEY, "leaf_ask")
  end

  local function reading_actions()

  -- Reading aloud -------------------------------------------------------------

  local function reader_action(spec)
    action("aloud", {
      name = spec.name,
      title = spec.title,
      description = spec.description .. " Needs a document open in a Leaf pane.",
      category = "Leaf",
      keywords = "leaf read aloud speech tts voice " .. (spec.keywords or ""),
      run = function(ctx)
        local reader = find_reader(ctx)
        if reader == nil then error(NO_READER, 0) end
        tell(reader, spec.command)
        if spec.focus then focus(reader.block_id) end
      end,
    })
  end

  reader_action{ name = "leaf_play", title = "Leaf: Read Aloud / Pause", command = "play",
    keywords = "play pause resume listen",
    description = "Read the document aloud from the selection or the top of the screen; run again to pause or carry on." }
  reader_action{ name = "leaf_stop", title = "Leaf: Stop Reading Aloud", command = "stop",
    keywords = "stop silence quiet", description = "Stop reading aloud, remembering where." }
  reader_action{ name = "leaf_faster", title = "Leaf: Read Faster", command = "faster",
    keywords = "speed rate", description = "Read aloud a step faster." }
  reader_action{ name = "leaf_slower", title = "Leaf: Read Slower", command = "slower",
    keywords = "speed rate", description = "Read aloud a step slower." }
  reader_action{ name = "leaf_next_sentence", title = "Leaf: Next Sentence", command = "next",
    keywords = "skip forward", description = "Skip ahead a sentence while reading aloud." }
  reader_action{ name = "leaf_previous_sentence", title = "Leaf: Previous Sentence", command = "previous",
    keywords = "back rewind", description = "Go back a sentence while reading aloud." }
  action("aloud", {
    name = "leaf_voice",
    title = "Leaf: Change Voice…",
    description = "Pick who reads aloud from every voice Microsoft offers, searchable by name, language or gender.",
    category = "Leaf",
    keywords = "leaf voice speech tts language accent picker",
    run = function(ctx)
      local reader = find_reader(ctx)
      if reader == nil then error(NO_READER, 0) end
      if ctx.server == nil then
        local picked, reason = ask_from("voices", {
          title = "Read aloud in",
          placeholder = "Search by name, language or gender",
        })
        -- The reader switches, and saves it as the default.
        if picked ~= nil then tell(reader, "voice " .. picked) return end
        if reason ~= "fallback" then return end
      end
      popover(ctx, "Voice", nil, "voices", "--reader", reader.block_id)
    end,
  })

  end -- reading_actions

  if open.document then reading_actions() end

  -- The look ------------------------------------------------------------------
  --
  -- Rex's palette has no checkbox, so the title says whether the dither UI
  -- is on. `leaf ui toggle` saves the choice, every open leaf picks it up,
  -- and leaf reloads this config so the title follows.

  -- Off unless leaf says it's on: the classic look is the default.
  local dither = open.dither == true
  action(nil, {
    name = "leaf_ui",
    title = dither and "Leaf: Dither UI ✓" or "Leaf: Dither UI (Off)",
    description = dither
      and "The dithered look is on: tinted bars, dithered margins and panels in your theme's colors."
        .. " Run to switch to the classic look."
      or "The classic look is on. Run to turn on the dithered look.",
    category = "Leaf",
    keywords = "leaf dither ui look style classic old toggle appearance theme on off",
    run = function(ctx)
      if ctx.server ~= nil then
        open_pane(ctx, "leaf ui", pane_command(ctx, "ui", "toggle"), cwd(ctx))
        return
      end
      -- Detached: switching reloads this config, which would stop a command
      -- this action is still waiting on.
      local _, err = rex.exec.start(argv("ui", "toggle"), { env = env, detach = true })
      if err ~= nil then
        error("leaf: couldn't switch the look (" .. tostring(err) .. "). It is unchanged.", 0)
      end
    end,
  })
end

return M
