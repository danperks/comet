-- Forge: the New Agent sheet (docs/agents.md), as the old desktop's
-- (crates/ui shell/agent_sheet.rs). One dialog for the window, opened from
-- the "+" of the sidebar's Agents section (screens/shell/forge_agents).
--
--   sheet.open(project?)  asks for a new Agent, starting on that project
--                         (the sidebar's filter, when it names one)
--   sheet.Dialog()        the dialog, placed once in the window
--
-- What it asks:
--   Name        with its tile beside it, as it will look; a click on the
--               tile opens the icon and colour picker under them
--   Projects    the ones in its scope. An Agent runs on one host: once one
--               is picked, only that device's can join it
--   Coordinator the harness and model its coordinator chat runs on. The
--               harnesses are its would-be host's (its projects' device,
--               else this one), asked again as that changes; the first
--               offered starts picked, and its default model
--   Autonomy    how much it decides on its own, with a line saying so
--   First directive  what it works on first, if anything
--
-- Create Agent makes it on its host and opens its coordinator chat. What
-- can't be sent says why under the form, and the form stays.

local ds = require("@ds")
local agents = require("@account/forge_agents")
local sessions = require("@account/sessions")
local route = require("@app/screens/shell/route")
local locale = require("@ds/locale")
local AgentTile = require("@ds/agent_tile")
local AgentPicker = require("@ds/agent_picker")

local M = {}

type Listed<T> = { state: "idle" | "loading" | "ready" | "error", list: { T }, error: string? }
-- The harnesses of `device` (the host the form works out; nil, this one).
type Catalog = { device: string?, state: "idle" | "loading" | "ready" | "error", list: { agents.Harness }, error: string? }

local open = ui.state("forge_agent_sheet_open", false)
local name = ui.state("forge_agent_sheet_name", "")
local directive = ui.state("forge_agent_sheet_directive", "")
local picked = ui.state("forge_agent_sheet_projects", {} :: { string })
local harness = ui.state("forge_agent_sheet_harness", nil :: string?)
-- The model picked (nil: the harness's default).
local model = ui.state("forge_agent_sheet_model", nil :: string?)
local autonomy = ui.state("forge_agent_sheet_autonomy", "pragmatic")
local icon = ui.state("forge_agent_sheet_icon", nil :: string?)
local tint = ui.state("forge_agent_sheet_tint", nil :: string?)
local look_open = ui.state("forge_agent_sheet_look_open", false)
local catalog = ui.state("forge_agent_sheet_catalog", { state = "idle", list = {} } :: Catalog)
local models = ui.state("forge_agent_sheet_models", {} :: { [string]: Listed<agents.Model> })
local busy = ui.state("forge_agent_sheet_busy", false)
-- Why it couldn't be sent, in words.
local failed = ui.state("forge_agent_sheet_failed", nil :: string?)

-- The tile beside the name.
local TILE = 32
-- The projects' list: a row each, five of them and a bit of the next (so
-- it reads as more), then it scrolls.
local PROJECT_ROW = 28
local PROJECTS_H = 150

-- Why the host refused, in words: its own, but for the ones known here.
local function refusal(why: any): string
	if why == "offline" then
		return locale.s("forge.agents.offline")
	elseif why == "empty" then
		return locale.s("forge.agents.new.problem.empty")
	elseif why == "long" then
		return locale.s("forge.agents.new.problem.long", { max = agents.MAX_NAME })
	elseif why == "invalid" then
		return locale.s("forge.agents.rename.invalid")
	elseif why == "harness" then
		return locale.s("forge.agents.new.problem.harness")
	end
	return if type(why) == "string" and why ~= "" then why else locale.s("forge.agents.new.failed")
end

-- The device the Agent would live on, as the form stands.
local function host(): string?
	local now = sessions.now:peek()
	return agents.draft_host(now.projects, picked:peek(), now.here)
end

-- The harness's models, once listed.
local function listed(tracked: boolean): { agents.Model }
	local h = if tracked then harness:get() else harness:peek()
	local all = if tracked then models:get() else models:peek()
	local m = if h then all[h] else nil
	return if m and m.state == "ready" then m.list else {}
end

-- The model a coordinator would run on: the one picked, else the harness's
-- default (the one it marks, else its first).
local function chosen_model(tracked: boolean): agents.Model?
	local list = listed(tracked)
	local id = if tracked then model:get() else model:peek()
	local default: agents.Model? = nil
	for _, m in list do
		if m.id == id then
			return m
		end
		if m.default then
			default = m
		end
	end
	return default or list[1]
end

-- Answers to a list asked before the form moved on are dropped.
local serial = 0

