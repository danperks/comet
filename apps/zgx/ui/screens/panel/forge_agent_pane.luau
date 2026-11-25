-- Forge: a Zeron Agent's pane (docs/agents.md), as the old desktop's
-- (crates/ui shell/agent_pane.rs): a tab of its coordinator chat's panel,
-- titled by the Agent, beside the chat.
--
--   pane.open(agent)   its tab in its coordinator chat's panel (the one
--                      already there, else a new one), the chat showing
--   pane.title(tab)    a panel tab's title if it's an Agent's (its name as
--                      it's called now), else nil
--   pane.tab(tab)      that tab's body, else nil
--   pane.agent_of(tab) which Agent a panel tab is of, if any
--
-- Its head: the Agent's tile, its name (a double click renames it in
-- place: an Agent and its coordinator chat have one name) and a line saying
-- how it decides and where it lives. Under it, three views:
--
--   Board     the ledger's tasks in columns (Running, Verifying / Review,
--             Pending, Blocked, Done, Cancelled: only those with a task),
--             a card each: its id and title, which attempt it's on, its
--             newest check, and the worker chat it links to (opened as a
--             tab beside the coordinator). A task still open can be
--             cancelled.
--   Memory    the files in its home folder, read only: one opens to its
--             text, drawn as markdown.
--   Settings  its name, icon and colour, autonomy, limits (workers at
--             once, attempts per task), Pause or Resume, and Archive (asked
--             first: its coordinator chat is archived with it).
--
-- Its host is followed only while the pane shows (the host counts who
-- follows, src/forge_agents.rs).

local ds = require("@ds")
local agents = require("@account/forge_agents")
local sessions = require("@account/sessions")
local route = require("@app/screens/shell/route")
local lanes = require("@app/screens/chat/lanes")
local locale = require("@ds/locale")
local status = require("@ds/status")
local AgentTile = require("@ds/agent_tile")
local AgentPicker = require("@ds/agent_picker")
local EditorMenu = require("@ds/editor_menu")
local FadeText = require("@ds/fade_text")
local Markdown = require("@ds/markdown")

local M = {}

-- The panel tab an Agent's pane is: a plugin's tab in the panel's terms
-- (screens/panel/state), drawn here rather than by a plugin.
M.PLUGIN = "forge.agent"

-- Where its tab opens: the panel's `open_plugin_tab`, given by the panel as
-- it loads (so this module needs no panel to load).
M.opener = nil :: ((session: any, tab: { [string]: any }) -> ())?

-- Which view each Agent's pane shows, by its id (kept outside the pane, so
-- coming back to its tab finds it as it was).
local views = ui.state("forge_agent_pane_views", {} :: { [string]: string })
-- The Agent whose name is being edited in its pane's head.
local renaming = ui.state("forge_agent_pane_renaming", nil :: string?)
-- The memory file each pane has open: { path, state, text?, error? }.
type Memory = { path: string, state: "loading" | "ready" | "error", text: string?, error: string? }
local reading = ui.state("forge_agent_pane_memory", {} :: { [string]: Memory })

-- The head's tile.
local TILE = 28

function M.agent_of(tab: any): string?
	if type(tab) ~= "table" or tab.kind ~= "plugin" or tab.plugin ~= M.PLUGIN then
		return nil
	end
	return if type(tab.data) == "table" and type(tab.data.agent) == "string" then tab.data.agent else nil
end

function M.title(tab: any): string?
	local id = M.agent_of(tab)
	if not id then
		return nil
	end
	local a = agents.by_id(id)
	return if a then a.name else tab.title
end

-- Why the host refused, in words: its own, but for the ones known here.
local function refusal(why: any): string?
	if why == "offline" then
		return locale.s("forge.agents.offline")
	elseif why == "gone" then
		return locale.s("forge.agents.pane.gone")
	end
	return if type(why) == "string" and why ~= "" then why else nil
end

local function device_name(id: string): string
	for _, d in sessions.devices:get() do
		if d.id == id then
			return d.name
		end
	end
	return locale.s("shell.sidebar.unknown_device")
end

