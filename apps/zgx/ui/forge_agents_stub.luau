-- Forge: Zeron Agents' host calls (@account/forge_agents), answered here as
-- the host would (no engine in a test host): the registry, an Agent's
-- prompts, an answer, a refresh, a rename; a new Agent, its settings, its
-- Board and memory files, and what a coordinator may run on. A fixture
-- requires it (shell_fixture for the sidebar, the title bar, the New Agent
-- sheet and the Agent pane; chat_fixture for a reply's blocks); the tests
-- drive it (tests/forge_agent*.test.luau).
--
-- What was asked, in order, is `forge_agents_stub_calls` (a state: "name" or
-- "name:detail" each). `ui.command`s change the data as the engine would on
-- its own:
--   forge_agents_stub.registry      two Agents: Ada (an icon on a tint,
--                                   coordinating "ada-chat") and Bo (an
--                                   emoji, paused, coordinating "bo-chat")
--   forge_agents_stub.asks          Ada has a prompt open ("Which branch?")
--   forge_agents_stub.asked_again   a newer prompt replaced it
--   forge_agents_stub.replied       the user wrote in the chat instead
--   forge_agents_stub.unreachable   Ada's host can't be asked
--   forge_agents_stub.refuse_next   the next change is refused ("refused")
--   forge_agents_stub.empty         the registry read, no Agent in it
--   forge_agents_stub.ledger        Ada has tasks on her Board (one in each
--                                   column but Cancelled) and memory files
--   forge_agents_stub.host_lost     Ada's host, read before, has gone
--   forge_agents_stub.no_harness    no device has a harness to offer
--   forge_agents_stub.harness_error the harnesses can't be listed
--
-- A new Agent's form, as it was sent last, is `forge_agents_stub_form`.
-- The harnesses offered: this Mac's are Claude Code (models Opus and
-- Sonnet, Sonnet its default) and Codex (GPT-5); the devbox's is OpenCode
-- (no model list: its default).
--   forge_agents_stub.ask_in_chat   the open chat is Ada's coordinator, its
--                                   reply an `ask_human` card and the lines
--                                   of what it started (chat_fixture)
--   forge_agents_stub.ask_returns   that call returns: the prompt's id
--   forge_agents_stub.ask_orphan    the same reply in a chat no Agent has
--   forge_agents_stub.coordinates   Ada's coordinator is the listed chat
--                                   "s2" (what chat_fixture's
--                                   `messages_from_chats` come from)
--
-- `M.shell(model, publish)`: with shell_fixture's model, the registry's
-- coordinator chats (and a worker under Ada's) join its sessions.

local agents = require("@account/forge_agents")

local M = {}

local calls = ui.state("forge_agents_stub_calls", {} :: { string })
local refuse = ui.state("forge_agents_stub_refuse", false)
local function note(what: string)
	calls:push(what)
end

-- A promise already settled, as the host's settle: `:after` at once.
local function settled(ok: boolean, value: any): any
	return {
		after = function(_self: any, good: ((any) -> ())?, bad: ((any) -> ())?)
			if ok then
				if good then
					good(value)
				end
			elseif bad then
				bad(value)
			end
		end,
	}
end
local function refused(): boolean
	if refuse:peek() then
		refuse:set(false)
		return true
	end
	return false
end

local NOW = os.time()
local registry: { any } = {}
local inboxes: { [string]: any } = {}
-- What each Agent's host says beside its prompts: { read, reachable, tasks,
-- memory, files = { [path] = text } }.
local details: { [string]: any } = {}
local following: { [string]: number } = {}
-- What the pickers offer (the host's `forge.agents.look`: a few of each).
local LOOK = {
	icons = { "bot", "code", "bug", "rocket", "bolt" },
	tints = {
		{ key = "red", label = "Red", color = "#ff5a52" },
		{ key = "green", label = "Green", color = "#34c759" },
		{ key = "blue", label = "Blue", color = "#4f8cff" },
	},
	max_width = 16,
	max_attempts = 10,
	max_name = 60,
}
agents.look:set(LOOK :: any)
local form = ui.state("forge_agents_stub_form", nil :: any)
-- How the harnesses answer: "list", "none" or "error".
local harness_mode = "list"

local function publish_agents()
	local out = {}
	for _, a in registry do
		table.insert(out, table.clone(a))
	end
	agents.now:set({ ready = true, here = "mac", agents = out } :: any)
end
-- The Board a ledger makes (src/forge_agents/manage.rs `board_value`).
local COLUMNS = { "running", "checking", "pending", "blocked", "done", "cancelled" }
local function column_of(status: string): string
	return if status == "verifying" or status == "review" then "checking" else status
end
local function board_of(tasks: { any }): { any }
	local out = {}
	for _, column in COLUMNS do
		local cards = {}
		for _, t in tasks do
			if column_of(t.status) == column then
				local card = table.clone(t)
				card.open = t.status ~= "done" and t.status ~= "cancelled"
				table.insert(cards, card)
			end
		end
		if #cards > 0 then
			table.insert(out, { column = column, tasks = cards })
		end
	end
	return out
end
local function publish_detail()
	local out = {}
	for id, n in following do
		if n > 0 then
			local d = details[id] or { read = true, reachable = true, tasks = {}, memory = {} }
			out[id] = { read = d.read, reachable = d.reachable, board = board_of(d.tasks or {}), memory = table.clone(d.memory or {}) }
		end
	end
	agents.detail:set(out :: any)
end
-- (Only what's followed, as the host: a card unseen costs nothing.)
local function publish_inbox()
	local out = {}
	for id, n in following do
		if n > 0 then
			local box = inboxes[id] or { read = true, reachable = true, items = {} }
			local items = {}
			for _, p in box.items do
				table.insert(items, table.clone(p))
			end
			out[id] = { read = box.read, reachable = box.reachable, items = items }
		end
	end
	agents.inbox:set(out :: any)
	publish_detail()
end
local function agent_of(id: string): any
	for _, a in registry do
		if a.id == id then
			return a
		end
	end
	return nil
end
local function open_questions()
	for _, a in registry do
		local n = 0
		for _, p in (inboxes[a.id] or { items = {} }).items do
			if p.state == "open" then
				n += 1
			end
		end
		a.open_questions = n
	end
end

-- A fixture's sessions, told of a chat the stub made or renamed
-- (`M.shell`).
local on_chat: ((kind: string, a: any, extra: any?) -> ())? = nil

local stub = agents :: any
stub.follow = function(id: string)
	note(`follow:{id}`)
	following[id] = (following[id] or 0) + 1
	publish_inbox()
end
stub.unfollow = function(id: string)
	note(`unfollow:{id}`)
	following[id] = math.max(0, (following[id] or 0) - 1)
	publish_inbox()
end
stub.answer = function(agent: string, item: string, answer: string): any
	note(`answer:{agent}:{item}:{answer}`)
	if refused() then
		return settled(false, "refused")
	end
	for _, p in (inboxes[agent] or { items = {} }).items do
		if p.id == item and p.state == "open" then
			p.state, p.answer = "answered", answer
			open_questions()
			publish_agents()
			publish_inbox()
			return settled(true, table.clone(p))
		end
	end
	return settled(false, "That question is no longer open.")
end
stub.refresh = function(id: string): any
	note(`refresh:{id}`)
	local a = agent_of(id)
	if refused() or not a then
		return settled(false, "refused")
	end
	local before = a.chat
	a.chat = `{before}-2`
	if on_chat then
		on_chat("refreshed", a, before)
	end
	publish_agents()
	return settled(true, { chat = a.chat })
end
stub.rename = function(id: string, name: string): any
	note(`rename:{id}:{name}`)
	local a = agent_of(id)
	if refused() or not a then
		return settled(false, "refused")
	end
	a.name = name
	if on_chat then
		on_chat("renamed", a)
	end
	publish_agents()
	return settled(true, nil)
end
local function apply_order(ids: { string })
	local by_id: { [string]: any } = {}
	for _, a in registry do
		by_id[a.id] = a
	end
	local out = {}
	local seen: { [string]: boolean } = {}
	for _, id in ids do
		local a = by_id[id]
		if a ~= nil and not seen[id] then
			seen[id] = true
			table.insert(out, a)
		end
	end
	for _, a in registry do
		if not seen[a.id] then
			seen[a.id] = true
			table.insert(out, a)
		end
	end
	registry = out
end
stub.reorder = function(ids: { string }): any
	note(`reorder:{table.concat(ids, ",")}`)
	if refused() then
		return settled(false, "refused")
	end
	apply_order(ids)
	publish_agents()
	return settled(true, nil)
end

-- A new Agent, on the form's host: its coordinator chat joins the sessions.
stub.create = function(sent: any): any
	note(`create:{sent.name}`)
	form:set(table.clone(sent))
	if refused() then
		return settled(false, "refused")
	end
	local name = string.match(sent.name, "^%s*(.-)%s*$") or ""
	local id = string.lower(string.gsub(name, "%W", "-"))
	local tint: string? = nil
	for _, t in LOOK.tints do
		if t.key == sent.tint then
			tint = t.color
		end
	end
	local a = {
		id = id,
		name = name,
		chat = `{id}-chat`,
		device = sent.device or "mac",
		remote = (sent.device or "mac") ~= "mac",
		state = "active",
		open_questions = 0,
		created = NOW,
		glyph = agents.glyph_of(sent.icon, name),
		tint = tint,
		autonomy = sent.autonomy,
		width = 3,
		attempts = 3,
		home = `/Users/ada/.zeron/agents/{id}`,
		icon = sent.icon,
		tint_key = sent.tint,
		projects = table.clone(sent.projects or {}),
	}
	table.insert(registry, a)
	if on_chat then
		on_chat("listed", a)
	end
	publish_agents()
	return settled(true, { chat = a.chat })
end
-- Its look, autonomy, limits or state, as the registry would have it after.
stub.update = function(id: string, change: any): any
	local said = {}
	for k, v in change do
		table.insert(said, `{k}={tostring(v)}`)
	end
	table.sort(said)
	note(`update:{id}:{table.concat(said, ",")}`)
	local a = agent_of(id)
	if refused() or not a then
		return settled(false, "refused")
	end
	if change.icon then
		a.icon = change.icon
		a.glyph = if table.find(LOOK.icons, change.icon) then { kind = "icon", value = change.icon } else { kind = "text", value = change.icon }
	end
	if change.clear_icon then
		a.icon = nil
		a.glyph = agents.glyph_of(nil, a.name)
	end
	if change.tint then
		a.tint_key = change.tint
		for _, t in LOOK.tints do
			if t.key == change.tint then
				a.tint = t.color
			end
		end
	end
	if change.clear_tint then
		a.tint_key, a.tint = nil, nil
	end
	a.autonomy = change.autonomy or a.autonomy
	a.width = change.width or a.width
	a.attempts = change.attempts or a.attempts
	if change.state == "archived" then
		-- (Archived ones are left out of the registry's list.)
		table.remove(registry, table.find(registry, a) :: number)
		if on_chat then
			on_chat("archived", a)
		end
	elseif change.state then
		a.state = change.state
	end
	publish_agents()
	return settled(true, nil)
end
stub.cancel_task = function(id: string, task: string): any
	note(`cancel_task:{id}:{task}`)
	if refused() then
		return settled(false, "refused")
	end
	for _, t in (details[id] or { tasks = {} }).tasks do
		if t.id == task then
			t.status, t.live = "cancelled", false
			publish_detail()
			return settled(true, nil)
		end
	end
	return settled(false, "No such task.")
end
stub.memory = function(id: string, path: string): any
	note(`memory:{id}:{path}`)
	local text = ((details[id] or {}).files or {})[path]
	if refused() or text == nil then
		return settled(false, "refused")
	end
	return settled(true, { path = path, text = text })
end
stub.harnesses = function(device: string?): any
	note(`harnesses:{device or ""}`)
	if harness_mode == "error" then
		return settled(false, "offline")
	elseif harness_mode == "none" then
		return settled(true, {})
	elseif device == "box" then
		return settled(true, { { id = "opencode", label = "OpenCode" } })
	end
	return settled(true, { { id = "claude", label = "Claude Code" }, { id = "codex", label = "Codex" } })
end
stub.models = function(device: string?, harness: string): any
	note(`models:{device or ""}:{harness}`)
	if harness == "claude" then
		return settled(true, {
			{ id = "opus", label = "Opus", default = false, reasoning = "high" },
			{ id = "sonnet", label = "Sonnet", default = true, reasoning = "medium" },
		})
	elseif harness == "codex" then
		return settled(true, { { id = "gpt-5", label = "GPT-5", default = true, reasoning = "high" } })
	end
	return settled(true, {})
end

local function list_agents()
	registry = {
		{
			id = "ada",
			name = "Ada",
			chat = "ada-chat",
			device = "mac",
			remote = false,
			state = "active",
			open_questions = 0,
			created = NOW - 7200,
			glyph = { kind = "icon", value = "rocket" },
			tint = "#4f8cff",
			autonomy = "pragmatic",
			width = 3,
			attempts = 3,
			home = "/Users/ada/.zeron/agents/ada",
			icon = "rocket",
			tint_key = "blue",
			projects = { "atlas" },
		},
		{
			id = "bo",
			name = "Bo",
			chat = "bo-chat",
			device = "mac",
			remote = false,
			state = "paused",
			open_questions = 0,
			created = NOW - 3600,
			glyph = { kind = "text", value = "🦊" },
			autonomy = "cautious",
			width = 2,
			attempts = 2,
			icon = "🦊",
			projects = {},
		},
	}
	inboxes = {}
	details = {}
	if on_chat then
		for _, a in registry do
			on_chat("listed", a)
		end
	end
	publish_agents()
	publish_inbox()
end
local function ada_asks()
	inboxes.ada = {
		read = true,
		reachable = true,
		items = { { id = "q1", question = "Which branch?", created = 1000, state = "open" } },
	}
	open_questions()
	publish_agents()
	publish_inbox()
end
ui.command { id = "forge_agents_stub.registry", title = "Forge: two Agents in the registry", run = list_agents }
ui.command { id = "forge_agents_stub.asks", title = "Forge: Ada asks a question", run = ada_asks }
ui.command {
	id = "forge_agents_stub.asked_again",
	title = "Forge: a newer question replaces Ada's",
	run = function()
		local box = inboxes.ada
		if box then
			for _, p in box.items do
				if p.state == "open" then
					p.state, p.why = "closed", "question"
				end
			end
			table.insert(box.items, { id = "q2", question = "And which remote?", created = 2000, state = "open" })
		end
		open_questions()
		publish_agents()
		publish_inbox()
	end,
}
ui.command {
	id = "forge_agents_stub.replied",
	title = "Forge: the user replied in the chat instead",
	run = function()
		for _, p in (inboxes.ada or { items = {} }).items do
			if p.state == "open" then
				p.state, p.why = "closed", "message"
			end
		end
		open_questions()
		publish_agents()
		publish_inbox()
	end,
}
ui.command {
	id = "forge_agents_stub.unreachable",
	title = "Forge: Ada's host can't be asked",
	run = function()
		inboxes.ada = { read = false, reachable = false, items = {} }
		details.ada = { read = false, reachable = false, tasks = {}, memory = {} }
		publish_inbox()
	end,
}
ui.command {
	id = "forge_agents_stub.empty",
	title = "Forge: the registry read, no Agent in it",
	run = function()
		registry, inboxes, details = {}, {}, {}
		publish_agents()
		publish_inbox()
	end,
}
ui.command {
	id = "forge_agents_stub.ledger",
	title = "Forge: Ada has tasks on her Board, and memory files",
	run = function()
		details.ada = {
			read = true,
			reachable = true,
			tasks = {
				{ id = "t-1", title = "Read the old code", status = "done", attempts = 1, check = "passed", chat = "ada-w3", live = false },
				{ id = "t-2", title = "Port the tests", status = "running", attempts = 2, chat = "ada-w2", live = true },
				{ id = "t-3", title = "Write the docs", status = "pending", attempts = 0, live = false },
				{ id = "t-4", title = "Wire the panel", status = "review", attempts = 1, check = "passed", chat = "ada-w1", live = false },
				{ id = "t-5", title = "Fix the flake", status = "blocked", attempts = 3, check = "failed", chat = "ada-w9", live = false },
				{ id = "t-6", title = "Run the checks", status = "verifying", attempts = 1, live = false },
			},
			memory = { "MEMORY.md", "topics/ports.md", "blank.md", "gone.md" },
			files = {
				["MEMORY.md"] = "# Ada's memory\n\nThe port goes group by group.",
				["topics/ports.md"] = "Group 8 is the Agents' management.",
				["blank.md"] = "",
			},
		}
		publish_detail()
	end,
}
ui.command {
	id = "forge_agents_stub.host_lost",
	title = "Forge: Ada's host, read before, has gone",
	run = function()
		local d = details.ada or { read = true, tasks = {}, memory = {} }
		d.reachable = false
		details.ada = d
		publish_detail()
	end,
}
ui.command {
	id = "forge_agents_stub.no_harness",
	title = "Forge: no device has a harness to offer",
	run = function()
		harness_mode = "none"
	end,
}
ui.command {
	id = "forge_agents_stub.harness_error",
	title = "Forge: the harnesses can't be listed",
	run = function()
		harness_mode = "error"
	end,
}
ui.command {
	id = "forge_agents_stub.refuse_next",
	title = "Forge: the next change is refused",
	run = function()
		refuse:set(true)
	end,
}
ui.command {
	id = "forge_agents_stub.remote_reorder",
	title = "Forge: a remote device reorders the registry",
	run = function()
		local rev = {}
		for i = #registry, 1, -1 do
			table.insert(rev, registry[i].id)
		end
		apply_order(rev)
		publish_agents()
	end,
}

-- A coordinator's reply, as the host gives it (src/forge_agents.rs): what it
-- started, then what it asks.
local function reply(pending: boolean): any
	return {
		id = "forge-reply",
		role = "assistant",
		model = "Opus",
		text = "",
		blocks = {
			{ id = "p1", kind = "text", text = "I've split the work." },
			{
				id = "st1",
				kind = "forge_started",
				pending = false,
				failed = false,
				chats = { { chat = "s2", label = "Old label", worker = true }, { chat = "gone", label = "Draft the notes", worker = false } },
			},
			{ id = "st2", kind = "forge_started", pending = false, failed = true, chats = { { chat = "", label = "Run the benchmarks", worker = true } } },
			{
				id = "ask1",
				kind = "forge_ask",
				question = "Which branch?",
				options = { "main", "release" },
				item = if pending then nil else "q1",
				pending = pending,
			},
		},
	}
end
local function in_chat(coordinated: boolean)
	local store = require("@app/screens/chat/store")
	local route = require("@app/screens/shell/route")
	local here = route.chat:peek().session
	list_agents()
	if coordinated and here then
		agent_of("ada").chat = here
		publish_agents()
	end
	ada_asks()
	store.messages:push(reply(coordinated))
end
ui.command {
	id = "forge_agents_stub.ask_in_chat",
	title = "Forge: the open chat's Agent asks, its call still running",
	run = function()
		in_chat(true)
	end,
}
ui.command {
	id = "forge_agents_stub.ask_returns",
	title = "Forge: the ask's call returns",
	run = function()
		local store = require("@app/screens/chat/store")
		local all = store.messages:peek()
		local out = {}
		for _, m in all do
			table.insert(out, if m.id == "forge-reply" then reply(false) else m)
		end
		store.messages:set(out)
	end,
}
ui.command {
	id = "forge_agents_stub.ask_orphan",
	title = "Forge: an ask in a chat no Agent has",
	run = function()
		in_chat(false)
	end,
}
ui.command {
	id = "forge_agents_stub.coordinates",
	title = "Forge: Ada coordinates the chat s2",
	run = function()
		list_agents()
		agent_of("ada").chat = "s2"
		publish_agents()
	end,
}

-- shell_fixture's sessions: each Agent's coordinator chat among them, a
-- worker at work under Ada's (and one done, which isn't shown), renamed and
-- replaced as the engine would.
function M.shell(model: any, publish: () -> ())
	on_chat = function(kind: string, a: any, extra: any?)
		if kind == "listed" then
			table.insert(model.chats, { id = a.chat, title = a.name, device = a.device, updated = NOW - 120, created = a.created, agent = "claude" })
			if a.id == "ada" then
				model.children = model.children or {}
				model.children[a.chat] = {
					{ id = "ada-w2", title = "Port the tests", status = "working", updated = NOW - 30, created = NOW - 200, agent = "claude" },
					{ id = "ada-w1", title = "Read the old code", status = "working", updated = NOW - 60, created = NOW - 400, agent = "claude" },
					{ id = "ada-w3", title = "Finished already", status = "done", updated = NOW - 90, created = NOW - 500, agent = "claude" },
					{ id = "voice-orchestrator-1", title = "A call", status = "working", updated = NOW - 10, created = NOW - 100, agent = "claude" },
				}
			end
		elseif kind == "renamed" then
			for _, c in model.chats do
				if c.id == a.chat then
					c.title = a.name
				end
			end
		elseif kind == "archived" then
			local kept = {}
			for _, c in model.chats do
				table.insert(if c.id == a.chat then model.archived else kept, c)
			end
			model.chats = kept
		elseif kind == "refreshed" then
			local kept = {}
			for _, c in model.chats do
				if c.id == extra then
					table.insert(model.archived, c)
				else
					table.insert(kept, c)
				end
			end
			model.chats = kept
			table.insert(model.chats, { id = a.chat, title = a.name, device = "mac", updated = NOW, created = NOW, agent = "claude" })
		end
		publish()
	end
end

return M