-- The name's input: where the keyboard starts (a modal starts on its first
-- control, which is the tile beside it).
local name_input = ui.ref()
local function focus_name()
	local tries = 0
	local function take()
		tries += 1
		local el = name_input:peek()
		if not open:peek() or (el and el:focus()) or tries >= 10 then
			return
		end
		ui.after(16, take)
	end
	ui.after(0, take)
end

-- (Shown as picked: the select names the model the coordinator would get.)
local function settle_model()
	local m = chosen_model(false)
	model:set(if m then m.id else nil)
end

local function load_models()
	local h = harness:peek()
	if not h then
		return
	end
	if models:peek()[h] then
		settle_model()
		return
	end
	local mine = serial
	models:set_key(h, { state = "loading", list = {} })
	agents.models(catalog:peek().device, h):after(function(list: any)
		if serial ~= mine then
			return
		end
		models:set_key(h, { state = "ready", list = if type(list) == "table" then list else {} })
		if harness:peek() == h then
			settle_model()
		end
	end, function(why: any)
		if serial == mine then
			models:set_key(h, { state = "error", list = {}, error = refusal(why) })
		end
	end)
end

-- The harness list follows the would-be host: picking a project on another
-- device lists that device's harnesses.
local function sync()
	local device = host()
	local now = catalog:peek()
	if now.state ~= "idle" and now.device == device then
		return
	end
	serial += 1
	local mine = serial
	ui.batch(function()
		catalog:set({ device = device, state = "loading", list = {} })
		models:set({})
	end)
	agents.harnesses(device):after(function(list: any)
		if serial ~= mine then
			return
		end
		local offered: { agents.Harness } = if type(list) == "table" then list else {}
		local kept = false
		for _, h in offered do
			if h.id == harness:peek() then
				kept = true
			end
		end
		ui.batch(function()
			catalog:set({ device = device, state = "ready", list = offered })
			-- (The first offered starts picked; one no longer offered goes.)
			if not kept then
				harness:set(if offered[1] then offered[1].id else nil)
				model:set(nil)
			end
		end)
		load_models()
	end, function(why: any)
		if serial == mine then
			catalog:set({ device = device, state = "error", list = {}, error = refusal(why) })
		end
	end)
end

local function pick_harness(id: string)
	if harness:peek() ~= id then
		ui.batch(function()
			harness:set(id)
			model:set(nil)
		end)
	end
	load_models()
end

local function toggle_project(id: string)
	picked:set(agents.toggle_project(sessions.now:peek().projects, picked:peek(), id))
	sync()
end

function M.open(project: string?)
	local start: { string } = {}
	for _, p in sessions.now:peek().projects do
		if p.id == project then
			start = { p.id }
		end
	end
	ui.batch(function()
		name:set("")
		directive:set("")
		picked:set(start)
		harness:set(nil)
		model:set(nil)
		autonomy:set("pragmatic")
		icon:set(nil)
		tint:set(nil)
		look_open:set(false)
		catalog:set({ state = "idle", list = {} })
		models:set({})
		busy:set(false)
		failed:set(nil)
		open:set(true)
	end)
	sync()
	focus_name()
end

local function submit()
	if busy:peek() then
		return
	end
	local problem = agents.draft_problem(name:peek(), harness:peek())
	if problem then
		failed:set(refusal(problem))
		return
	end
	local m = chosen_model(false)
	ui.batch(function()
		busy:set(true)
		failed:set(nil)
	end)
	agents.create({
		name = name:peek(),
		icon = icon:peek(),
		tint = tint:peek(),
		projects = picked:peek(),
		device = host(),
		harness = harness:peek(),
		model = if m then m.id else nil,
		reasoning = if m then m.reasoning else nil,
		autonomy = autonomy:peek(),
		directive = directive:peek(),
	}):after(function(made: any)
		ui.batch(function()
			busy:set(false)
			open:set(false)
		end)
		if type(made) == "table" and type(made.chat) == "string" and made.chat ~= "" then
			route.open_session(made.chat)
		end
	end, function(why: any)
		ui.batch(function()
			busy:set(false)
			failed:set(refusal(why))
		end)
	end)
end

-- A part of the form: what it's called, over it.
local function part(label: string, ...: Node): Node
	return ui.column {
		w_full = true,
		gap = "$space.2",
		ui.text { locale.t(label), text_size = "$font.size.sm", weight = "$font.weight.medium", color = "$text.secondary" },
		...,
	}
end

-- A line saying where a list stands (loading, none, what went wrong).
local function note(says: () -> string, id: string?): Node
	return ui.text { says, id = id, text_size = "$font.size.sm", color = "$text.tertiary", wrap = true, w_full = true }