function M.open(agent: agents.Agent, view: string?)
	if view then
		views:set_key(agent.id, view)
	end
	if route.chat:peek().session ~= agent.chat then
		route.open_session(agent.chat)
	end
	local opener = M.opener
	if not opener then
		-- (The panel not loaded yet: it gives its opener as it loads.)
		local panel = (require :: any)("@app/screens/shell/boundary").load("@app/screens/panel")
		opener = if panel then panel.open_plugin_tab else nil
	end
	if opener then
		opener(agent.chat, { plugin = M.PLUGIN, kind = "agent", title = agent.name, icon = "bot", data = { key = agent.id, agent = agent.id } })
	end
end

-- A change to its settings, sent; refused, said (and `refused` run: what
-- showed the change goes back).
local function change(agent: string, what: agents.Change, refused: (() -> ())?)
	agents.update(agent, what):after(function() end, function(why: any)
		ds.toast.show { title = locale.s("forge.agents.pane.update_failed"), body = refusal(why), tone = "danger" }
		if refused then
			refused()
		end
	end)
end

-- A quiet line in the pane's body (loading, nothing yet, out of reach).
local function note(says: string | Message | () -> string, id: string?): Node
	return ui.text { says, id = id, text_size = "$font.size.sm", color = "$text.tertiary", wrap = true, w_full = true }
end

-- ---------------------------------------------------------------------------
-- The head.

