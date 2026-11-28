-- Forge (`machines`): the Machines page's tools column (Screen | Files |
-- Terminal) and the screen thumbnail in the page's identity row. The GPUI
-- app's crates/ui/src/shell/machine_tools.rs and machine_scope.rs.
--
-- Each is a surface the app already has, bound to the page's machine
-- rather than a chat:
-- - Screen: the Screen tab's own stage (screens/panel/forge_screen_pane),
--   on a view the page holds open while it shows the machine. The thumbnail
--   is that same view's still, so opening the page grabs ONE frame (never a
--   stream) and the machine's sharing opt-in decides whether there is a
--   picture at all. Live video starts only from the Screen tool; another
--   tool, another machine or leaving the page stops it.
-- - Files: the files pane rooted at one of the machine's projects. There
--   is no home-folder browsing: files stay bounded to a project.
-- - Terminal: terminals of the panel's own kind, kept under the machine's
--   key (`machine:<device>`). A new one opens in the project Files shows,
--   else in `~`. They outlive the page (as a chat's do) and close from
--   their tab's ×.
--
--   Tools.open                 whether the column shows (kept)
--   Tools.tool                 "screen" | "files" | "terminal" (kept)
--   Tools.show(tool)           the column open on that tool
--   Tools.panel_key(device)    the machine's key for panel state
--   Tools.screen_key(device)   its screen view's key (account/screen)
--   Tools.Hold(device)         in a build: the view held open while
--                              `device()` names a machine
--   Tools.Thumbnail { device = fn }
--   Tools.Toggle {}
--   Tools.Column { device = fn }

local ds = require("@ds")
local screen = require("@account/screen")
local sessions = require("@account/sessions")
local state = require("@app/screens/panel/state")
local ForgeScreen = require("@app/screens/panel/forge_screen_pane")
local Files = require("@app/screens/files")
local Terminal = require("@app/screens/panel/terminal")
local rules = require("@app/screens/machines/rules")

local M = {}

M.WIDTH = 440
local THUMB_W, THUMB_H = 176, 99

M.open = ui.persist("forge_machines_tools_open", true)
M.tool = ui.persist("forge_machines_tool", "screen")
-- The project Files shows on each machine (by device), while it's there.
local picked = ui.persist("forge_machines_files_project", {} :: { [string]: string })

-- The Screen tool's tab, as the Screen tab's component takes one.
local SCREEN_TAB = "screen"

function M.panel_key(device: string): string
	return `machine:{device}`
end

function M.screen_key(device: string): string
	return ForgeScreen.key(M.panel_key(device), SCREEN_TAB)
end

function M.show(tool: string)
	ui.batch(function()
		M.open:set(true)
		M.tool:set(tool)
	end)
end

local function device_of(id: string?): sessions.Device?
	for _, d in sessions.devices:get() do
		if d.id == id then
			return d
		end
	end
	return nil
end

-- The project Files shows on a machine: the one picked, while it's still
-- there, else the machine's first.
function M.files_project(projects: { sessions.Project }, chosen: string?): sessions.Project?
	for _, p in projects do
		if p.id == chosen then
			return p
		end
	end
	return projects[1]
end

local function projects_of(device: string?): { sessions.Project }
	return if device then rules.projects_on(sessions.projects:get() :: any, device) :: any else {}
end

local function shown_project(device: string?): sessions.Project?
	return if device then M.files_project(projects_of(device), picked:get()[device]) else nil
end

-- The page's hold on its machine's screen: one still as the page comes to
-- a machine, let go as it leaves it (another machine, the chats).
function M.Hold(device: () -> string?)
	ui.effect(function()
		local id = device()
		if not id or sessions.state:get() ~= "ready" then
			return
		end
		local key = M.screen_key(id)
		local here = sessions.here:get() == id
		-- (This computer's own screen names no device. A preview is refused:
		-- the thumbnail then says there's no picture.)
		screen.open(key, if here then nil else id):after(nil, function() end)
		ui.on_cleanup(function()
			screen.close(key)
		end)
	end)
end

-- Why the thumbnail has no picture, in a line.
local function thumb_note(view: screen.View?): string
	if view and view.phase == "unavailable" then
		if view.note == "words" then
			return view.words or ui.t("screen.note.unavailable"):get()
		end
		return ui.t(`screen.note.{view.note or "unavailable"}`):get()
	end
	if view and view.phase == "streaming" then
		return ui.t("forge.machines.tools.live_in_tab"):get()
	end
	return ui.t("screen.note.grabbing"):get()
end

-- The thumbnail in the identity row: the screen's still, or a line saying
-- why there's none. A click opens the Screen tool.
M.Thumbnail = ui.component(function(props: { device: () -> string? }): Node
	local function view(): screen.View?
		local id = props.device()
		return if id then screen.view(M.screen_key(id)) else nil
	end
	local function pictured(): boolean
		local v = view()
		return v ~= nil and v.picture == true
	end
	return ui.row {
		id = "machine-screen-thumbnail",
		role = "button",
		label = ui.t("forge.machines.tools.open_screen"),
		focusable = true,
		cursor = "pointer",
		shrink = 0,
		w = THUMB_W,
		h = THUMB_H,
		rounded = "$radius.lg",
		border = 1,
		border_color = "$border.subtle",
		bg = "$surface.sunken",
		overflow = "hidden",
		items = "center",
		justify = "center",
		focus = { outline = "$zeron.focus.width", outline_color = "$zeron.focus.ring", outline_offset = -2 },
		on_click = function()
			M.show("screen")
		end,
		-- (One machine's picture is another's: a swap.)
		ui.presence(function(): string
			return if pictured() then props.device() or "" else ""
		end, function(id: string): Node
			if id == "" then
				return ui.text {
					id = "machine-screen-thumbnail-note",
					function(): string
						return thumb_note(view())
					end,
					px = "$space.3",
					text_size = "$font.size.xs",
					line_height = "$font.line.xs",
					color = "$text.tertiary",
					align = "center",
					wrap = true,
				}
			end
			return ui.image { id = "machine-screen-thumbnail-picture", src = screen.picture(M.screen_key(id)), fit = "cover", w = THUMB_W, h = THUMB_H, shrink = 0 }
		end, { w = THUMB_W, h = THUMB_H, items = "center", justify = "center" }),
	}
end)

-- The column's toggle, under the thumbnail.
function M.Toggle(): Node
	return ds.Button {
		id = "machine-tools-toggle",
		tone = "ghost",
		size = "xs",
		on_click = function()
			M.open:set(not M.open:peek())
		end,
		function(): string
			return if M.open:get() then ui.t("forge.machines.tools.hide"):get() else ui.t("forge.machines.tools.show"):get()
		end,
	}
end

-- ── Files ──────────────────────────────────────────────────────────────────

local function files_tool(device: () -> string?): Node
	local chosen = {
		get = function(_): string?
			local p = shown_project(device())
			return if p then p.id else nil
		end,
		peek = function(_): string?
			local id = device()
			local p = if id then M.files_project(rules.projects_on(sessions.projects:peek() :: any, id) :: any, picked:peek()[id]) else nil
			return if p then p.id else nil
		end,
		set = function(_, v: string?)
			local id = device()
			if id and v then
				picked:set_key({ id }, v)
			end
		end,
	}
	-- (What the pane is given: the project as the shell's route gives one,
	-- and no session.)
	local project = ui.computed(function(): any
		local p = shown_project(device())
		return if p then { id = p.id, device = p.device, path = p.path, name = p.name } else nil
	end)
	local none = ui.computed(function(): any
		return nil
	end)
	return ui.column {
		id = "machine-files",
		w_full = true,
		grow = 1,
		min_h = 0,
		ui.show(
			function(): boolean
				return project:get() ~= nil
			end,
			ui.column {
				w_full = true,
				grow = 1,
				min_h = 0,
				ui.row {
					id = "machine-files-project",
					shrink = 0,
					w_full = true,
					px = "$space.2",
					py = "$space.1",
					border_sides = { 0, 0, 1, 0 },
					border_color = "$border.subtle",
					ds.Dropdown {
						value = chosen :: any,
						tone = "ghost",
						icon = "folder",
						search = false,
						label = ui.t("forge.machines.tools.files_project"),
						items = function(): { any }
							local out: { any } = {}
							for _, p in projects_of(device()) do
								table.insert(out, { value = p.id, label = p.name, description = rules.path_label(p.path), project = p.id })
							end
							return out
						end,
					},
				},
				-- (Another project is another tree: the pane keys itself by
				-- its folder.)
				Files.Pane { project = project, session = none, view = "forge-machine-files", grow = 1, min_h = 0 },
			},
			ds.EmptyState {
				icon = "folder-with-files",
				size = "sm",
				fill = true,
				title = ui.t("forge.machines.tools.no_projects") :: any,
				body = ui.t("forge.machines.tools.no_projects_body") :: any,
			}
		),
	}
end

-- ── Terminal ───────────────────────────────────────────────────────────────

-- A terminal on the machine, in the project Files shows (else its home):
-- the person's own click opens it.
function M.new_terminal(device: string): string
	return state.open(M.panel_key(device), "terminal")
end

local function terminal_title(tab: state.Tab): string
	return Terminal.title(tab) or tab.title or ui.t("forge.machines.tools.terminal_n", { n = tab.n or 1 }):get()
end

local function close_terminal(key: string, tab: state.Tab)
	Terminal.close(tab)
	state.close(key, tab.id)
end

-- One machine's terminals: their strip, and the one in front.
local function terminals(id: string): Node
	local key = M.panel_key(id)
	local tabs = ui.computed(function(): { state.Tab }
		local out: { state.Tab } = {}
		for _, t in state.of(key).tabs do
			if t.kind == "terminal" then
				table.insert(out, t)
			end
		end
		return out
	end)
	local function active(): string?
		local s = state.of(key)
		for _, t in tabs:get() do
			if t.id == s.active then
				return t.id
			end
		end
		local all = tabs:get()
		return if #all > 0 then all[#all].id else nil
	end
	-- Where a new terminal opens: the project Files shows there, else the
	-- machine itself (its home folder: a terminal of no chat it knows).
	local project = ui.computed(function(): any
		local p = shown_project(id)
		return if p then { id = p.id, device = p.device, path = p.path, name = p.name } else nil
	end)
	local session = ui.computed(function(): any
		return if project:get() then nil else { id = key, device = id }
	end)
	return ui.column {
		w_full = true,
		grow = 1,
		min_h = 0,
		ui.row {
			id = "machine-terminal-tabs",
			shrink = 0,
			w_full = true,
			h = 32,
			px = "$space.2",
			gap = "$zeron.space.hair",
			items = "center",
			border_sides = { 0, 0, 1, 0 },
			border_color = "$border.subtle",
			role = "tablist",
			label = ui.t("forge.machines.tools.terminals"),
			ui.each(tabs, function(tab: state.Tab): Node
				local function on(): boolean
					return active() == tab.id
				end
				return ui.row {
					class = "machine-terminal-tab",
					role = "tab",
					selected = on,
					focusable = true,
					cursor = "pointer",
					max_w = 160,
					h = 24,
					pl = "$space.2",
					pr = "$space.1",
					gap = "$space.1",
					items = "center",
					rounded = "$radius.md",
					bg = function(): string
						return if on() then "$zeron.selected.flat.bg" else "#00000000"
					end,
					color = function(): string
						return if on() then "$text.primary" else "$text.secondary"
					end,
					hover = { color = "$text.primary" },
					focus = { outline = "$zeron.focus.width", outline_color = "$zeron.focus.ring", outline_offset = -2 },
					on_click = function()
						state.activate(key, tab.id)
					end,
					ds.FadeText {
						function(): string
							local now = state.find(key, tab.id)
							return terminal_title(now or tab)
						end,
						literal = true,
						min_w = 0,
						text_size = "$font.size.sm",
					},
					ds.IconButton {
						class = "machine-terminal-close",
						icon = "close",
						size = "sm",
						tone = "quiet",
						label = ui.t("forge.machines.tools.close_terminal"),
						on_click = function()
							local now = state.find(key, tab.id)
							if now then
								close_terminal(key, now)
							end
						end,
					},
				}
			end, {
				key = function(tab: state.Tab): string
					return tab.id
				end,
				direction = "row",
				items = "center",
				gap = "$zeron.space.hair",
				min_w = 0,
			}),
			ds.IconButton {
				id = "machine-terminal-new",
				icon = "plus",
				size = "sm",
				tone = "quiet",
				label = ui.t("forge.machines.tools.new_terminal"),
				on_click = function()
					M.new_terminal(id)
				end,
			},
		},
		-- The one in front (another is another view: a swap).
		ui.presence(function(): string
			return active() or ""
		end, function(tab: string): Node
			if tab == "" then
				return ds.EmptyState {
					icon = "terminal",
					size = "sm",
					fill = true,
					title = ui.t("forge.machines.tools.no_terminals") :: any,
					action = {
						label = ui.t("forge.machines.tools.new_terminal"),
						icon = "plus",
						on_click = function()
							M.new_terminal(id)
						end,
					},
				}
			end
			return Terminal.Terminal { key = key, tab = tab, project = project, session = session }
		end, { w_full = true, grow = 1, min_h = 0 }),
	}
end

-- ── the column ─────────────────────────────────────────────────────────────

local TOOLS = {
	{ value = "screen", label = ui.t("forge.machines.tools.screen"), icon = "monitor" },
	{ value = "files", label = ui.t("forge.machines.tools.files"), icon = "folder-with-files" },
	{ value = "terminal", label = ui.t("forge.machines.tools.terminal"), icon = "terminal" },
}

M.Column = ui.component(function(props: { device: () -> string? }): Node
	local function tool(): string
		local t = M.tool:get()
		return if t == "files" or t == "terminal" then t else "screen"
	end
	return ui.column {
		id = "machine-tools",
		w_full = true,
		h_full = true,
		min_h = 0,
		ui.row {
			id = "machine-tools-tabs",
			shrink = 0,
			w_full = true,
			px = "$space.2",
			pt = "$space.1",
			ds.Tabs {
				value = M.tool,
				options = TOOLS :: any,
				size = "sm",
				label = ui.t("forge.machines.tools.label"),
				on_change = function(value: any)
					-- (A terminal for the asking, the first time: the click is
					-- the person's.)
					local id = props.device()
					if value == "terminal" and id then
						local any = false
						for _, t in state.of(M.panel_key(id)).tabs do
							any = any or t.kind == "terminal"
						end
						if not any then
							M.new_terminal(id)
						end
					end
				end,
			},
		},
		-- Each tool of each machine is its own view (a real swap): the
		-- screen's stage, a project's files, a machine's terminals.
		ui.presence(function(): string
			local id = props.device()
			return if id and device_of(id) then `{tool()}|{id}` else ""
		end, function(which: string): Node
			local kind, id = string.match(which, "^(%a+)|(.+)$")
			if not kind or not id then
				return ui.column { grow = 1 }
			end
			if kind == "screen" then
				return ForgeScreen.Tab { panel = M.panel_key(id), tab = { id = SCREEN_TAB, data = { device = id } }, held = true }
			elseif kind == "files" then
				return files_tool(function(): string?
					return id
				end)
			end
			return terminals(id)
		end, { w_full = true, grow = 1, min_h = 0 }),
	}
end)

return M