end

-- Its name, with its tile as it will look: the tile opens the picker.
local function name_row(): Node
	return ui.row {
		w_full = true,
		gap = "$space.2",
		items = "end",
		ui.button {
			id = "forge-agent-sheet-look",
			label = locale.t("forge.agents.look.title"),
			tooltip = locale.s("forge.agents.look.title"),
			expanded = function(): boolean
				return look_open:get()
			end,
			shrink = 0,
			p = "$zeron.space.hair",
			rounded = "$radius.md",
			bg = "#00000000",
			border = 1,
			border_color = function(): string
				return if look_open:get() then "$text.secondary" else "$border"
			end,
			cursor = "pointer",
			hover = { border_color = "$text.tertiary" },
			focus = { outline = 1, outline_offset = 1, outline_color = "$focus.ring" },
			on_click = function()
				look_open:set(not look_open:peek())
			end,
			AgentTile {
				glyph = function(): agents.Glyph
					return agents.glyph_of(icon:get(), name:get())
				end,
				tint = function(): string?
					return agents.tint_color(tint:get())
				end,
				size = TILE,
			},
		},
		ui.div {
			grow = 1,
			min_w = 0,
			ds.TextField {
				value = name,
				label = locale.t("forge.agents.new.name"),
				placeholder = locale.t("forge.agents.new.name"),
				input_ref = name_input,
				w_full = true,
			},
		},
	}
end

