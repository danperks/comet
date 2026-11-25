-- The agent tools' host calls (account/agent_tools, src/agent_tools),
-- answered here as the host would with no engine. A test publishes what the
-- engine would (`app:set_state("fork.secure_input", { … })`) and reads what
-- was asked, in order, from `agent_tools_stub_calls` ("name" or
-- "name:detail" each).
--
-- A secret is never written there: `fork.secure_input.answer` logs the
-- request and how long the value was ("…answer:r1:secret:7") or that it
-- was declined ("…answer:r1:declined"), and keeps the value itself only in
-- `agent_tools_stub_last_secret`, for a test to see it reached the host
-- whole (the one place a fixture holds what the app never does).
--
--   agent_tools_stub.answer   what the next answer comes to: "ok" (taken),
--                             "gone" (no longer waiting), or an error's
--                             word ("offline", "failed", "too_long")
-- `fork.computer_use.answer` (Deny, Revoke) changes `fork.computer_use` as
-- the engine would, or fails with `…answer`'s word ("gone": "not_here");
-- `fork.computer_use.review` is only logged (the consent window is the
-- host's: ui/computer_use_consent_fixture.luau is its sheet).
-- `open_url` (the system browser) is only logged.
--
--   agent_tools_stub.sleep    ({ chat, in_ms, reason?, host? }, or nil) a
--                             chat asleep, waking `in_ms` from now (the
--                             fixture's clock, `ui.now()`): published as
--                             `fork.sleeps`. `fork.sleep.wake` takes it off
--                             the list, or fails with `…answer`'s word

local tools = require("@account/agent_tools")

local M = {}

local calls = ui.state("agent_tools_stub_calls", {} :: { string })
local last_secret = ui.state("agent_tools_stub_last_secret", "")
local answer = ui.state("agent_tools_stub.answer", "ok")
-- The keys `fork.agent_tools.fresh` was asked about (the host's memory).
local announced: { [string]: boolean } = {}

local sleep = ui.state("agent_tools_stub.sleep", nil :: any)
ui.effect(function()
	local s = sleep:get()
	tools.sleeps:set(if s then { { id = s.chat, wake_at = ui.now() + s.in_ms, slept_at = ui.now(), reason = s.reason or "", host = s.host or "" } } else {})
end)

local function log(entry: string)
	calls:push(entry)
end

-- A promise already settled, as the host's settle: `:after` at once.
local function settled(value: any, word: string?): any
	local p = {}
	function p.after(_self: any, ok: ((any) -> ())?, bad: ((any) -> ())?)
		if word then
			if bad then
				bad({ message = word })
			end
		elseif ok then
			ok(value)
		end
	end
	return p
end

local stub = tools :: any

stub.call = function(name: string, arg: any?): any
	if name == "fork.secure_input.answer" then
		local a = arg :: any
		if a.declined then
			log(`{name}:{a.id}:declined:{a.host}`)
		else
			log(`{name}:{a.id}:secret:{#a.secret}:{a.host}`)
			last_secret:set(a.secret)
		end
		local word = answer:peek()
		if word == "ok" then
			-- (The engine drops an answered request from its list.)
			local left = {}
			for _, request in tools.secure_inputs:peek() do
				if request.id ~= a.id then
					table.insert(left, request)
				end
			end
			tools.secure_inputs:set(left)
			return settled(true)
		elseif word == "gone" then
			return settled(false)
		end
		return settled(nil, word)
	end
	if name == "fork.computer_use.answer" then
		local a = arg :: any
		log(`{name}:{a.op}:{a.chat}:{a.request or ""}`)
		local word = answer:peek()
		if word ~= "ok" then
			return settled(nil, if word == "gone" then "not_here" else word)
		end
		-- (The engine's list, as it stands after: the request gone, or the
		-- approval.)
		local now = tools.computer_use:peek()
		local pending, approved = {}, {}
		for _, request in now.pending do
			if not (a.op == "deny" and request.id == a.request) then
				table.insert(pending, request)
			end
		end
		for _, chat in now.approved do
			if not (a.op == "revoke" and chat == a.chat) then
				table.insert(approved, chat)
			end
		end
		tools.computer_use:set({ pending = pending, approved = approved })
		return settled(true)
	end
	if name == "fork.sleep.wake" then
		local a = arg :: any
		log(`{name}:{a.chat}:{a.host}`)
		local word = answer:peek()
		if word ~= "ok" then
			return settled(nil, word)
		end
		sleep:set(nil)
		return settled(nil)
	end
	log(name)
	return settled(nil)
end

stub.invoke = function(name: string, arg: any?)
	if name == "fork.agent_tools.follow" then
		log(`{name}:{table.concat(arg :: { string }, ",")}`)
	elseif name == "open_url" then
		log(`{name}:{tostring(arg)}`)
	elseif name == "fork.computer_use.review" then
		log(`{name}:{tostring(arg)}`)
	elseif name == "fork.agent_tools.announce" then
		local a = arg :: any
		log(`{name}:{a.title}|{a.body}|{a.chat}`)
	else
		log(name)
	end
end

stub.ask = function(name: string, arg: any?): any
	if name == "fork.agent_tools.fresh" then
		local key = tostring(arg)
		if announced[key] then
			return false
		end
		announced[key] = true
		return true
	end
	return nil
end

return M
