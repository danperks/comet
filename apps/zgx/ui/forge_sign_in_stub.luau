-- Forge: a chat's agent signed in from its transcript (account/forge_sign_in,
-- src/forge_sign_in.rs), answered here as the host would with no engine.
-- The chat's fixture requires it (tests/forge_sign_in.test.luau).
--
-- What was asked, in order, is `forge_sign_in_stub_calls` ("name:chat"
-- each). A sign-in started is `waiting` (published as the host's
-- `forge.sign_in`) until a command says what came of it:
--   forge_sign_in_stub.refused   the open chat's run was refused: its agent
--                                is signed out (a reply holding the error
--                                as the host marks it)
--   forge_sign_in_stub.page      the login's page is known (Open again)
--   forge_sign_in_stub.code      the page asks to check a device code
--   forge_sign_in_stub.lands     the login finished in the browser
--   forge_sign_in_stub.fails     it failed ("failed")
-- and states say what the host knows:
--   forge_sign_in_stub.subject   whose login, and where (`sign_in.subject`):
--                                { harness, name, mark?, place, device? },
--                                or false for a chat it hasn't listed
--   forge_sign_in_stub.start     what the next start comes to: "ok", "settings"
--                                (a login that asks for a pasted code), or a
--                                failure's word ("start", "offline")
--
-- No page is opened and none has an address here.

local sign_in = require("@account/forge_sign_in")
local store = require("@app/screens/chat/store")

local M = {}

-- What the agent said, as Cursor words it.
M.MESSAGE = "[unknown] Invalid User API Key [requestId=4be2257a]"

local calls = ui.state("forge_sign_in_stub_calls", {} :: { string })
local subject = ui.state("forge_sign_in_stub.subject", { harness = "cursor", name = "Cursor", mark = "cursor", place = "here" } :: any)
local start = ui.state("forge_sign_in_stub.start", "ok")
-- The start waiting on its login, by chat.
local waiting: { [string]: { ok: ((any) -> ())?, bad: ((any) -> ())? } } = {}

local function put(chat: string, flow: sign_in.Flow?)
	sign_in.flows:set_key({ chat }, flow)
end

local function patch(change: (flow: sign_in.Flow) -> sign_in.Flow?)
	for chat, flow in sign_in.flows:peek() do
		if flow.step == "waiting" then
			put(chat, change(table.clone(flow)))
		end
	end
end

local stub = sign_in :: any
stub.ask = function(name: string, chat: string): any
	if name == "forge.sign_in_subject" then
		local s = subject:peek()
		return if s then table.clone(s) else nil
	end
	return nil
end
stub.call = function(name: string, chat: string): any
	calls:push(`{name}:{chat}`)
	local p = {}
	function p.after(_self: any, ok: ((any) -> ())?, bad: ((any) -> ())?)
		if name ~= "forge.sign_in_start" then
			if ok then
				ok(true)
			end
			return
		end
		local how = start:peek()
		start:set("ok")
		if how == "settings" then
			put(chat, nil)
			if ok then
				ok("settings")
			end
		elseif how ~= "ok" then
			put(chat, { step = "failed", page = false, why = how })
			if bad then
				bad({ message = how })
			end
		else
			put(chat, { step = "waiting", page = false })
			waiting[chat] = { ok = ok, bad = bad }
		end
	end
	return p
end
stub.invoke = function(name: string, chat: string)
	calls:push(`{name}:{chat}`)
	if name == "forge.sign_in_cancel" then
		put(chat, nil)
		local w = waiting[chat]
		waiting[chat] = nil
		if w and w.ok then
			w.ok("cancelled")
		end
	end
end

ui.command {
	id = "forge_sign_in_stub.refused",
	title = "The agent is signed out",
	run = function()
		store.messages:push { id = "so_u", role = "user", text = "Carry on with the plan.", copy = "Carry on with the plan." }
		store.messages:push {
			id = "so_a",
			role = "assistant",
			text = `> {M.MESSAGE}`,
			copy = `> {M.MESSAGE}`,
			model = "Opus",
			blocks = { { id = "so_e", kind = "forge_sign_in", text = M.MESSAGE } },
		}
	end,
}
ui.command {
	id = "forge_sign_in_stub.page",
	title = "The sign-in's page is known",
	run = function()
		patch(function(flow: sign_in.Flow): sign_in.Flow?
			flow.page = true
			return flow
		end)
	end,
}
ui.command {
	id = "forge_sign_in_stub.code",
	title = "The sign-in's page asks to check a code",
	run = function()
		patch(function(flow: sign_in.Flow): sign_in.Flow?
			flow.code = "ABCD-1234"
			return flow
		end)
	end,
}
local function settle(step: string, why: string?)
	for chat, flow in sign_in.flows:peek() do
		if flow.step == "waiting" then
			put(chat, { step = step, page = false, why = why })
			local w = waiting[chat]
			waiting[chat] = nil
			if w and step == "done" and w.ok then
				w.ok("done")
			elseif w and step ~= "done" and w.bad then
				w.bad({ message = why })
			end
		end
	end
end
ui.command {
	id = "forge_sign_in_stub.lands",
	title = "The sign-in lands",
	run = function()
		settle("done")
	end,
}
ui.command {
	id = "forge_sign_in_stub.fails",
	title = "The sign-in fails",
	run = function()
		settle("failed", "failed")
	end,
}

return M