local function project_row(p: sessions.Project, cur: () -> sessions.Project): Node
	local function checked(): boolean
		return table.find(picked:get(), p.id) ~= nil
	end
	local function enabled(): boolean
		return checked() or agents.project_selectable(sessions.projects:get(), picked:get(), cur())
	end
	return ui.row {
		id = `forge-agent-sheet-project-{p.id}`,
		class = "forge-agent-sheet-project",
		w_full = true,
		h = PROJECT_ROW,
		shrink = 0,
		px = "$space.1",
		gap = "$space.2",
		items = "center",
		opacity = function(): any
			return if enabled() then 1 else "$zeron.disabled"
		end,
		ui.div {
			grow = 1,
			min_w = 0,
			ds.Checkbox {
				value = checked,
				label = function(): string
					return cur().name
				end,
				-- (One on another device than the first pick's is refused.)
				on_change = function()
					toggle_project(p.id)
				end,
			},
		},
		ui.text {
			function(): string
				for _, d in sessions.devices:get() do
					if d.id == cur().device then
						return d.name
					end
				end
				return ""
			end,
			literal = true,
			shrink = 0,
			text_size = "$font.size.xs",
			color = "$text.tertiary",
		},
	}
end

local function projects_part(): Node
	return part(
		"forge.agents.new.projects",
		ui.show(
			function(): boolean
				return #sessions.projects:get() > 0
			end,
			ui.scroll {
				id = "forge-agent-sheet-projects",
				w_full = true,
				-- (A scroll takes all the height it may: told how much.)
				max_h = function(): number
					return math.min(#sessions.projects:get() * PROJECT_ROW, PROJECTS_H)
				end,
				overscroll = "contain",
				ui.each(sessions.projects, function(p: sessions.Project, _i: number, row: State<sessions.Project>): Node
					return project_row(p, function(): sessions.Project
						return row:get()
					end)
				end, {
					key = function(p: sessions.Project): string
						return p.id
					end,
					w_full = true,
				}),
			},
			note(function(): string
				return locale.s("forge.agents.new.no_projects")
			end, "forge-agent-sheet-no-projects")
		)
	)
end

-- A harness to pick: one of a choice, the one picked ringed.
local function harness_chip(h: agents.Harness): Node
	local function on(): boolean
		return harness:get() == h.id
	end
	return ds.Button {
		h.label,
		id = `forge-agent-sheet-harness-{h.id}`,
		class = "forge-agent-sheet-harness",
		size = "sm",
		tone = "secondary",
		role = "radio",
		checked = on,
		border = 1,
		border_color = function(): string
			return if on() then "$zeron.focus.ring" else "#00000000"
		end,
		on_click = function()
			pick_harness(h.id)
		end,
	}
end

local function coordinator_part(): Node
	local function models_now(): Listed<agents.Model>?
		local h = harness:get()
		return if h then models:get()[h] else nil
	end
	return part(
		"forge.agents.new.coordinator",
		ui.switch(function(): string
			local c = catalog:get()
			if c.state == "ready" then
				return if #c.list > 0 then "list" else "none"
			end
			return if c.state == "error" then "error" else "loading"
		end, {
			list = ui.each(
				ui.computed(function(): { agents.Harness }
					return catalog:get().list
				end),
				harness_chip,
				{
					key = function(h: agents.Harness): string
						return h.id
					end,
					id = "forge-agent-sheet-harnesses",
					role = "radiogroup",
					label = locale.t("forge.agents.new.harness"),
					direction = "row",
					flex_wrap = true,
					w_full = true,
					gap = "$space.2",
				}
			),
			none = note(function(): string
				return locale.s("forge.agents.new.no_harness")
			end, "forge-agent-sheet-no-harness"),
			error = note(function(): string
				return locale.s("forge.agents.new.harness_failed", { why = catalog:get().error or "" })
			end, "forge-agent-sheet-harness-error"),
			loading = note(function(): string
				return locale.s("forge.agents.new.harness_loading")
			end),
		}),
		ui.switch(function(): string
			local m = models_now()
			if m == nil then
				return "nothing"
			elseif m.state == "ready" then
				return if #m.list > 0 then "list" else "default"
			end
			return if m.state == "error" then "error" else "loading"
		end, {
			list = ds.Select {
				value = model,
				name = locale.t("forge.agents.new.model"),
				placeholder = locale.t("forge.agents.new.default_model"),
				w_full = true,
				options = function(): { any }
					local out: { any } = {}
					for _, m in listed(true) do
						table.insert(out, { value = m.id, label = m.label })
					end
					return out
				end,
			},
			default = note(function(): string
				return locale.s("forge.agents.new.default_model")
			end),
			error = note(function(): string
				local m = models_now()
				return locale.s("forge.agents.new.models_failed", { why = (if m then m.error else nil) or "" })
			end),
			loading = note(function(): string
				return locale.s("forge.agents.new.models_loading")
			end),
		})
	)
end

local function autonomy_options(): { any }
	local out: { any } = {}
	for _, a in agents.AUTONOMY do
		table.insert(out, { value = a, label = locale.t(`forge.agents.autonomy.{a}`) })
	end
	return out
end
M.autonomy_options = autonomy_options

local function autonomy_part(): Node
	return part(
		"forge.agents.new.autonomy",
		ds.Segmented {
			value = autonomy,
			label = locale.t("forge.agents.new.autonomy"),
			id = "forge-agent-sheet-autonomy",
			fill = true,
			options = autonomy_options(),
		},
		note(function(): string
			return locale.s(`forge.agents.autonomy.hint.{autonomy:get()}`)
		end, "forge-agent-sheet-autonomy-hint")
	)
end

function M.Dialog(): Node
	return ds.Dialog {
		open = open,
		title = locale.t("forge.agents.new.title") :: any,
		body = locale.t("forge.agents.new.body") :: any,
		size = "md",
		hold = function(): boolean
			return busy:get()
		end,
		confirm = {
			label = function(): string
				return locale.s(if busy:get() then "forge.agents.new.creating" else "forge.agents.new.create")
			end,
			keep_open = true,
			busy = function(): boolean
				return busy:get()
			end,
			on_click = submit,
		},
		ui.column {
			id = "forge-agent-sheet",
			w_full = true,
			gap = "$space.4",
			name_row(),
			ui.show(function(): boolean
				return look_open:get()
			end, AgentPicker {
				id = "forge-agent-sheet-picker",
				icons = function(): { string }
					return agents.look:get().icons
				end,
				tints = function(): { agents.Tint }
					return agents.look:get().tints
				end,
				icon = function(): string?
					return icon:get()
				end,
				tint = function(): string?
					return tint:get()
				end,
				initial = function(): string
					return agents.glyph_of(nil, name:get()).value
				end,
				on_icon = function(v: string?)
					icon:set(v)
				end,
				on_tint = function(v: string?)
					tint:set(v)
				end,
			}),
			projects_part(),
			coordinator_part(),
			autonomy_part(),
			ds.TextArea {
				value = directive,
				label = locale.t("forge.agents.new.directive"),
				placeholder = locale.t("forge.agents.new.directive_placeholder"),
				rows = 3,
				max_rows = 7,
				w_full = true,
			},
			ui.show(function(): boolean
				return failed:get() ~= nil
			end, ui.row {
				id = "forge-agent-sheet-error",
				role = "alert",
				w_full = true,
				gap = "$space.2",
				items = "center",
				color = "$danger",
				ds.Icon { name = "danger-triangle", size = 14 },
				ui.text {
					function(): string
						return failed:get() or ""
					end,
					literal = true,
					text_size = "$font.size.sm",
					wrap = true,
					grow = 1,
				},
			}),
		},
	}
end

return M
