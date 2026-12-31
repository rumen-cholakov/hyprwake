-- What hyprwake runs inside Hyprland to put tiled windows back in place.
--
-- One script does a whole workspace, so nothing is drawn and no key is read
-- until all of it is done. Where a window opens and how much room it gets are
-- settings (dwindle's force_split, split_width_multiplier and
-- default_split_ratio; master's mfact; scrolling's column_width), so a window
-- is taken out of the tiling, the settings are set for its place, and it is
-- let back in. `kept` holds the settings as they were.
local OPTIONS = {
  "cursor.no_warps",
  "dwindle.use_active_for_splits", "dwindle.force_split", "dwindle.split_width_multiplier",
  "dwindle.default_split_ratio", "dwindle.preserve_split", "dwindle.smart_split",
  "dwindle.split_bias", "dwindle.permanent_direction_override",
  "master.new_status", "master.new_on_top", "master.new_on_active", "master.mfact",
  "scrolling.column_width",
}

local function get(address)
  local w = hl.get_window("address:" .. address)
  if not w then error("a window has closed", 0) end
  return w
end

local function ask(what)
  local r = hl.dispatch(what)
  if r and r.ok == false then error(r.error or "refused", 0) end
end

local function untile(address)
  get(address)
  ask(hl.dsp.window.float({ action = "on", window = "address:" .. address }))
end

local function tile(address)
  get(address)
  ask(hl.dsp.window.float({ action = "off", window = "address:" .. address }))
end

local function focus(address)
  get(address)
  ask(hl.dsp.focus({ window = "address:" .. address }))
end

local function message(text) ask(hl.dsp.layout(text)) end

-- Dwindle: the next window tiled splits another's box along an axis. With
-- the focus on that other window, the direction is simply said. Without, it
-- comes from the shape of the box and a factor, which 0.57 keeps between 0.1
-- and 3: enough for all but very long boxes, which have to be done with the
-- focus.
local LOW, HIGH = 0.11, 2.99

local function split(beside, new_first, across, ratio, oldest)
  if beside then
    focus(beside)
    message("preselect " .. (across and (new_first and "l" or "r") or (new_first and "u" or "d")))
  else
    local box = get(oldest).size
    local shape = box.x / box.y
    if across and shape < LOW * 1.1 or not across and shape > HIGH * 0.95 then
      error("a box too long to split the other way unfocused", 0)
    end
  end
  hl.config({ dwindle = {
    use_active_for_splits = beside ~= nil,
    force_split = new_first and 1 or 2,
    split_width_multiplier = across and LOW or HIGH,
    default_split_ratio = ratio * 2,
    preserve_split = true, smart_split = false, split_bias = 0,
    permanent_direction_override = false,
  } })
end

local function selector(workspace)
  -- 0.57 gives named and special ones no id.
  if (workspace.id or 0) > 0 then return tostring(workspace.id) end
  if workspace.name:find("^special") then return workspace.name end
  return "name:" .. workspace.name
end

local function special(m)
  local s = m.active_special_workspace
  return s and s.name or nil
end

-- Whether a window tiled on this workspace now would go by where the mouse
-- is, rather than by the settings.
local function in_front(name)
  for _, m in ipairs(hl.get_monitors()) do
    if special(m) == name then return true end
    if m.focused and m.active_workspace and m.active_workspace.name == name then return true end
  end
  return false
end

-- Run `f`, which moves the focus about, and put back what every monitor
-- shows and which window has the focus.
local function aside(f)
  hl.config({ cursor = { no_warps = true } })
  local shown, focused = {}, nil
  for _, m in ipairs(hl.get_monitors()) do
    shown[m.name] = { workspace = m.active_workspace and selector(m.active_workspace), special = special(m) }
    if m.focused then focused = m.name end
  end
  local was = hl.get_active_window()
  local ok, err = pcall(f)
  for _, m in ipairs(hl.get_monitors()) do
    local before = shown[m.name] or {}
    if special(m) ~= before.special then
      ask(hl.dsp.focus({ monitor = m.name }))
      local name = (before.special or special(m)):gsub("^special:?", "")
      ask(hl.dsp.workspace.toggle_special(name))
    end
    if before.workspace and m.active_workspace and selector(m.active_workspace) ~= before.workspace then
      ask(hl.dsp.focus({ workspace = before.workspace }))
    end
  end
  if was then
    ask(hl.dsp.focus({ window = "address:" .. was.address }))
  elseif focused then
    ask(hl.dsp.focus({ monitor = focused }))
  end
  if not ok then error(err, 0) end
end

local function arrange(f)
  local kept = {}
  for _, name in ipairs(OPTIONS) do
    local section, key = name:match("^(%w+)%.(.+)$")
    kept[section] = kept[section] or {}
    kept[section][key] = hl.get_config(name)
  end
  -- Global, so that it can still be put back should this be cut short.
  hyprwake_kept = kept
  local ok, err = pcall(f)
  hl.config(kept)
  hyprwake_kept = nil
  if not ok then error(err, 0) end
end

local function group(tabs, shown)
  local windows, ours = {}, {}
  for i, address in ipairs(tabs) do
    windows[i] = get(address)
    ours[windows[i].address] = true
  end
  for _, w in ipairs(windows) do
    for _, m in ipairs(w.group and w.group.members or {}) do
      if not ours[m.address] then
        error("some of its windows are in a group with others, and taking that apart is left to you", 0)
      end
    end
  end
  local now = windows[1].group and windows[1].group.members or {}
  local same = #now == #windows
  for i, m in ipairs(now) do same = same and m.address == windows[i].address end
  if not same then
    for i = 2, #windows do
      if windows[i].group then windows[i].group:remove(windows[i]) end
    end
    if not windows[1].group then
      ask(hl.dsp.group.toggle({ window = "address:" .. tabs[1] }))
    end
    for i = 2, #windows do windows[1].group:add(windows[i], i) end
  end
  ask(hl.dsp.group.active({ index = shown, window = "address:" .. tabs[1] }))
end
