-- Forge: the Screen tab (the `screen-share` patch): the display of the
-- machine hosting the chat, as a tab of the right panel.
--
-- Opening the tab grabs one still. Live video starts only when asked for
-- ("Go live", or a click on the still), and while it is live over a link
-- that carries input the picture is the host's desktop: the pointer, the
-- wheel and, once clicked, the keyboard go to it. Nothing runs while the
-- tab isn't what shows: another tab, the panel closed or another chat
-- each close the view (`on_visible`), which lets the grab go and
-- stops the stream; coming back is a fresh still.
--
--   pane.PLUGIN            the tab's reserved plugin id (a plugin-kind tab:
--                          screens/panel/init gives it this body)
--   pane.choice(sid, open) the empty panel's row for it
--   pane.tab_for(sid)      the tab to open for a chat: its host's
--   pane.Tab { panel, tab }
--   pane.key(panel, tab)   the tab's view (account/screen's key)
--
-- `held` (the Machines page's Screen tool, screens/machines/tools): the
-- caller keeps the view open itself, its still showing elsewhere too (the
-- page's thumbnail). Out of sight, the tab then only stops live video; it
-- closes nothing.

local ds = require("@ds")
local screen = require("@account/screen")
local sessions = require("@account/sessions")
local Stage = require("@app/screens/panel/forge_screen_stage")
local remote = require("@account/remote")
local remote_rows = require("@app/screens/settings/forge_remote_rows")

local M = {}

M.PLUGIN = "forge.screen"

-- The device hosting chat `sid` (this one, for a chat with none).
local function host_of(sid: string): sessions.Device?
	local now = sessions.now:get()
	local id = now.here
	for _, chat in now.chats do
		if chat.id == sid then
			id = chat.device or id
		end
	end
	for _, device in now.devices do
		if device.id == id then
			return device
		end
	end
	return nil
end

-- The Screen tab for chat `sid`: one per host (its `data.key`).
function M.tab_for(sid: string): { [string]: any }?
	local device = host_of(sid)
	if not device then
		return nil
	end
	return {
		plugin = M.PLUGIN,
		kind = "screen",
		title = device.name,
		icon = "monitor",
		data = { key = device.id, device = device.id },
	}
end

-- The empty panel's row (screens/panel/home's `Choice`).
function M.choice(sid: string, open: (session: string, tab: { [string]: any }) -> ()): { [string]: any }
	return {
		id = "panel-open-screen",
		icon = "monitor",
		label = "screen.tab.open",
		key = "R",
		run = function()
			local tab = M.tab_for(sid)
			if tab then
				open(sid, tab)
			end
		end,
	}
end

-- The line where there is no picture.
local function note(view: screen.View?, online: boolean, refused: string?): string | Message
	if refused then
		return refused
	end
	if view and view.phase == "unavailable" then
		if view.note == "words" then
			return view.words or ui.t("screen.note.unavailable")
		end
		return ui.t(`screen.note.{view.note or "unavailable"}`)
	end
	if not view or view.phase == "grabbing" then
		return ui.t("screen.note.grabbing")
	end
	if not online then
		return ui.t("screen.note.offline")
	end
	if view.phase == "streaming" then
		return if view.linking then ui.t("screen.note.linking") else ui.t("screen.note.keyframe")
	end
	return ui.t("screen.note.none")
end

-- Why live video last ended, in a line.
local function failure(view: screen.View?): (string | Message)?
	local why = view and view.failure
	if not why then
		return nil
	end
	if why.note == "words" then
		return why.words or ui.t("screen.note.unavailable")
	end
	return ui.t(`screen.note.{why.note}`)
end

local function said(line: (string | Message)?): string
	if line == nil then
		return ""
	end
	return if type(line) == "string" then line else (line :: any):get()
end

function M.key(panel: string, tab: string): string
	return `tab:{panel}:{tab}`
end

M.Tab = ui.component(function(props: { panel: string, tab: { [string]: any }, held: boolean? }): Node
	local data = if type(props.tab.data) == "table" then props.tab.data else {}
	local device_id = data.device :: string?
	local key = M.key(props.panel, props.tab.id)
	local held = props.held == true
	-- Whether the tab is what shows, and what a preview said to its grab.
	local showing = ui.use_state(false)
	local refused = ui.use_state(nil :: string?)

	local function device(): sessions.Device?
		for _, d in sessions.devices:get() do
			if d.id == device_id then
				return d
			end
		end
		return nil
	end
	local function online(): boolean
		local d = device()
		return d == nil or d.here or d.online ~= false
	end
	local function view(): screen.View?
		return screen.view(key)
	end

	-- On screen, with an engine to ask: the visit's one grab (asked again,
	-- it's the same visit). Off it: the view closes.
	ui.effect(function()
		if not showing:get() then
			return
		end
		if sessions.state:get() ~= "ready" then
			return
		end
		local d = device()
		-- (This computer's own screen names no device.)
		local target = if d and d.here then nil else device_id
		screen.open(key, target):after(function()
			refused:set(nil)
		end, function(err: any)
			local why = err and err.message
			if type(why) == "string" and why:find(" is a preview", 1, true) then
				refused:set(why)
			end
		end)
	end)

	local function toggle()
		screen.toggle_live(key):after(nil, function(err: any)
			local why = err and err.message
			if type(why) == "string" then
				refused:set(why)
			end
		end)
	end

	local can_toggle = function(): boolean
		local v = view()
		return v ~= nil and (v.phase == "still" or v.phase == "streaming")
	end
	local streaming = function(): boolean
		local v = view()
		return v ~= nil and v.phase == "streaming"
	end
	-- Out of sight, or gone: the view closes. Held by the caller, only its
	-- live video stops (asked for, or running): the still stays for whoever
	-- holds the view.
	local function leave()
		if not held then
			screen.close(key)
			return
		end
		local v = view()
		if v ~= nil and (v.live or v.phase == "streaming") then
			toggle()
		end
	end
	ui.on_cleanup(leave)

	return ui.column {
		id = "screen-tab",
		grow = 1,
		w_full = true,
		min_h = 0,
		on_visible = function(visible: boolean)
			showing:set(visible)
			if not visible then
				leave()
			end
		end,
		ui.row {
			id = "screen-tab-header",
			shrink = 0,
			items = "center",
			gap = "$space.2",
			px = "$space.3",
			py = "$space.2",
			border_sides = { 0, 0, 1, 0 },
			border_color = "$border.subtle",
			ds.Text {
				grow = 1,
				min_w = 0,
				truncate = true,
				style = "caption",
				function(): string
					local d = device()
					return if d then d.name else ui.t("screen.tab.title"):get()
				end,
			},
			ui.show(function(): boolean
				local v = view()
				return v ~= nil and v.live
			end, ui.row { id = "screen-tab-live-badge", shrink = 0, ds.Badge { ui.t("screen.tab.live"), tone = "success", dot = true } }),
			-- Its desktop in a window of its own (the `desktop-remote-control`
			-- patch): the tab's stream stops first, the window has its own.
			ui.show(
				function(): boolean
					local d = device()
					return d ~= nil and remote.shows(d)
				end,
				ds.Button {
					id = "screen-tab-remote",
					tone = "ghost",
					size = "xs",
					on_click = function()
						local d = device()
						if d then
							if streaming() then
								toggle()
							end
							remote_rows.open(d)
						end
					end,
					ui.t("screen.remote.open"),
				}
			),
			ui.show(
				can_toggle,
				ds.Button {
					id = "screen-tab-live",
					tone = "ghost",
					size = "xs",
					on_click = toggle,
					function(): string
						return if streaming() then ui.t("screen.tab.stop_live"):get() else ui.t("screen.tab.go_live"):get()
					end,
				}
			),
		},
		ui.column {
			grow = 1,
			min_h = 0,
			w_full = true,
			p = "$space.3",
			gap = "$space.2",
			Stage {
				view = key,
				id = "screen-tab-stage",
				-- (Its name, whatever it shows: not the line under it.)
				label = ui.t("screen.tab.title"),
				grow = 1,
				min_h = 0,
				w_full = true,
				rounded = "$radius.lg",
				border = 1,
				border_color = function(): string
					return if streaming() then "$border.strong" else "$border.subtle"
				end,
				bg = "$surface.sunken",
				overflow = "hidden",
				-- A still goes live on a click; a live picture that can be
				-- driven keeps its clicks for the host (stopping stays on the
				-- header's button).
				cursor = function(): string
					return if can_toggle() and not streaming() then "pointer" else "default"
				end,
				on_click = function()
					if can_toggle() and not streaming() then
						toggle()
					end
				end,
				ui.show(function(): boolean
					local v = view()
					return v ~= nil and v.picture and refused:get() == nil
				end, ui.image {
					id = "screen-tab-picture",
					src = screen.picture(key),
					fit = "contain",
					w_full = true,
					grow = 1,
					min_h = 0,
				}),
				ui.show(
					function(): boolean
						local v = view()
						return not (v ~= nil and v.picture) or refused:get() ~= nil
					end,
					ui.column {
						w_full = true,
						grow = 1,
						min_h = 0,
						items = "center",
						justify = "center",
						px = "$space.4",
						ds.Text {
							id = "screen-tab-note",
							style = "caption",
							tone = "secondary",
							align = "center",
							wrap = true,
							function(): string
								return said(note(view(), online(), refused:get()))
							end,
						},
					}
				),
			},
			ui.show(
				function(): boolean
					return failure(view()) ~= nil
				end,
				ds.Text {
					id = "screen-tab-failure",
					style = "caption",
					tone = "secondary",
					function(): string
						return said(failure(view()))
					end,
				}
			),
		},
	}
end)

return M