-- Its name, or (renaming) a field over it: the name selected, ↩ or leaving
-- it keeps a changed one, Esc the old (the sidebar row's rule).
local function name_line(id: string, cur: () -> agents.Agent?): Node
	local draft = ui.use_state("")
	local function name(): string
		local a = cur()
		return if a then a.name else ""
	end
	local function done(keep: boolean, leaving: boolean?)
		if renaming:peek() ~= id then
			return
		end
		local v = string.match(draft:peek(), "^%s*(.-)%s*$") or ""
		if keep and v ~= "" and v ~= name() then
			if (utf8.len(v) or #v) > agents.MAX_NAME then
				ds.toast.show { title = locale.s("forge.agents.rename.long", { max = agents.MAX_NAME }), tone = "danger" }
				-- (Still typing: the field stays for a shorter one.)
				if not leaving then
					return
				end
			else
				agents.rename(id, v):after(function() end, function(why: any)
					local said = if why == "long"
						then locale.s("forge.agents.rename.long", { max = agents.MAX_NAME })
						elseif why == "invalid" or why == "empty" then locale.s("forge.agents.rename.invalid")
						else refusal(why) or locale.s("forge.agents.rename.failed")
					ds.toast.show { title = said, tone = "danger" }
				end)
			end
		end
		renaming:set(nil)
	end
	return ui.show(
		function(): boolean
			return renaming:get() == id
		end,
		ui.input(EditorMenu.on({
			id = "forge-agent-pane-name-editor",
			value = draft,
			label = locale.t("forge.agents.rename.field"),
			placeholder = locale.t("forge.agents.rename.field"),
			grow = 1,
			min_w = 0,
			h = 20,
			px = 0,
			border = 0,
			bg = "#00000000",
			focus = { border = 0, outline = 0 },
			text_size = "$font.size.lg",
			weight = "$font.weight.semibold",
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
				draft:set(name())
				if el:focus() then
					return
				end
				local tries = 0
				local function take()
					if renaming:peek() ~= id then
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
		ui.div {
			id = "forge-agent-pane-name",
			grow = 1,
			min_w = 0,
			-- (Once the press is over: nothing of it left to take focus back
			-- from the field.)
			on_press = function(e: PointerEvent)
				if e.clicks == 2 then
					ui.after(0, function()
						renaming:set(id)
					end)
				end
			end,
			FadeText {
				name,
				literal = true,
				w_full = true,
				text_size = "$font.size.lg",
				weight = "$font.weight.semibold",
				color = "$text.primary",
			},
		}
	)
end

local function head(id: string, cur: () -> agents.Agent?): Node
	return ui.row {
		id = "forge-agent-pane-head",
		w_full = true,
		shrink = 0,
		gap = "$space.3",
		items = "center",
		px = "$space.4",
		pt = "$space.4",
		pb = "$space.2",
		AgentTile {
			glyph = function(): agents.Glyph
				local a = cur()
				return if a then a.glyph else { kind = "initial", value = "" }
			end,
			tint = function(): string?
				local a = cur()
				return if a then a.tint else nil
			end,
			size = TILE,
		},
		ui.column {
			grow = 1,
			min_w = 0,
			gap = "$zeron.space.hair",
			ui.row { w_full = true, h = 20, items = "center", name_line(id, cur) },
			ui.div {
				id = "forge-agent-pane-subtitle",
				w_full = true,
				FadeText {
					function(): string
						local a = cur()
						if not a then
							return ""
						end
						local says = locale.s("forge.agents.pane.subtitle", {
							autonomy = locale.s(`forge.agents.autonomy.{a.autonomy}`),
							device = device_name(a.device),
						})
						return if a.state == "paused" then locale.s("forge.agents.pane.subtitle_paused", { says = says }) else says
					end,
					w_full = true,
					text_size = "$font.size.xs",
					color = "$text.tertiary",
				},
			},
		},
	}
end

-- ---------------------------------------------------------------------------
-- The Board.

-- A worker chat's title, as it's listed now (a side chat of the
-- coordinator, or a chat of its own); none found, "Worker".
local function worker_title(agent: agents.Agent, chat: string): string
	for _, c in sessions.children(agent.chat) do
		if c.id == chat then
			return c.title
		end
	end
	for _, c in sessions.now:get().chats do
		if c.id == chat then
			return c.title
		end
	end
	return locale.s("forge.agents.pane.board.worker")
end

local function card(id: string, cur: () -> agents.Agent?, column: string, t: agents.Task, row: State<agents.Task>): Node
	local hovered = ui.use_state(false)
	local cancelling = ui.use_state(false)
	local function meta(): string
		local now = row:get()
		local a = cur()
		local parts: { string } = {}
		if now.attempts > 0 then
			table.insert(parts, locale.s("forge.agents.pane.board.attempt", { n = tostring(now.attempts), of = tostring(if a then a.attempts else now.attempts) }))
		end
		-- (Which of the column's two it is.)
		if column == "checking" then
			table.insert(parts, locale.s(`forge.agents.pane.board.status.{if now.status == "review" then "review" else "verifying"}`))
		end
		return table.concat(parts, " · ")
	end
	local function check(): string?
		return row:get().check
	end
	return ui.column {
		id = `forge-agent-task-{t.id}`,
		class = "forge-agent-task",
		w_full = true,
		gap = "$space.1",
		p = "$space.3",
		rounded = "$radius.lg",
		bg = "$zeron.secondary.bg",
		border = 1,
		border_color = "$border",
		on_hover = function(inside: boolean)
			hovered:set(inside)
		end,
		ui.row {
			w_full = true,
			gap = "$space.2",
			items = "start",
			ui.text {
				t.id,
				literal = true,
				shrink = 0,
				pt = "$zeron.space.hair",
				font = "$font.mono",
				text_size = "$font.size.xs",
				color = "$text.tertiary",
			},
			ui.text {
				function(): string
					return row:get().title
				end,
				class = "forge-agent-task-title",
				literal = true,
				grow = 1,
				min_w = 0,
				wrap = true,
				text_size = "$font.size.md",
				color = "$text.primary",
			},
			-- (There for a task still open: seen under the pointer or with
			-- the keyboard on it, always reachable.)
			ui.show(function(): boolean
				return row:get().open
			end, ds.Button {
				locale.t("common.cancel"),
				id = `forge-agent-task-cancel-{t.id}`,
				class = "forge-agent-task-cancel",
				label = locale.t("forge.agents.pane.board.cancel", { id = t.id }),
				size = "xs",
				tone = "ghost",
				shrink = 0,
				opacity = function(): number
					return if hovered:get() or cancelling:get() then 1 else 0
				end,
				focus = { opacity = 1 },
				disabled = function(): boolean
					return cancelling:get()
				end,
				on_click = function()
					if cancelling:peek() then
						return
					end
					cancelling:set(true)
					agents.cancel_task(id, t.id):after(function()
						cancelling:set(false)
					end, function(why: any)
						cancelling:set(false)
						ds.toast.show { title = locale.s("forge.agents.pane.board.cancel_failed"), body = refusal(why), tone = "danger" }
					end)
				end,
			}),
		},
		ui.show(function(): boolean
			return meta() ~= "" or check() ~= nil
		end, ui.row {
			class = "forge-agent-task-meta",
			w_full = true,
			gap = "$space.2",
			items = "center",
			ui.show(function(): boolean
				return meta() ~= ""
			end, ui.text { meta, text_size = "$font.size.xs", color = "$text.secondary" }),
			ui.show(function(): boolean
				return check() ~= nil
			end, ui.row {
				class = "forge-agent-task-check",
				gap = "$zeron.space.hair",
				items = "center",
				color = function(): string
					return if check() == "passed" then "$zeron.tone.success.ink" else "$danger"
				end,
				ui.show(function(): boolean
					return check() == "passed"
				end, ds.Icon { name = "check", size = 12 }, ds.Icon { name = "close", size = 12 }),
				ui.text {
					function(): string
						return locale.s(if check() == "passed" then "forge.agents.pane.board.check_passed" else "forge.agents.pane.board.check_failed")
					end,
					text_size = "$font.size.xs",
				},
			}),
		}),
		ui.show(function(): boolean
			return row:get().chat ~= nil
		end, ui.button {
			id = `forge-agent-task-worker-{t.id}`,
			class = "forge-agent-task-worker",
			label = function(): string
				local a, chat = cur(), row:get().chat
				return locale.s("forge.agents.worker.open", { title = if a and chat then worker_title(a, chat) else "" })
			end,
			w_full = true,
			mt = "$zeron.space.hair",
			px = "$space.2",
			py = "$space.1",
			gap = "$space.2",
			items = "center",
			rounded = "$radius.md",
			bg = "$hover",
			border = 0,
			cursor = "pointer",
			color = "$text.secondary",
			hover = { color = "$text.primary" },
			focus = { outline = 1, outline_offset = 1, outline_color = "$focus.ring" },
			on_click = function()
				local a, chat = cur(), row:peek().chat
				if a and chat then
					lanes.open(a.chat, { kind = "side_chat", id = chat, title = worker_title(a, chat) })
				end
			end,
			ui.show(function(): boolean
				return row:get().live
			end, status.StatusIcon { kind = "working", size = 12 }, ds.Icon { name = "chat-round-line", size = 12 }),
			FadeText {
				function(): string
					local a, chat = cur(), row:get().chat
					return if a and chat then worker_title(a, chat) else ""
				end,
				literal = true,
				grow = 1,
				text_size = "$font.size.sm",
			},
			ui.show(function(): boolean
				return row:get().live
			end, ui.text { locale.t("forge.agents.pane.board.live"), shrink = 0, text_size = "$font.size.xs", color = "$text.tertiary" }),
		}),
	}
end

local function column(id: string, cur: () -> agents.Agent?, c: agents.Column, col: State<agents.Column>): Node
	return ui.column {
		id = `forge-agent-column-{c.column}`,
		class = "forge-agent-column",
		role = "group",
		label = locale.t(`forge.agents.pane.board.column.{c.column}`),
		w_full = true,
		gap = "$space.2",
		ui.row {
			gap = "$space.2",
			items = "center",
			ui.text {
				locale.t(`forge.agents.pane.board.column.{c.column}`),
				text_size = "$font.size.xs",
				weight = "$font.weight.medium",
				color = "$text.secondary",
			},
			ui.text {
				function(): string
					return tostring(#col:get().tasks)
				end,
				class = "forge-agent-column-count",
				text_size = "$font.size.xs",
				color = "$text.tertiary",
				tabular = true,
			},
		},
		ui.each(
			ui.computed(function(): { agents.Task }
				return col:get().tasks
			end),
			function(t: agents.Task, _i: number, row: State<agents.Task>): Node
				return card(id, cur, c.column, t, row)
			end,
			{
				key = function(t: agents.Task): string
					return t.id
				end,
				w_full = true,
				gap = "$space.2",
			}
		),
	}
end

-- What the host says of it, and where that stands: "loading" (not read
-- yet), "away" (never read, its device out of reach), else "read".
local function detail_of(id: string): agents.Detail?
	return agents.detail:get()[id]
end
local function reading_state(id: string): string
	local d = detail_of(id)
	if d and d.read then
		return "read"
	end
	return if d and not d.reachable then "away" else "loading"
end
local function away_line(cur: () -> agents.Agent?): string
	local a = cur()
	return locale.s("forge.agents.pane.unreachable", { device = if a then device_name(a.device) else "" })
end

-- A view that needs the host: the view once it's read (a line over it if
-- the host has gone since), else where the reading stands.
local function from_host(id: string, cur: () -> agents.Agent?, view: Node): Node
	return ui.switch(function(): string
		return reading_state(id)
	end, {
		read = ui.column {
			w_full = true,
			gap = "$space.3",
			ui.show(function(): boolean
				local d = detail_of(id)
				return d ~= nil and not d.reachable
			end, note(function(): string
				return away_line(cur)
			end, "forge-agent-pane-away")),
			view,
		},
		away = note(function(): string
			return away_line(cur)
		end, "forge-agent-pane-away"),
		loading = note(locale.t("common.loading")),
	})
end

local function board(id: string, cur: () -> agents.Agent?): Node
	local columns = ui.computed(function(): { agents.Column }
		local d = detail_of(id)
		return if d then d.board else {}
	end)
	return from_host(
		id,
		cur,
		ui.show(
			function(): boolean
				return #columns:get() > 0
			end,
			ui.each(columns, function(c: agents.Column, _i: number, col: State<agents.Column>): Node
				return column(id, cur, c, col)
			end, {
				key = function(c: agents.Column): string
					return c.column
				end,
				id = "forge-agent-board",
				w_full = true,
				gap = "$space.4",
			}),
			note(locale.t("forge.agents.pane.board.empty"), "forge-agent-board-empty")
		)
	)
end

-- ---------------------------------------------------------------------------
-- Memory.

local function open_memory(id: string, path: string)
	reading:set_key(id, { path = path, state = "loading" })
	agents.memory(id, path):after(function(read: any)
		local now = reading:peek()[id]
		if now and now.path == path then
			reading:set_key(id, { path = path, state = "ready", text = if type(read) == "table" then read.text else "" })
		end
	end, function(why: any)
		local now = reading:peek()[id]
		if now and now.path == path then
			reading:set_key(id, { path = path, state = "error", error = refusal(why) or "" })
		end
	end)
end

local function memory(id: string, cur: () -> agents.Agent?): Node
	local function file(): Memory?
		return reading:get()[id]
	end
	local paths = ui.computed(function(): { string }
		local d = detail_of(id)
		return if d then d.memory else {}
	end)
	local list = ui.show(
		function(): boolean
			return #paths:get() > 0
		end,
		ui.each(paths, function(path: string): Node
			return ds.Surface {
				id = `forge-agent-memory-{path}`,
				class = "forge-agent-memory-file",
				depth = "flat",
				role = "button",
				label = path,
				w_full = true,
				h = 28,
				shrink = 0,
				border = 0,
				rounded = "$radius.md",
				on_click = function()
					open_memory(id, path)
				end,
				ui.row {
					w_full = true,
					h_full = true,
					px = "$space.2",
					gap = "$space.2",
					items = "center",
					color = "$text.secondary",
					ds.Icon { name = "document", size = 14 },
					FadeText { path, literal = true, grow = 1, text_size = "$font.size.md", color = "$text.primary" },
				},
			}
		end, {
			key = function(path: string): string
				return path
			end,
			id = "forge-agent-memory",
			w_full = true,
			gap = "$zeron.list.gap",
		}),
		note(locale.t("forge.agents.pane.memory.empty"), "forge-agent-memory-empty")
	)
	local opened = ui.column {
		id = "forge-agent-memory-file",
		w_full = true,
		gap = "$space.3",
		ui.row {
			w_full = true,
			gap = "$space.2",
			items = "center",
			ds.IconButton {
				id = "forge-agent-memory-back",
				icon = "alt-arrow-left",
				label = locale.t("common.back"),
				size = "sm",
				tone = "quiet",
				on_click = function()
					reading:set_key(id, nil)
				end,
			},
			FadeText {
				function(): string
					local f = file()
					return if f then f.path else ""
				end,
				literal = true,
				grow = 1,
				font = "$font.mono",
				text_size = "$font.size.sm",
				color = "$text.secondary",
			},
		},
		ui.switch(function(): string
			local f = file()
			if not f or f.state == "loading" then
				return "loading"
			elseif f.state == "error" then
				return "error"
			end
			return if (f.text or "") == "" then "empty" else "text"
		end, {
			loading = note(locale.t("common.loading")),
			error = note(function(): string
				local f = file()
				return locale.s("forge.agents.pane.memory.failed", { why = (if f then f.error else nil) or "" })
			end, "forge-agent-memory-error"),
			empty = note(locale.t("forge.agents.pane.memory.blank")),
			text = ui.column {
				id = "forge-agent-memory-text",
				w_full = true,
				selectable = true,
				Markdown {
					text = function(): string
						local f = file()
						return if f then f.text or "" else ""
					end,
				},
			},
		}),
	}
	return from_host(
		id,
		cur,
		ui.show(function(): boolean
			return file() ~= nil
		end, opened, list)
	)
end

-- ---------------------------------------------------------------------------
-- Settings.

-- A setting: what it's called, over it.
local function setting(label: string, ...: Node): Node
	return ui.column {
		w_full = true,
		gap = "$space.2",
		ui.text { locale.t(label), text_size = "$font.size.sm", weight = "$font.weight.medium", color = "$text.secondary" },
		...,
	}
end

-- A limit: its stepper, following the registry and saying a change.
local function limit(id: string, label: string, read: () -> number, max: () -> number, key: "width" | "attempts", html_id: string): Node
	local value = ui.use_state(read())
	ui.effect(function()
		local now = read()
		if value:peek() ~= now then
			value:set(now)
		end
	end)
	return ui.row {
		id = html_id,
		w_full = true,
		items = "center",
		gap = "$space.3",
		ui.text { locale.t(label), grow = 1, min_w = 0, text_size = "$font.size.md", color = "$text.primary" },
		ds.NumberStepper {
			value = value,
			min = 1,
			max = max(),
			step = 1,
			name = locale.t(label),
			size = "sm",
			w = 112,
			on_change = function(v: number)
				local next = agents.step_limit(v, 0, max())
				if next ~= read() then
					change(id, { [key] = next } :: any, function()
						value:set(read())
					end)
				end
			end,
		},
	}
end

local function settings(id: string, cur: () -> agents.Agent?, archive: State<boolean>): Node
	-- (Segmented writes the state: a pick is what differs from the registry
	-- as last seen, and is sent; the registry's own changes are followed.)
	local first = agents.by_id(id)
	local seen = if first then first.autonomy else "pragmatic"
	local autonomy = ui.use_state(seen)
	ui.effect(function()
		local a = cur()
		if a and a.autonomy ~= seen then
			seen = a.autonomy
			autonomy:set(seen)
		end
	end)
	ui.effect(function()
		local picked = autonomy:get()
		if picked ~= seen then
			local before = seen
			seen = picked
			change(id, { autonomy = picked }, function()
				seen = before
				autonomy:set(before)
			end)
		end
	end)
	local options: { any } = {}
	for _, a in agents.AUTONOMY do
		table.insert(options, { value = a, label = locale.t(`forge.agents.autonomy.{a}`) })
	end
	return ui.column {
		id = "forge-agent-settings",
		w_full = true,
		gap = "$space.5",
		setting(
			"forge.agents.new.name",
			ui.row {
				w_full = true,
				items = "center",
				gap = "$space.3",
				ui.text {
					function(): string
						local a = cur()
						return if a then a.name else ""
					end,
					literal = true,
					grow = 1,
					min_w = 0,
					truncate = true,
					text_size = "$font.size.md",
					color = "$text.primary",
				},
				ds.Button {
					locale.t("common.rename"),
					id = "forge-agent-settings-rename",
					size = "sm",
					tone = "secondary",
					on_click = function()
						renaming:set(id)
					end,
				},
			}
		),
		setting(
			"forge.agents.look.title",
			AgentPicker {
				id = "forge-agent-settings-picker",
				icons = function(): { string }
					return agents.look:get().icons
				end,
				tints = function(): { agents.Tint }
					return agents.look:get().tints
				end,
				icon = function(): string?
					local a = cur()
					return if a then a.icon else nil
				end,
				tint = function(): string?
					local a = cur()
					return if a then a.tint_key else nil
				end,
				initial = function(): string
					local a = cur()
					return agents.glyph_of(nil, if a then a.name else "").value
				end,
				on_icon = function(v: string?)
					change(id, if v then { icon = v } else { clear_icon = true })
				end,
				on_tint = function(v: string?)
					change(id, if v then { tint = v } else { clear_tint = true })
				end,
			}
		),
		setting(
			"forge.agents.new.autonomy",
			ds.Segmented {
				value = autonomy,
				label = locale.t("forge.agents.new.autonomy"),
				id = "forge-agent-settings-autonomy",
				fill = true,
				options = options,
			},
			note(function(): string
				return locale.s(`forge.agents.autonomy.hint.{autonomy:get()}`)
			end, "forge-agent-settings-autonomy-hint")
		),
		setting(
			"forge.agents.pane.settings.limits",
			limit(id, "forge.agents.pane.settings.width", function(): number
				local a = cur()
				return if a then a.width else 1
			end, function(): number
				return agents.look:get().max_width
			end, "width", "forge-agent-settings-width"),
			limit(id, "forge.agents.pane.settings.attempts", function(): number
				local a = cur()
				return if a then a.attempts else 1
			end, function(): number
				return agents.look:get().max_attempts
			end, "attempts", "forge-agent-settings-attempts")
		),
		setting(
			"forge.agents.pane.settings.state",
			ui.row {
				w_full = true,
				items = "center",
				gap = "$space.2",
				ds.Button {
					function(): string
						local a = cur()
						return locale.s(if a and a.state == "paused" then "forge.agents.pane.settings.resume" else "forge.agents.pane.settings.pause")
					end,
					id = "forge-agent-settings-pause",
					size = "sm",
					tone = "secondary",
					on_click = function()
						local a = agents.by_id(id)
						if a then
							change(id, { state = if a.state == "paused" then "active" else "paused" })
						end
					end,
				},
				ds.Button {
					locale.t("forge.agents.pane.settings.archive"),
					id = "forge-agent-settings-archive",
					size = "sm",
					tone = "ghost",
					on_click = function()
						archive:set(true)
					end,
				},
			},
			ui.show(function(): boolean
				local a = cur()
				return a ~= nil and a.home ~= nil and a.home ~= ""
			end, ui.text {
				function(): string
					local a = cur()
					return locale.s("forge.agents.pane.settings.home", { home = (if a then a.home else nil) or "" })
				end,
				id = "forge-agent-settings-home",
				literal = true,
				selectable = true,
				wrap = true,
				w_full = true,
				text_size = "$font.size.xs",
				color = "$text.tertiary",
			})
		),
	}
end

-- Archive, asked first.
local function archive_dialog(id: string, open: State<boolean>): Node
	return ds.Dialog {
		open = open,
		title = locale.t("forge.agents.pane.settings.archive_title") :: any,
		body = locale.t("forge.agents.pane.settings.archive_body") :: any,
		tone = "danger",
		confirm = {
			label = locale.t("common.archive") :: any,
			on_click = function()
				change(id, { state = "archived" })
			end,
		},
	}
end

-- ---------------------------------------------------------------------------
-- The pane.

local VIEWS = { "board", "memory", "settings" }

local Pane = ui.component(function(props: { agent: string }): Node
	local id = props.agent
	local function cur(): agents.Agent?
		return agents.by_id(id)
	end
	-- Its host followed while the pane shows.
	agents.follow(id)
	ui.on_cleanup(function()
		agents.unfollow(id)
		if renaming:peek() == id then
			renaming:set(nil)
		end
	end)
	local view = ui.use_state(views:peek()[id] or "board")
	ui.effect(function()
		local v = view:get()
		if views:peek()[id] ~= v then
			views:set_key(id, v)
		end
	end)
	ui.effect(function()
		local v = views:get()[id]
		if v and view:peek() ~= v then
			view:set(v)
		end
	end)
	local archive = ui.use_state(false)
	local options: { any } = {}
	for _, v in VIEWS do
		table.insert(options, { value = v, label = locale.t(`forge.agents.pane.view.{v}`) })
	end
	return ui.show(
		function(): boolean
			return cur() ~= nil
		end,
		ui.column {
			id = "forge-agent-pane",
			class = "forge-agent-pane",
			grow = 1,
			w_full = true,
			min_h = 0,
			head(id, cur),
			ui.div {
				w_full = true,
				shrink = 0,
				px = "$space.2",
				ds.Tabs { value = view, options = options, size = "sm", label = locale.t("forge.agents.pane.views") },
			},
			ui.scroll {
				id = "forge-agent-pane-body",
				w_full = true,
				grow = 1,
				min_h = 0,
				overscroll = "contain",
				ui.column {
					w_full = true,
					p = "$space.4",
					ui.switch(function(): string
						return view:get()
					end, {
						board = board(id, cur),
						memory = memory(id, cur),
						settings = function(): Node
							return settings(id, cur, archive)
						end,
					}),
				},
			},
			archive_dialog(id, archive),
		},
		ds.EmptyState {
			icon = "bot",
			size = "sm",
			fill = true,
			title = locale.t("forge.agents.pane.gone") :: any,
		}
	)
end)

function M.tab(tab: any): Node?
	local id = M.agent_of(tab)
	if not id then
		return nil
	end
	return Pane { agent = id }
end

return M
