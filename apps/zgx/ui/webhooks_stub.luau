-- Webhook channels' host calls (@account/webhooks), answered here as the
-- edge would (no host in a test: src/webhooks.rs). The settings' stub
-- requires it, so Settings → Agents builds headless; the tests drive it
-- (tests/webhooks.test.luau, tests/settings_agents.test.luau).
--
-- What was asked, in order, is `webhooks_stub_calls` (a state: "list",
-- "create:name:agent", "update:id:enabled=false", "rotate:id", "delete:id",
-- "test:token" each). States a test sets:
--   webhooks_stub_refuse   the next change (not a list) is refused with
--                          this word ("limit_reached", "offline"…), once
--   webhooks_stub_list     what a list answers: "ok", or a refusal word
--   webhooks_stub_test     where a test goes: "delivered", "queued", "sent"
--                          (neither), or a refusal word ("agent_paused")
-- `ui.command`s change the data as the edge would on its own:
--   webhooks_stub.channels    three channels: Deploys (Ada's, run three
--                             times, two hours ago), Nightly (Bo's, off,
--                             never run) and Old form (an Agent that's gone)
--   webhooks_stub.none        no channel
--   webhooks_stub.triggered   Deploys is posted to from outside
--   webhooks_stub.hold        answers wait from now on…
--   webhooks_stub.release     …until this: each lands, in order
--
-- The Agents are forge_agents_stub's ("ada", "bo").

local webhooks = require("@account/webhooks")

local M = {}

M.ORIGIN = "https://edge.zeron.test"
-- The edge's limit on an account's channels (few here, for a test to reach).
M.LIMIT = 5

local calls = ui.state("webhooks_stub_calls", {} :: { string })
local refuse = ui.state("webhooks_stub_refuse", "")
local list_mode = ui.state("webhooks_stub_list", "ok")
local test_mode = ui.state("webhooks_stub_test", "delivered")
local hold = ui.state("webhooks_stub_hold", false)

local function note(what: string)
	calls:push(what)
end

-- An answer: at once, as the host's settle, or kept while held (what the
-- edge did is done either way: only its answer waits).
local held: { () -> () } = {}
local function answer(value: any, word: string?): any
	local p = {}
	function p.after(_self: any, ok: ((any) -> ())?, bad: ((any) -> ())?)
		local function land()
			if word then
				if bad then
					bad({ message = word })
				end
			elseif ok then
				ok(value)
			end
		end
		if hold:peek() then
			table.insert(held, land)
		else
			land()
		end
	end
	return p
end

-- The word the next change is refused with, taken.
local function refusal(): string?
	local word = refuse:peek()
	if word == "" then
		return nil
	end
	refuse:set("")
	return word
end

local NOW = os.time() * 1000
local channels: { any } = {}
local made = 0
local secrets = 0

-- A secret as the edge makes one: `zwh_` and 32 characters, each its own.
local function secret(): string
	secrets += 1
	return string.format("zwh_%s%04d", string.rep("k3Y9", 7), secrets)
end

local function with_token(c: any, token: string)
	c.token = token
	c.url = `{M.ORIGIN}/webhooks/{token}`
end

local function channel_of(id: string): any
	for _, c in channels do
		if c.id == id then
			return c
		end
	end
	return nil
end

local function add(name: string, agent: string, fields: { [string]: any }?): any
	made += 1
	local c = { id = `wh_{made}`, name = name, agent_id = agent, enabled = true, created_at = NOW, updated_at = NOW, trigger_count = 0 }
	with_token(c, secret())
	for k, v in fields or {} do
		c[k] = v
	end
	table.insert(channels, c)
	return c
end

local stub = webhooks :: any
stub.ask_list = function(): any
	note("list")
	if list_mode:peek() ~= "ok" then
		return answer(nil, list_mode:peek())
	end
	local out = {}
	for _, c in channels do
		table.insert(out, table.clone(c))
	end
	return answer({ channels = out })
end
stub.ask_create = function(args: any): any
	note(`create:{args.name}:{args.agent_id}`)
	local word = refusal()
	if word then
		return answer(nil, word)
	elseif #channels >= M.LIMIT then
		return answer(nil, "limit_reached")
	end
	return answer(table.clone(add(args.name, args.agent_id)))
end
stub.ask_update = function(args: any): any
	local said = {}
	for _, k in { "name", "agent_id", "enabled" } do
		if args[k] ~= nil then
			table.insert(said, `{k}={tostring(args[k])}`)
		end
	end
	note(`update:{args.id}:{table.concat(said, ",")}`)
	local c = channel_of(args.id)
	local word = refusal()
	if word or not c then
		return answer(nil, word or "not_found")
	end
	for _, k in { "name", "agent_id", "enabled" } do
		if args[k] ~= nil then
			c[k] = args[k]
		end
	end
	c.updated_at += 1000
	return answer(table.clone(c))
end
stub.ask_rotate = function(args: any): any
	note(`rotate:{args.id}`)
	local c = channel_of(args.id)
	local word = refusal()
	if word or not c then
		return answer(nil, word or "not_found")
	end
	with_token(c, secret())
	c.updated_at += 1000
	return answer(table.clone(c))
end
stub.ask_delete = function(args: any): any
	note(`delete:{args.id}`)
	local c = channel_of(args.id)
	local word = refusal()
	if word or not c then
		return answer(nil, word or "not_found")
	end
	table.remove(channels, table.find(channels, c) :: number)
	return answer(true)
end
stub.ask_test = function(args: any): any
	note(`test:{args.token}`)
	local found: any = nil
	for _, c in channels do
		if c.token == args.token then
			found = c
		end
	end
	local word = refusal()
	local mode = test_mode:peek()
	if word or not found then
		return answer(nil, word or "not_found")
	elseif not found.enabled then
		return answer(nil, "channel_disabled")
	elseif mode ~= "delivered" and mode ~= "queued" and mode ~= "sent" then
		return answer(nil, mode)
	end
	found.trigger_count += 1
	found.last_triggered_at = NOW
	return answer({ delivery_id = `dlv_{found.trigger_count}`, delivered = mode == "delivered", queued = mode == "queued" })
end

ui.command {
	id = "webhooks_stub.channels",
	title = "Webhooks: three channels",
	run = function()
		channels, made, secrets = {}, 0, 0
		add("Deploys", "ada", { trigger_count = 3, last_triggered_at = NOW - 2 * 3600 * 1000, created_at = NOW - 86400000 })
		add("Nightly", "bo", { enabled = false, created_at = NOW - 3600000 })
		add("Old form", "gone")
	end,
}
ui.command {
	id = "webhooks_stub.none",
	title = "Webhooks: no channel",
	run = function()
		channels, made, secrets = {}, 0, 0
	end,
}
ui.command {
	id = "webhooks_stub.triggered",
	title = "Webhooks: Deploys is posted to from outside",
	run = function()
		local c = channel_of("wh_1")
		if c then
			c.trigger_count += 1
			c.last_triggered_at = NOW
		end
	end,
}
ui.command {
	id = "webhooks_stub.hold",
	title = "Webhooks: answers wait",
	run = function()
		hold:set(true)
	end,
}
ui.command {
	id = "webhooks_stub.release",
	title = "Webhooks: the answers held land",
	run = function()
		hold:set(false)
		local waiting = held
		held = {}
		for _, land in waiting do
			land()
		end
	end,
}

return M
