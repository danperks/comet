-- Forge: Zeron Agents in the main window (docs/agents.md), on the host's
-- registry (@account/forge_agents):
--
--   forge_agents.Section(project?)  the sidebar's Agents section, over its
--                                 sessions, once the registry is read: its
--                                 "+" asks for a new Agent (screens/shell/
--                                 forge_agent_sheet, starting on `project()`,
--                                 the sidebar's filter); a row an Agent (its
--                                 tile, name and what it's doing), opening
--                                 its coordinator chat; under one at work, a
--                                 row for each side chat working now
--   forge_agents.RefreshButton()  the title bar's, while the chat open is an
--                                 Agent's coordinator: its pane (Board,
--                                 Memory, Settings: screens/panel/
--                                 forge_agent_pane), then Refresh
--   forge_agents.new(project?)    the New Agent sheet, opened
--   forge_agents.open_pane(agent, view?)  its pane, beside its coordinator
--   forge_agents.refresh(agent)   a fresh coordinator chat, opened
--   forge_agents.rename(id)       its row's name edited in place
--   forge_agents.coordinates(id)  whether a chat is an Agent's coordinator:
--                                 the sidebar leaves those out of Sessions
--
-- A row answers as a session's does: a click opens the chat, a double click
-- renames in place, a secondary click opens its menu (its Board and
-- Settings, Rename, Refresh, Copy: an Agent's row is not a session to pin,
-- archive or delete; archiving one is its Settings'). An Agent and
-- its coordinator chat have one name: renaming here renames both.

local ds = require("@ds")
local agents = require("@account/forge_agents")
local sessions = require("@account/sessions")
local route = require("@app/screens/shell/route")
local locale = require("@ds/locale")
local status = require("@ds/status")
local AgentTile = require("@ds/agent_tile")
local ContextMenu = require("@ds/context_menu")
local EditorMenu = require("@ds/editor_menu")
local FadeText = require("@ds/fade_text")
local Glass = require("@ds/glass")
local motion = require("@ds/motion")
local Surface = require("@ds/surface")
-- (agent-row-sleep: the chats asleep, and the transcript's words for one.)
local tools = require("@account/agent_tools")
local rules = require("@account/forge_agent_rules")
local Sleep = require("@app/screens/chat/tools/sleep")

local M = {}

-- An Agent's row: its tile beside two lines (a session's regular row).
local ROW, TILE = 40, 22
-- A side chat's under it: one line, indented past the tile.
local CHILD = 28

-- The New Agent sheet (its pickers and form), loaded the first time it's
-- asked for, its dialog placed from then on.
local sheet_used = ui.state("forge_agents_sheet_used", false)
local function sheet(): any
	return require("@app/screens/shell/forge_agent_sheet")
end

function M.new(project: string?)
	sheet().open(project)
	sheet_used:set(true)
end

-- An Agent's pane (screens/panel/forge_agent_pane), in its coordinator
-- chat's panel; `view`: which of its views ("board", "memory", "settings").
function M.open_pane(agent: agents.Agent, view: string?)
	require("@app/screens/panel/forge_agent_pane").open(agent, view)
end

-- A refresh on its way (one at a time: the button and the menu's row wait).
local refreshing = ui.state("forge_agents_refreshing", false)
-- The Agent whose row's name is being edited.
local renaming = ui.state("forge_agents_renaming", nil :: string?)
-- Optimistic sidebar order while a drag or ReorderAgents RPC is in flight.
-- Nil at rest so synced registry order (`agents.now`) is authoritative.
local pending_order = ui.state("forge_agents_order", nil :: { string }?)
local reorder_seq = 0
-- The Agent currently being dragged to reorder.
local dragging = ui.state("forge_agents_dragging", nil :: string?)
-- Drag-session guards: whether a live swap has already happened in this drag,
-- and the last swap's target/direction/pointer so variable-height blocks and
-- layout animation never oscillate back and forth.
local drag_swapped = false
local swap_guard: { id: string, dir: number, y: number, at: number }? = nil

local function current_ids(): { string }
	local out: { string } = {}
	for _, a in rules.ordered_agents(agents.now:peek().agents, pending_order:peek()) do
		table.insert(out, a.id)
	end
	return out
end

local function sync_order(next: { string })
	reorder_seq += 1
	local seq = reorder_seq
	pending_order:set(next)
	agents.reorder(next):after(function()
		if reorder_seq == seq and dragging:peek() == nil then
			pending_order:set(nil)
		end
	end, function()
		if reorder_seq == seq and dragging:peek() == nil then
			pending_order:set(nil)
		end
	end)
end

local function move_agent(dragged_id: string, target_id: string): boolean
	local ids = current_ids()
	local from = table.find(ids, dragged_id)
	local to = table.find(ids, target_id)
	if not from or not to or from == to then
		return false
	end
	pending_order:set(rules.move_agent(ids, dragged_id, target_id))
	return true
end

local function move_agent_by(id: string, delta: number)
	local ids = current_ids()
	local from = table.find(ids, id)
	if not from then
		return
	end
	local to = from + delta
	if to < 1 or to > #ids then
		return
	end
	sync_order(rules.move_agent(ids, id, ids[to]))
end

-- Why the host refused, in words: its own, but for the ones known here.
local function refusal(why: any): string?
	if why == "offline" then
		return locale.s("forge.agents.offline")
	end
	return if type(why) == "string" and why ~= "" then why else nil
end

function M.coordinates(chat: string): boolean
	return agents.by_chat:get()[chat] ~= nil
end

-- A new coordinator chat for `agent` (its memory and tasks kept, the old
-- chat archived), opened in place of the one showing.
function M.refresh(agent: agents.Agent)
	if refreshing:peek() then
		return
	end
	refreshing:set(true)
	agents.refresh(agent.id):after(function(done: any)
		refreshing:set(false)
		if type(done) == "table" and type(done.chat) == "string" and done.chat ~= "" then
			route.open_session(done.chat)
		end
	end, function(why: any)
		refreshing:set(false)
		ds.toast.show { title = locale.s("forge.agents.refresh.failed"), body = refusal(why), tone = "danger" }
	end)
end

function M.rename(agent: string)
	renaming:set(agent)
end

-- Why a name can't be an Agent's, as the host says it ("long", "invalid").
local function name_refused(why: any): string
	if why == "long" then
		return locale.s("forge.agents.rename.long", { max = agents.MAX_NAME })
	elseif why == "invalid" or why == "empty" then
		return locale.s("forge.agents.rename.invalid")
	end
	return refusal(why) or locale.s("forge.agents.rename.failed")
end

-- What a row says under its name.
local SAYS: { [string]: string } = {
	needs_you = "forge.agents.status.needs_you",
	working = "forge.agents.status.working",
	unread = "forge.agents.status.unread",
	paused = "forge.agents.status.paused",
	failed = "forge.agents.status.failed",
	idle = "forge.agents.status.idle",
}
local function says(s: agents.Status): string
	if s.kind == "working" and s.workers > 0 then
		return locale.s("forge.agents.status.working_with", { n = s.workers })
	end
	return locale.s(SAYS[s.kind])
end
M.says = says
-- An Agent asleep (agent-row-sleep): its coordinator handed Zeron a wake-up
-- time and ended its turn (`sleep`; account/agent_tools `sleeps`, what the
-- transcript's trailer reads). Its row says so in the trailer's words, in
-- place of Idle or Paused. The countdown's clock: moved only when some
-- sleep's words turn (a second at the end, a minute before), and not at
-- all while nothing sleeps.
local sleep_clock = ui.state("forge_agents_sleep_clock", 0)
ui.effect(function()
	sleep_clock:get()
	local soonest: number? = nil
	for _, s in tools.sleeps:get() do
		local wait = rules.sleep_turns_in(s.wake_at - ui.now())
		if wait and (soonest == nil or wait < soonest) then
			soonest = wait
		end
	end
	-- (A timer made in an effect belongs to its run: a sleep added or gone
	-- sets it again.)
	if soonest then
		ui.after(soonest, function()
			sleep_clock:set(sleep_clock:peek() + 1)
		end)
	end
end)

-- The countdown for `chat`, as its transcript says it; "" while it isn't
-- asleep.
local function sleep_line(chat: string): string
	sleep_clock:get()
	for _, s in tools.sleeps:get() do
		if s.id == chat then
			local left = s.wake_at - ui.now()
			if left <= 0 then
				return ui.t("chat.agent_tools.sleep.waking"):get()
			end
			return ui.t("chat.agent_tools.sleep.sleeping", { gap = Sleep.gap(left) }):get()
		end
	end
	return ""
end

-- Its mark at the row's end: the session list's own states (none, at rest).
local MARKS: { [string]: status.Kind } = { needs_you = "input", working = "working", unread = "done", failed = "failed" }

local function copy(text: string, what: string)
	ui.clipboard.write(text)
	ds.toast.show { title = locale.s("shell.sidebar.copied", { what = what }), tone = "success" }
end

local function menu(a: agents.Agent): { any }
	return {
		{
			label = locale.s("forge.agents.pane.open_board"),
			icon = "checklist",
			on_select = function()
				M.open_pane(a, "board")
			end,
		},
		{
			label = locale.s("forge.agents.pane.open_settings"),
			icon = "settings",
			on_select = function()
				M.open_pane(a, "settings")
			end,
		},
		{ separator = true },
		{
			label = locale.s("shell.sidebar.menu.rename"),
			icon = "pen",
			on_select = function()
				M.rename(a.id)
			end,
		},
		{
			label = locale.s("forge.agents.refresh.label"),
			icon = "refresh",
			disabled = refreshing:peek(),
			on_select = function()
				M.refresh(a)
			end,
		},
		{ separator = true },
		{
			label = locale.s("shell.sidebar.menu.zeron_link"),
			icon = "arrow-up-right",
			on_select = function()
				sessions.link(a.chat):after(function(link: any)
					if type(link) == "string" then
						copy(link, locale.s("shell.sidebar.menu.zeron_link"))
					end
				end, function()
					ds.toast.show { title = locale.s("shell.sidebar.menu.link_not_ready"), tone = "danger" }
				end)
			end,
		},
		{
			label = locale.s("shell.sidebar.menu.session_id"),
			icon = "document",
			on_select = function()
				copy(a.chat, locale.s("shell.sidebar.menu.session_id"))
			end,
		},
	}
end

-- Its name, or (renamed in its row) a field over it: the name selected, ↩
-- or leaving it keeps a changed one, Esc the old. A name the Agents' rule
-- refuses (past 60 characters) is said and the field stays.
local function name_line(a: agents.Agent, cur: () -> agents.Agent, strong: () -> boolean): Node
	local draft = ui.use_state(a.name)
	local function editing(): boolean
		return renaming:get() == a.id
	end
	local function done(keep: boolean, leaving: boolean?): boolean
		if renaming:peek() ~= a.id then
			return true
		end
		local v = string.match(draft:peek(), "^%s*(.-)%s*$") or ""
		if keep and v ~= "" and v ~= cur().name then
			if (utf8.len(v) or #v) > agents.MAX_NAME then
				ds.toast.show { title = name_refused("long"), tone = "danger" }
				-- (Still typing: the field stays for a shorter one.)
				if not leaving then
					return false
				end
			else
				agents.rename(a.id, v):after(function() end, function(why: any)
					ds.toast.show { title = name_refused(why), tone = "danger" }
				end)
			end
		end
		renaming:set(nil)
		return true
	end
	return ui.show(
		editing,
		ui.input(EditorMenu.on({
			id = `forge-agent-name-{a.id}`,
			value = draft,
			label = locale.t("forge.agents.rename.field"),
			placeholder = locale.t("forge.agents.rename.field"),
			grow = 1,
			min_w = 0,
			h = 17,
			px = 0,
			border = 0,
			bg = "#00000000",
			focus = { border = 0, outline = 0 },
			text_size = "$font.size.md",
			weight = "$font.weight.medium",
			color = "$text.primary",
			select_on_focus = true,
			on_key = function(e): boolean
				if e.key == "Enter" then
					done(true)
					return true
				elseif e.key == "Escape" then
					done(false)
					return true
				end
				return false
			end,
			on_blur = function()
				done(true, true)
			end,
			on_mount = function(el)
				draft:set(cur().name)
				-- (At once: the press that started it is over. Not yet laid
				-- out, a frame or two later.)
				if el:focus() then
					return
				end
				local tries = 0
				local function take()
					if renaming:peek() ~= a.id then
						return
					end
					tries += 1
					if not el:focus() and tries < 10 then
						ui.after(16, take)
					end
				end
				ui.after(16, take)
			end,
		})),
		FadeText {
			function(): string
				return cur().name
			end,
			class = "forge-agent-name",
			literal = true,
			grow = 1,
			text_size = "$font.size.md",
			weight = function(): string
				return if strong() then "$font.weight.medium" else "$font.weight.regular"
			end,
			color = function(): string
				return if strong() then "$text.primary" else "$text.secondary"
			end,
		}
	)
end

local function agent_row(a: agents.Agent, cur: () -> agents.Agent): Node
	local state = ui.computed(function(): agents.Status
		return agents.status(cur())
	end)
	local function selected(): boolean
		return route.chat:get().session == cur().chat
	end
	local function strong(): boolean
		local kind = state:get().kind
		return selected() or kind == "needs_you" or kind == "unread"
	end
	local function marked(): boolean
		return MARKS[state:get().kind] ~= nil
	end
	-- (agent-row-sleep.)
	local sleep = ui.computed(function(): string
		return sleep_line(cur().chat)
	end)
	local function asleep(): boolean
		return rules.shows_sleep(state:get().kind, sleep:get())
	end
	local row_ref = ui.ref()
	return ContextMenu {
		label = locale.t("forge.agents.row.actions"),
		ring = "$radius.md",
		w_full = true,
		shrink = 0,
		items = function()
			return menu(cur())
		end,
		Surface {
			id = `forge-agent-{a.id}`,
			ref = row_ref,
			class = "forge-agent-row",
			provide = { session = a.chat },
			depth = "flat",
			selected = selected,
			label = function(): string
				return locale.s("forge.agents.row.open", { name = cur().name })
			end,
			role = "button",
			w_full = true,
			h = ROW,
			shrink = 0,
			border = 0,
			rounded = "$radius.md",
			overflow = "hidden",
			on_click = function()
				if renaming:peek() ~= a.id then
					route.open_session(cur().chat)
				end
			end,
			-- (Once the click is over, as a session's row: nothing of the
			-- press left to take focus back from the field.)
			on_press = function(e: PointerEvent)
				if e.clicks == 2 then
					ui.after(0, function()
						M.rename(a.id)
					end)
				end
			end,
			on_key = function(e: any): boolean?
				if renaming:peek() == a.id then
					return nil
				end
				if e.alt and (e.key == "ArrowUp" or e.key == "ArrowDown") then
					move_agent_by(a.id, if e.key == "ArrowUp" then -1 else 1)
					return true
				end
				return nil
			end,
			on_drag = function(): any
				if renaming:peek() == a.id then
					return nil
				end
				drag_swapped = false
				swap_guard = nil
				dragging:set(a.id)
				return { forge_agent = a.id }
			end,
			drag_preview = function(): Node
				local now = cur()
				local s = state:peek()
				local r = row_ref:peek()
				local w = if r and r.width and r.width > 0 then r.width else ((ui.theme.get("zeron.menu.width") :: number?) or 232)
				local card: { [any]: any } = {
					w = w,
					h = ROW,
					px = "$space.2",
					gap = "$space.2",
					items = "center",
					rounded = "$radius.md",
					overflow = "hidden",
					AgentTile {
						glyph = now.glyph,
						tint = now.tint,
						size = TILE,
					},
					ui.column {
						grow = 1,
						min_w = 0,
						gap = "$zeron.space.hair",
						FadeText {
							now.name,
							literal = true,
							w_full = true,
							text_size = "$font.size.md",
							weight = "$font.weight.medium",
							color = "$text.primary",
						},
						FadeText {
							rules.row_line(s.kind, says(s), sleep:peek()),
							w_full = true,
							text_size = "$font.size.xs",
							color = if s.kind == "needs_you" then "$zeron.status.input" else "$text.tertiary",
						},
					},
				}
				Glass.style(card, "menu")
				return ui.row(card)
			end,
			on_drag_end = function()
				local committed = drag_swapped
				local next = pending_order:peek()
				dragging:set(nil)
				drag_swapped = false
				swap_guard = nil
				if committed and next then
					sync_order(next)
				elseif not committed then
					pending_order:set(nil)
				end
			end,
			ui.row {
				w_full = true,
				h_full = true,
				px = "$space.2",
				gap = "$space.2",
				items = "center",
				AgentTile {
					glyph = function(): agents.Glyph
						return cur().glyph
					end,
					tint = function(): string?
						return cur().tint
					end,
					size = TILE,
				},
				ui.column {
					grow = 1,
					min_w = 0,
					gap = "$zeron.space.hair",
					ui.row { w_full = true, h = 17, items = "center", name_line(a, cur, strong) },
					ui.row {
						w_full = true,
						gap = "$space.1",
						items = "center",
						-- (agent-row-sleep: the moon, beside a countdown.)
						ui.show(asleep, ui.row {
							class = "forge-agent-moon",
							shrink = 0,
							color = "$text.tertiary",
							aria_hidden = true,
							ds.Icon { name = "moon", size = 11 },
						}),
						FadeText {
							function(): string
								local s = state:get()
								return rules.row_line(s.kind, says(s), sleep:get())
							end,
							class = "forge-agent-status",
							grow = 1,
							text_size = "$font.size.xs",
							color = function(): string
								return if state:get().kind == "needs_you" then "$zeron.status.input" else "$text.tertiary"
							end,
						},
					},
				},
				ui.show(marked, ui.div {
					class = "forge-agent-mark",
					shrink = 0,
					status.StatusIcon {
						kind = function(): status.Kind
							return MARKS[state:get().kind] or "done"
						end,
						size = 12,
					},
				}),
			},
		},
	}
end

-- A side chat working under its Agent: its ring, its title, how long ago it
-- last moved. A click opens it alone.
local function worker_row(c: sessions.Child, cur: () -> sessions.Child): Node
	local function selected(): boolean
		return route.chat:get().session == c.id
	end
	return Surface {
		id = `forge-agent-worker-{c.id}`,
		class = "forge-agent-worker",
		provide = { session = c.id },
		depth = "flat",
		selected = selected,
		label = function(): string
			return locale.s("forge.agents.worker.open", { title = cur().title })
		end,
		role = "button",
		w_full = true,
		h = CHILD,
		shrink = 0,
		border = 0,
		rounded = "$radius.md",
		overflow = "hidden",
		on_click = function()
			route.open_session(c.id)
		end,
		ui.row {
			w_full = true,
			h_full = true,
			-- (Under its Agent's name: past the tile.)
			pl = ui.raw(8 + TILE + 8, "under its Agent's name, past the tile"),
			pr = "$space.2",
			gap = "$space.2",
			items = "center",
			status.StatusIcon { kind = "working", size = 12 },
			FadeText {
				function(): string
					return cur().title
				end,
				literal = true,
				grow = 1,
				text_size = "$font.size.sm",
				color = function(): string
					return if selected() then "$text.primary" else "$text.secondary"
				end,
			},
			ui.text {
				function(): string
					return status.ago(status.since(cur().updated))
				end,
				shrink = 0,
				text_size = "$font.size.xs",
				color = "$text.tertiary",
				tabular = true,
			},
		},
	}
end

-- An Agent's row, then each side chat working under it: siblings, so a
-- click on one opens it alone.
local function block(a: agents.Agent, cur: () -> agents.Agent): Node
	local workers = ui.computed(function(): { sessions.Child }
		return agents.workers(cur())
	end)
	return ui.column {
		w_full = true,
		gap = "$zeron.list.gap",
		opacity = function(): number
			return if dragging:get() == a.id then 0.35 else 1
		end,
		drop_when = function(payload: any): boolean
			return type(payload) == "table" and payload.forge_agent ~= nil and payload.forge_agent ~= a.id
		end,
		on_drag_over = function(payload: any, e: any)
			local dragged = payload.forge_agent
			if type(dragged) ~= "string" or not e or not e.h or e.h <= 0 then
				return
			end
			local ids = current_ids()
			local from, here = table.find(ids, dragged), table.find(ids, a.id)
			if not from or not here or from == here then
				return
			end
			local dir = if from < here then 1 else -1
			local mid = e.h / 2
			local past = if dir > 0 then e.local_y >= mid else e.local_y <= mid
			if not past then
				return
			end
			if swap_guard and swap_guard.id == a.id and swap_guard.dir ~= dir then
				local moved_back = if dir > 0 then (e.y or 0) > swap_guard.y + 4 else (e.y or 0) < swap_guard.y - 4
				if not moved_back or (ui.now() - swap_guard.at) < motion.ms(motion.BASE) then
					return
				end
			end
			if move_agent(dragged, a.id) then
				drag_swapped = true
				swap_guard = { id = a.id, dir = dir, y = e.y or 0, at = ui.now() }
			end
		end,
		on_drag_leave = function()
			if swap_guard and swap_guard.id == a.id then
				swap_guard = nil
			end
		end,
		on_drop = function(payload: any)
			local dragged = payload.forge_agent
			if type(dragged) ~= "string" then
				return
			end
			if not drag_swapped then
				if move_agent(dragged, a.id) then
					drag_swapped = true
				end
			end
		end,
		agent_row(a, cur),
		ui.each(workers, function(c: sessions.Child, _i: number, row: State<sessions.Child>): Node
			return worker_row(c, function(): sessions.Child
				return row:get()
			end)
		end, {
			key = function(c: sessions.Child): string
				return c.id
			end,
			w_full = true,
			gap = "$zeron.list.gap",
		}),
	}
end

-- The section: there once the registry is read (with none yet, its head
-- alone: where the first Agent is made).
function M.Section(project: (() -> string?)?): Node
	local list = ui.computed(function(): { agents.Agent }
		return rules.ordered_agents(agents.now:get().agents, pending_order:get())
	end)
	return ui.show(
		function(): boolean
			return agents.now:get().ready == true
		end,
		ui.column {
			id = "forge-agents",
			w_full = true,
			shrink = 0,
			gap = "$zeron.list.gap",
			pb = "$space.1",
			ui.row {
				w_full = true,
				h = 24,
				pl = "$space.2",
				pr = "$space.1",
				items = "center",
				ui.text {
					locale.t("forge.agents.title"),
					grow = 1,
					min_w = 0,
					text_size = "$font.size.xs",
					weight = "$font.weight.medium",
					color = "$text.tertiary",
				},
				ds.IconButton {
					id = "forge-agents-new",
					icon = "plus",
					label = locale.t("forge.agents.new.title"),
					tooltip = locale.s("forge.agents.new.title"),
					size = "sm",
					tone = "quiet",
					on_click = function()
						M.new(if project then project() else nil)
					end,
				},
			},
			ui.each(list, function(a: agents.Agent, _i: number, row: State<agents.Agent>?): Node
				return block(a, function(): agents.Agent
					return (if row then row:get() else agents.by_id(a.id)) or a
				end)
			end, {
				key = function(a: agents.Agent): string
					return a.id
				end,
				w_full = true,
				gap = "$zeron.list.gap",
				animate = motion.layout({ duration = motion.BASE, ease = motion.EASE }),
			}),
			-- (The sheet's dialog: there from the first time it's asked for.)
			ui.presence(function(): string?
				return if sheet_used:get() then "sheet" else nil
			end, function(): Node
				return sheet().Dialog()
			end),
		}
	)
end

-- The title bar's, only while the chat open coordinates an Agent (a session
-- or a side chat has none): its pane, then Refresh.
function M.RefreshButton(size: number?): Node
	local function agent(): agents.Agent?
		return agents.for_chat(route.chat:get().session)
	end
	return ui.show(
		function(): boolean
			return route.current:get().name == "session" and agent() ~= nil
		end,
		ui.row {
			items = "center",
			gap = "$zeron.island.gap",
			ds.IconButton {
				id = "forge-agent-pane-open",
				icon = "checklist",
				label = locale.t("forge.agents.pane.open"),
				tooltip = locale.s("forge.agents.pane.open_tooltip"),
				tooltip_side = "bottom",
				w = size,
				h = size,
				tone = "bar",
				on_click = function()
					local a = agents.for_chat(route.chat:peek().session)
					if a then
						M.open_pane(a)
					end
				end,
			},
			ds.IconButton {
				id = "forge-agent-refresh",
				icon = "refresh",
				label = locale.t("forge.agents.refresh.agent"),
				tooltip = locale.s("forge.agents.refresh.tooltip"),
				tooltip_side = "bottom",
				w = size,
				h = size,
				tone = "bar",
				disabled = function(): boolean
					return refreshing:get()
				end,
				on_click = function()
					local a = agents.for_chat(route.chat:peek().session)
					if a then
						M.refresh(a)
					end
				end,
			},
		}
	)
end

return M
