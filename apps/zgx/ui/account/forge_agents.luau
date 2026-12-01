-- Forge: Zeron Agents, as the host keeps them (src/forge_agents.rs). An
-- Agent is a long-lived coordinator chat with workers under it
-- (docs/agents.md). The sidebar's Agents section, the `ask_human` card,
-- the title bar's Refresh, the New Agent sheet and the Agent pane read this.
--
--   agents.now:get()       { ready, agents }: the registry, oldest first,
--                          archived ones left out
--   agents.for_chat(id)    the Agent a chat coordinates now (tracked), or nil
--   agents.status(agent)   what its row says (tracked): { kind, workers }
--   agents.workers(agent)  its side chats working now, oldest first (tracked)
--   agents.inbox:get()     { [agent] = { read, reachable, items } }: the
--                          prompts of each Agent followed
--   agents.card(agent, item, question, pending)  an `ask_human` card's
--                          state from that inbox (tracked)
--   agents.follow(id), agents.unfollow(id)  while a card of it shows
--   agents.answer(id, item, answer)  a promise; refused in the host's words
--   agents.refresh(id)     a new coordinator chat: a promise of { chat }
--   agents.rename(id, name)  the Agent and its chat: a promise; refused
--                          "empty", "long", "invalid" or in the host's words
--   agents.by_id(id)       the Agent with that id (tracked), or nil
--   agents.detail:get()    { [agent] = { read, reachable, board, memory } }:
--                          the Board and memory files of each Agent followed
--   agents.look:get()      what the icon and colour picker offers, and the
--                          limits' bounds: { icons, tints, max_width,
--                          max_attempts, max_name }
--   agents.create(form)    a new Agent on the form's host: a promise of
--                          { chat }; refused "empty", "long", "invalid" (its
--                          name), "harness", or in the host's words
--   agents.update(id, change)  its look, autonomy, limits or state: a
--                          promise ({ icon?, tint?, clear_icon?, clear_tint?,
--                          autonomy?, width?, attempts?, state? })
--   agents.cancel_task(id, task)  a task of its Board, cancelled: a promise
--   agents.memory(id, path)  a memory file: a promise of { path, text }
--   agents.harnesses(device?)  what a coordinator there may run on: a
--                          promise of { { id, label } }
--   agents.models(device?, harness)  that harness's models: a promise of
--                          { { id, label, default, reasoning? } }
--
-- The form's rules, as the old desktop held them (crates/ui agents.rs; here
-- in account/forge_agent_rules):
--   agents.project_selectable(projects, picked, candidate)
--   agents.toggle_project(projects, picked, id)  the picked ids after
--   agents.draft_host(projects, picked, here)  the device it would live on
--   agents.draft_problem(name, harness)  "empty", "long", "harness" or nil
--   agents.step_limit(value, by, max)  a limit's next value, in 1..max
--   agents.glyph_of(icon, name)  what a tile not made yet would show
--
-- An Agent: { id, name, chat, device, remote, state ("active" | "paused"),
-- open_questions, created, glyph = { kind, value }, tint?, autonomy, width,
-- attempts, home?, icon?, tint_key?, projects }: `chat` its coordinator
-- chat, `glyph` what its tile shows ("icon", a name in assets/agent-icons;
-- "text", an emoji; "initial") and `tint` the tile's colour, none for the
-- neutral one (ds/agent_tile). Its settings: `autonomy` ("cautious",
-- "pragmatic", "autonomous"), `width` workers at once and `attempts` per
-- task, its `home` folder on its host, the `icon` and `tint_key` chosen
-- (what the picker marks) and the `projects` in its scope.

local sessions = require("@account/sessions")
local rules = require("@account/forge_agent_rules")

local M = {}

