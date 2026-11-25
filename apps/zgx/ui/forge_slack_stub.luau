-- Forge: the Slack threads a chat links to (account/forge_slack,
-- src/chat/forge_slack_threads.rs), said and answered here as the host
-- would with no engine. The chat's fixture requires it
-- (tests/forge_slack_pills.test.luau).
--
-- What was asked, in order, is `forge_slack_stub_calls` (each thread's
-- address).
--   forge_slack_stub.threads   the open chat links to three threads, as the
--                              host says them (the one linked last first):
--                              one in a named channel (its first message
--                              known), one the engine can name no channel
--                              for, one it can't read
--   forge_slack_stub.many      it links to eight: five more, linked since
--                              (nothing said of them), over those three
--   forge_slack_stub.one       the open chat links to the first alone
--   forge_slack_stub.none      it links to none
-- and a state says what the engine answers:
--   forge_slack_stub.answers   by address: { channel?, message? }, or a
--                              failure's word ("failed", "offline"); an
--                              address not there has nothing said of it

local slack = require("@account/forge_slack")
local store = require("@app/screens/chat/store")

local M = {}

M.NAMED = "https://cursor.slack.com/archives/C08ABCDEF/p1754924820123456"
M.UNNAMED = "https://acme.slack.com/archives/G2/p1700000000000200"
M.UNREAD = "https://acme.slack.com/archives/C1/p1700000000000100"

local calls = ui.state("forge_slack_stub_calls", {} :: { string })
local answers = ui.state("forge_slack_stub.answers", {
	[M.NAMED] = { channel = "#help-uo-support", message = "Dan: can we use the slack mcp" },
	[M.UNNAMED] = { message = "Ada: the deploy is stuck again" },
	[M.UNREAD] = "failed",
} :: { [string]: any })

local stub = slack :: any
stub.call = function(_name: string, url: string): any
	calls:push(url)
	local p = {}
	function p.after(_self: any, ok: ((any) -> ())?, bad: ((any) -> ())?)
		local answer = answers:peek()[url]
		if type(answer) == "string" then
			if bad then
				bad({ message = answer })
			end
		elseif ok then
			ok(if type(answer) == "table" then table.clone(answer) else nil)
		end
	end
	return p
end

local function links(urls: { string })
	local s = store.session:peek()
	slack.threads:set(if s and s.id then { id = s.id, urls = urls } else nil)
end

ui.command {
	id = "forge_slack_stub.threads",
	title = "Forge: the open chat links to three Slack threads",
	run = function()
		links({ M.NAMED, M.UNNAMED, M.UNREAD })
	end,
}
ui.command {
	id = "forge_slack_stub.many",
	title = "Forge: the open chat links to eight Slack threads",
	run = function()
		local urls = {}
		for i = 8, 4, -1 do
			table.insert(urls, `https://acme.slack.com/archives/C9/p170000000000{i}000`)
		end
		links({ urls[1], urls[2], urls[3], urls[4], urls[5], M.NAMED, M.UNNAMED, M.UNREAD })
	end,
}
ui.command {
	id = "forge_slack_stub.one",
	title = "Forge: the open chat links to one Slack thread",
	run = function()
		links({ M.NAMED })
	end,
}
ui.command {
	id = "forge_slack_stub.none",
	title = "Forge: the open chat links to no Slack thread",
	run = function()
		links({})
	end,
}

return M
