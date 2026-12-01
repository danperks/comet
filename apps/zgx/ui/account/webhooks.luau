-- Webhook channels, as the host reads them from the edge (src/webhooks.rs):
-- each is a secret URL that wakes one Agent with whatever is posted to it.
-- Settings → Agents lists and changes them (screens/settings/agents).
--
--   webhooks.now:get()   { phase = "unknown" | "loading" | "ready" | "failed",
--                          channels, failure? }
--   webhooks.load()      the channels (again: what was known stays while it
--                        reads, and when it can't)
--   webhooks.by_id(id)   one of them (tracked)
--   webhooks.create(name, agent, done)   a new one, added when it answers
--   webhooks.rename(id, name, done?)     these three show at once and are
--   webhooks.assign(id, agent, done?)    put back if refused
--   webhooks.set_enabled(id, on, done?)
--   webhooks.rotate(id, done?)   a new secret: its old URL stops working
--   webhooks.delete(id, done?)
--   webhooks.test(id, done)      posts a test to it: done({ delivered, queued })
--   webhooks.busy:get()[id]      "rotate" | "delete" | "test" while one is out
--   webhooks.forget()            signed out: nothing stays for the next account
--
-- `done(value?, failure?)`: the answer, or the word for why not ("offline",
-- "limit_reached", "agent_not_found"…, else "failed").
--
-- A channel: { id, name, agent_id, token, url, enabled, created_at,
-- updated_at, last_triggered_at?, trigger_count } (times in ms since 1970).
-- Its `url` holds its secret: anyone with it can wake the Agent, so it's
-- shown masked (`masked`) until asked for.
--
-- The host's calls are fields (`ask_*`), so a fixture answers in its place.

local M = {}

export type Channel = {
	id: string,
	name: string,
	agent_id: string,
	token: string,
	url: string,
	enabled: boolean,
	created_at: number,
	updated_at: number,
	last_triggered_at: number?,
	trigger_count: number,
}
export type Now = { phase: "unknown" | "loading" | "ready" | "failed", channels: { Channel }, failure: string? }
-- A test's answer: handed to the Agent now, or kept for when its host is back.
export type Sent = { delivery_id: string?, delivered: boolean, queued: boolean }
export type Done<T> = (value: T?, failure: string?) -> ()

-- The edge's limit on a channel's name (edge/src/webhooks.ts).
M.MAX_NAME = 60

M.now = ui.state("account_webhooks", { phase = "unknown", channels = {} } :: Now)
M.busy = ui.state("account_webhooks_busy", {} :: { [string]: string })
-- A call out when the scripts reload never answers these ones (its promise
-- was the old scripts'): asked again from here.
do
	local was = M.now:peek()
	if was.phase == "loading" then
		M.now:set { phase = "unknown", channels = was.channels }
	end
	if next(M.busy:peek()) ~= nil then
		M.busy:set({})
	end
end

function M.ask_list(): any
	return ui.call("webhooks.list", nil)
end
function M.ask_create(args: { name: string, agent_id: string }): any
	return ui.call("webhooks.create", args)
end
function M.ask_update(args: { id: string, name: string?, agent_id: string?, enabled: boolean? }): any
	return ui.call("webhooks.update", args)
end
function M.ask_rotate(args: { id: string }): any
	return ui.call("webhooks.rotate", args)
end
function M.ask_delete(args: { id: string }): any
	return ui.call("webhooks.delete", args)
end
function M.ask_test(args: { token: string }): any
	return ui.call("webhooks.test", args)
end

-- Which account's answers these are: one that lands after a sign-out is
-- the last account's, and dropped.
local account = 0

local function word_of(e: any): string
	local word = if type(e) == "table" or type(e) == "userdata" then e.message else e
	return if type(word) == "string" and word ~= "" then word else "failed"
end

local function patch(fields: { [string]: any })
	local next_now = table.clone(M.now:peek()) :: any
	for k, v in fields do
		next_now[k] = v
	end
	M.now:set(next_now)
end

local function peek(id: string): Channel?
	for _, c in M.now:peek().channels do
		if c.id == id then
			return c
		end
	end
	return nil
end

function M.by_id(id: string): Channel?
	for _, c in M.now:get().channels do
		if c.id == id then
			return c
		end
	end
	return nil
end

-- One channel's answer, in the list (in its place; a new one last, as the
-- edge lists them: oldest first).
local function take(channel: Channel)
	local list = table.clone(M.now:peek().channels)
	for i, was in list do
		if was.id == channel.id then
			list[i] = channel
			patch { channels = list }
			return
		end
	end
	table.insert(list, channel)
	patch { channels = list }
end

local function drop(id: string)
	local list = {}
	for _, c in M.now:peek().channels do
		if c.id ~= id then
			table.insert(list, c)
		end
	end
	patch { channels = list }
end

function M.load()
	local was = M.now:peek()
	if was.phase == "unknown" or was.phase == "failed" then
		-- (Set whole: a nil in `patch` is no field, and the failure goes.)
		M.now:set { phase = "loading", channels = was.channels }
	end
	local mine = account
	M.ask_list():after(function(answer: any)
		if mine ~= account then
			return
		end
		local list = if type(answer) == "table" and type(answer.channels) == "table" then answer.channels else {}
		M.now:set { phase = "ready", channels = list }
	end, function(e: any)
		if mine ~= account then
			return
		end
		-- (What was known stays: a failed re-read says so beside it.)
		patch { phase = if M.now:peek().phase == "ready" then "ready" else "failed", failure = word_of(e) }
	end)
end

function M.create(name: string, agent: string, done: Done<Channel>)
	local mine = account
	M.ask_create({ name = name, agent_id = agent }):after(function(channel: any)
		if mine ~= account then
			return
		end
		if type(channel) ~= "table" or type(channel.id) ~= "string" then
			done(nil, "failed")
			return
		end
		take(channel)
		done(channel)
	end, function(e: any)
		if mine == account then
			done(nil, word_of(e))
		end
	end)
end

-- One change to a channel: shown at once, the edge's answer taken, or put
-- back with why. (Refused, what the edge holds is read again: another
-- change may have landed between.)
local function change(id: string, fields: { [string]: any }, done: Done<Channel>?)
	local was = peek(id)
	if not was then
		if done then
			done(nil, "not_found")
		end
		return
	end
	local shown = table.clone(was) :: any
	local args: { [string]: any } = { id = id }
	for k, v in fields do
		shown[k] = v
		args[k] = v
	end
	take(shown)
	local mine = account
	M.ask_update(args :: any):after(function(channel: any)
		if mine ~= account then
			return
		end
		if type(channel) == "table" and channel.id == id then
			-- (Only what this change was about: a later one, still out,
			-- keeps what it shows.)
			local now = peek(id)
			if now then
				local next_channel = table.clone(now) :: any
				for k in fields do
					next_channel[k] = channel[k]
				end
				next_channel.updated_at = channel.updated_at
				take(next_channel)
			end
		end
		if done then
			done(peek(id))
		end
	end, function(e: any)
		if mine ~= account then
			return
		end
		local now = peek(id)
		if now then
			local back = table.clone(now) :: any
			for k, v in fields do
				if back[k] == v then
					back[k] = (was :: any)[k]
				end
			end
			take(back)
		end
		M.load()
		if done then
			done(nil, word_of(e))
		end
	end)
end

function M.rename(id: string, name: string, done: Done<Channel>?)
	change(id, { name = name }, done)
end

function M.assign(id: string, agent: string, done: Done<Channel>?)
	change(id, { agent_id = agent }, done)
end

function M.set_enabled(id: string, enabled: boolean, done: Done<Channel>?)
	change(id, { enabled = enabled }, done)
end

-- One thing at a time on a channel: `what` out until it lands.
local function act(id: string, what: string, ask: () -> any, landed: (answer: any) -> (), refused: (word: string) -> ())
	if M.busy:peek()[id] then
		refused("busy")
		return
	end
	M.busy:set_key(id, what)
	local mine = account
	ask():after(function(answer: any)
		if mine ~= account then
			return
		end
		M.busy:set_key(id, nil :: any)
		landed(answer)
	end, function(e: any)
		if mine ~= account then
			return
		end
		M.busy:set_key(id, nil :: any)
		refused(word_of(e))
	end)
end

function M.rotate(id: string, done: Done<Channel>?)
	act(id, "rotate", function(): any
		return M.ask_rotate({ id = id })
	end, function(channel: any)
		if type(channel) == "table" and channel.id == id then
			take(channel)
		else
			M.load()
		end
		if done then
			done(peek(id))
		end
	end, function(word: string)
		if done then
			done(nil, word)
		end
	end)
end

function M.delete(id: string, done: Done<boolean>?)
	act(id, "delete", function(): any
		return M.ask_delete({ id = id })
	end, function()
		drop(id)
		if done then
			done(true)
		end
	end, function(word: string)
		-- (Already gone is gone.)
		if word == "not_found" then
			drop(id)
		end
		if done then
			done(nil, word)
		end
	end)
end

-- A test posted to the channel, as anything outside would: its count and
-- when it last ran are read again after, either way.
function M.test(id: string, done: Done<Sent>)
	local channel = peek(id)
	if not channel then
		done(nil, "not_found")
		return
	end
	act(id, "test", function(): any
		return M.ask_test({ token = channel.token })
	end, function(answer: any)
		local sent = if type(answer) == "table" then answer else {}
		M.load()
		done({ delivery_id = sent.delivery_id, delivered = sent.delivered == true, queued = sent.queued == true })
	end, function(word: string)
		M.load()
		done(nil, word)
	end)
end

-- What's wrong with a name, if anything: the edge's rules, said before it's
-- asked.
function M.name_problem(name: string): ("empty" | "long")?
	local trimmed = string.gsub(name, "^%s+", "")
	trimmed = string.gsub(trimmed, "%s+$", "")
	if trimmed == "" then
		return "empty"
	end
	return if utf8.len(trimmed) == nil or (utf8.len(trimmed) :: number) > M.MAX_NAME then "long" else nil
end

-- The URL with its secret hidden: where it goes and the secret's last four,
-- enough to tell one from another (and a rotated one from what it was).
local DOTS = string.rep("•", 12)
function M.masked(url: string): string
	local at = string.find(url, "zwh_", 1, true)
	if not at then
		local slash = string.find(url, "/[^/]*$")
		return if slash then string.sub(url, 1, slash) .. DOTS else DOTS
	end
	local secret = string.sub(url, at + 4)
	local tail = if #secret > 8 then string.sub(secret, -4) else ""
	return string.sub(url, 1, at + 3) .. DOTS .. tail
end

-- A line for a terminal that triggers it.
function M.curl(url: string): string
	return `curl -X POST '{url}' -H 'Content-Type: application/json' -d '\{"message":"Hello from a webhook"}'`
end

function M.forget()
	account += 1
	M.now:set { phase = "unknown", channels = {} }
	M.busy:set({})
end

return M