export type Glyph = rules.Glyph
export type Agent = {
	id: string,
	name: string,
	chat: string,
	device: string,
	remote: boolean,
	state: string,
	open_questions: number,
	created: number,
	glyph: Glyph,
	tint: string?,
	autonomy: string,
	width: number,
	attempts: number,
	home: string?,
	icon: string?,
	tint_key: string?,
	projects: { string },
}
export type Now = { ready: boolean, here: string?, agents: { Agent } }
-- A task's card on the Board: `status` as the ledger has it, how many
-- `attempts` it has had, its newest `check` ("passed" | "failed"), the
-- worker `chat` it links to (`live` while that one still runs), and whether
-- it's `open` (can still be cancelled).
export type Task = { id: string, title: string, status: string, attempts: number, check: string?, chat: string?, live: boolean, open: boolean }
-- A column of it: "running", "checking", "pending", "blocked", "done" or
-- "cancelled"; only the ones with a task, in that order.
export type Column = { column: string, tasks: { Task } }
export type Detail = { read: boolean, reachable: boolean, board: { Column }, memory: { string } }
export type Tint = { key: string, label: string, color: string }
export type Look = { icons: { string }, tints: { Tint }, max_width: number, max_attempts: number, max_name: number }
export type Harness = { id: string, label: string }
export type Model = { id: string, label: string, default: boolean, reasoning: string? }
-- The New Agent sheet's form, as the host reads it (`manage::create_params`).
export type Form = {
	name: string,
	icon: string?,
	tint: string?,
	projects: { string },
	device: string?,
	harness: string?,
	model: string?,
	reasoning: string?,
	autonomy: string,
	directive: string?,
}
-- What the Agent pane's Settings change (`manage::patch_of`).
export type Change = {
	icon: string?,
	tint: string?,
	clear_icon: boolean?,
	clear_tint: boolean?,
	autonomy: string?,
	width: number?,
	attempts: number?,
	state: string?,
}
-- A prompt as its host has it: "open", "answered" (with `answer`) or
-- "closed" (`why`: "message", the user wrote in the chat instead;
-- "question", a newer prompt replaced it; none, no longer open).
export type Prompt = { id: string, question: string, created: number, state: string, answer: string?, why: string? }
export type Inbox = { read: boolean, reachable: boolean, items: { Prompt } }
-- What an Agent's row says: a prompt open or its coordinator waiting on the
-- user ("needs_you"), at work ("working", with how many workers), a reply
-- not read yet ("unread"), "paused", "failed", or "idle".
export type Status = { kind: "needs_you" | "working" | "unread" | "paused" | "failed" | "idle", workers: number }
-- An `ask_human` card: nothing to press yet ("waiting"; `unreachable` when
-- its host can't be asked), "open" (`item` is what an answer names),
-- "answered" or "closed".
export type Card = { state: "waiting" | "open" | "answered" | "closed", item: string?, answer: string?, why: string?, unreachable: boolean? }

M.now = ui.shared("forge.agents", { ready = false, agents = {} } :: Now)
M.inbox = ui.shared("forge.agents.inbox", {} :: { [string]: Inbox })
M.detail = ui.shared("forge.agents.detail", {} :: { [string]: Detail })
M.look = ui.shared("forge.agents.look", { icons = {}, tints = {}, max_width = 16, max_attempts = 10, max_name = 60 } :: Look)

-- How an Agent decides on its own, least to most.
M.AUTONOMY = { "cautious", "pragmatic", "autonomous" }

-- The longest name an Agent takes (`zeron_proto::agents::MAX_AGENT_NAME_CHARS`).
M.MAX_NAME = rules.MAX_NAME

-- Each Agent by its coordinator chat.
local by_chat = ui.computed(function(): { [string]: Agent }
	local out: { [string]: Agent } = {}
	for _, a in M.now:get().agents do
		out[a.chat] = a
	end
	return out
end)
M.by_chat = by_chat

-- Each Agent by its id.
local by_id = ui.computed(function(): { [string]: Agent }
	local out: { [string]: Agent } = {}
	for _, a in M.now:get().agents do
		out[a.id] = a
	end
	return out
end)

function M.by_id(id: string?): Agent?
	if id == nil then
		return nil
	end
	return by_id:get()[id]
end

function M.for_chat(chat: string?): Agent?
	if chat == nil then
		return nil
	end
	return by_chat:get()[chat]
end

-- A voice call's orchestrator chat (`zeron_proto::voice`): never a worker.
local VOICE = "voice-orchestrator-"

-- An Agent's direct side chats working now: oldest first, then by id, so
-- one that has run longer stays above one that just started and a new
-- message reorders nothing.
function M.workers(agent: Agent): { sessions.Child }
	local out: { sessions.Child } = {}
	for _, c in sessions.children(agent.chat) do
		if c.status == "working" and string.sub(c.id, 1, #VOICE) ~= VOICE then
			table.insert(out, c)
		end
	end
	table.sort(out, function(a: sessions.Child, b: sessions.Child): boolean
		if a.created ~= b.created then
			return a.created < b.created
		end
		return a.id < b.id
	end)
	return out
end

-- Its coordinator chat's state, as the session list has it.
local function coordinator(agent: Agent): string?
	for _, c in sessions.now:get().chats do
		if c.id == agent.chat then
			return c.status
		end
	end
	return nil
end

-- What an Agent's row says. A prompt outranks everything: answering is the
-- one thing only the user can do.
function M.status_of(state: string, coordinator_status: string?, workers: number, open_questions: number): Status
	if open_questions > 0 or coordinator_status == "input" then
		return { kind = "needs_you", workers = workers }
	end
	if coordinator_status == "working" or workers > 0 then
		return { kind = "working", workers = workers }
	end
	if coordinator_status == "done" then
		return { kind = "unread", workers = 0 }
	end
	if state == "paused" then
		return { kind = "paused", workers = 0 }
	end
	if coordinator_status == "failed" then
		return { kind = "failed", workers = 0 }
	end
	return { kind = "idle", workers = 0 }
end

function M.status(agent: Agent): Status
	return M.status_of(agent.state, coordinator(agent), #M.workers(agent), agent.open_questions)
end

-- The prompt behind a card: by the id its call returned, or, when the
-- transcript kept none, the newest one asking the same question
-- (`zeron_proto::agents::prompt_for`).
local function prompt_for(items: { Prompt }, item: string?, question: string): Prompt?
	local found: Prompt? = nil
	for _, p in items do
		if item then
			if p.id == item then
				return p
			end
		elseif p.question == question and (found == nil or p.created >= found.created) then
			found = p
		end
	end
	return found
end

-- A card's state from its Agent's inbox (`zeron_proto::agents::prompt_card`):
-- waiting while its call runs or its host hasn't been read; closed when the
-- host no longer has it.
function M.card_of(inbox: Inbox?, item: string?, question: string, pending: boolean): Card
	if pending then
		return { state = "waiting" }
	end
	if inbox == nil or not inbox.read then
		return { state = "waiting", unreachable = inbox ~= nil and not inbox.reachable }
	end
	local p = prompt_for(inbox.items, item, question)
	if p == nil then
		return { state = "closed" }
	end
	if p.state == "open" then
		return { state = "open", item = p.id }
	elseif p.state == "answered" then
		return { state = "answered", answer = p.answer }
	end
	return { state = "closed", why = p.why }
end

function M.card(agent: string, item: string?, question: string, pending: boolean): Card
	return M.card_of(M.inbox:get()[agent], item, question, pending)
end

function M.follow(agent: string)
	ui.invoke("forge.agents.follow", agent)
end

function M.unfollow(agent: string)
	ui.invoke("forge.agents.unfollow", agent)
end

function M.answer(agent: string, item: string, answer: string): any
	return ui.call("forge.agents.answer", { agent = agent, item = item, answer = answer })
end

function M.refresh(agent: string): any
	return ui.call("forge.agents.refresh", agent)
end

function M.rename(agent: string, name: string): any
	return ui.call("forge.agents.rename", { agent = agent, name = name })
end

-- The form's rules (account/forge_agent_rules: no host behind them).
M.glyph_of = rules.glyph_of
M.project_selectable = rules.project_selectable
M.toggle_project = rules.toggle_project
M.draft_host = rules.draft_host
M.draft_problem = rules.draft_problem
M.step_limit = rules.step_limit

-- A tint's colour, by its key (none: the neutral tile).
function M.tint_color(key: string?): string?
	if key == nil then
		return nil
	end
	for _, t in M.look:get().tints do
		if t.key == key then
			return t.color
		end
	end
	return nil
end

function M.create(form: Form): any
	return ui.call("forge.agents.create", form)
end

function M.update(agent: string, change: Change): any
	local args: { [string]: any } = table.clone(change :: any)
	args.agent = agent
	return ui.call("forge.agents.update", args)
end

function M.reorder(ids: { string }): any
	return ui.call("forge.agents.reorder", { agentIds = ids })
end

function M.cancel_task(agent: string, task: string): any
	return ui.call("forge.agents.cancel_task", { agent = agent, task = task })
end

function M.memory(agent: string, path: string): any
	return ui.call("forge.agents.memory", { agent = agent, path = path })
end

function M.harnesses(device: string?): any
	return ui.call("forge.agents.harnesses", device or "")
end

function M.models(device: string?, harness: string): any
	return ui.call("forge.agents.models", { device = device or "", harness = harness })
end

return M
