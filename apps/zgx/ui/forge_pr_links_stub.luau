-- Forge: what a linked pull request is doing (account/forge_pr_links,
-- src/forge_pr_links.rs), asked and answered here as the host would with no
-- engine. The chat's fixture requires it (tests/forge_pr_links.test.luau).
--
-- What was asked, in order, is `forge_pr_links_stub_calls` (each link's
-- address).
--   forge_pr_links_stub.turn   a reply linking to pull requests: one open,
--                              one a draft, Cursor Origin's merged one, one
--                              that can't be read, a closed one whose label
--                              is in two runs, a repository (no pull
--                              request), and the open one's address bare
--   forge_pr_links_stub.tick   the host's tick: what shows is worth asking
--                              about again
-- and a state says what the engine answers:
--   forge_pr_links_stub.answers   by address: the state's word; an address
--                                 not there can't be read

local pr_links = require("@account/forge_pr_links")
local store = require("@app/screens/chat/store")

local M = {}

M.OPEN = "https://github.com/xai-org/backoffice/pull/431"
M.DRAFT = "https://github.com/xai-org/backoffice/pull/432"
M.ORIGIN = "https://cursor.com/codebase/acme/zeron/pull/7"
M.UNREAD = "https://github.com/acme/private/pull/9"
M.CLOSED = "https://github.com/xai-org/backoffice/pull/433"
M.REPO = "https://github.com/xai-org/backoffice"

local calls = ui.state("forge_pr_links_stub_calls", {} :: { string })
local answers = ui.state("forge_pr_links_stub.answers", {
	[M.OPEN] = "open",
	[M.DRAFT] = "draft",
	[M.ORIGIN] = "merged",
	[M.CLOSED] = "closed",
} :: { [string]: string })

local stub = pr_links :: any
stub.call = function(_name: string, url: string): any
	calls:push(url)
	local p = {}
	function p.after(_self: any, ok: ((any) -> ())?, _bad: ((any) -> ())?)
		-- (The host's: every address asked about whose state is known, said
		-- again when one changed.)
		local said = answers:peek()[url]
		local now = pr_links.states:peek()
		if said and now[url] ~= said then
			local next = table.clone(now)
			next[url] = said
			pr_links.states:set(next)
		end
		if ok then
			ok(nil)
		end
	end
	return p
end

ui.command {
	id = "forge_pr_links_stub.turn",
	title = "Forge: a reply linking to pull requests",
	run = function()
		local reply = table.concat({
			`[#431]({M.OPEN}) is open`,
			`[the draft]({M.DRAFT}) is a draft`,
			`[Origin 7]({M.ORIGIN}) is merged`,
			`[#9]({M.UNREAD}) can't be read`,
			`[**fix** the thing]({M.CLOSED}) is closed`,
			`[the repo]({M.REPO}) is no pull request`,
			`{M.OPEN} written bare`,
		}, "\n\n")
		store.messages:push {
			id = "fpa1",
			role = "assistant",
			text = reply,
			model = "Opus",
			at = "Sep 8, 1:52 PM",
			copy = reply,
			blocks = { { id = "t", kind = "text", text = reply } },
		}
	end,
}
ui.command {
	id = "forge_pr_links_stub.tick",
	title = "Forge: linked pull requests are worth asking about again",
	run = function()
		pr_links.tick:set(pr_links.tick:peek() + 1)
	end,
}

return M
