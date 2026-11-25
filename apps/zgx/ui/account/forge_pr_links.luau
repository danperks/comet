-- Forge (markdown-chips): what a pull request named by a link is doing, for
-- the glyph before the link in a reply (screens/chat/link_chips, ds/markdown).
-- The host keeps the answers and decides when one is worth asking about
-- again (src/forge_pr_links.rs: merged and closed kept, open and draft five
-- minutes, a miss fifteen, everything parked by a rate limit). Its call goes
-- through `M.call`, so a fixture can answer as the host would
-- (ui/forge_pr_links_stub.luau).
--
--   pr_links.names(url)   whether `url` could be a pull request's (GitHub's
--                         `…/pull/N`, Cursor Origin's `cursor.com/codebase/
--                         …/pull/N`): in words alone, the host has the say
--   pr_links.state(url)   "open" | "draft" | "merged" | "closed" once it's
--                         known, nil until then and when it can't be read
--                         (no `gh`, a private repository). Reading it asks
--                         the host about it, once a tick
--
-- Nothing is asked for a link that isn't drawn: a transcript builds only
-- what's near the view.

local PrGlyph = require("@ds/forge_pr_glyph")

local M = {}

export type State = "open" | "draft" | "merged" | "closed"

function M.call(name: string, arg: any?): any
	return ui.call(name, arg)
end

-- Each address asked about whose pull request's state is known.
M.states = ui.shared("forge.pr.states", {} :: { [string]: string })
-- Moves when what shows is worth asking about again.
M.tick = ui.shared("forge.pr.tick", 0)

M.names = PrGlyph.names

-- The tick each address was last asked at, and those to ask once this turn
-- is over (a link is read as it's built: nothing is called from there).
local asked: { [string]: number } = {}
local kept = 0
local queue: { string } = {}
local MOST = 4096

local function nothing() end

local function flush()
	local list = queue
	queue = {}
	for _, url in list do
		-- (No host to ask, a test's bare one: nothing known.)
		local ok, call = pcall(M.call, "forge.pr.want", url)
		if ok and call then
			call:after(nothing, nothing)
		end
	end
end

local function want(url: string, tick: number)
	if asked[url] == tick then
		return
	end
	if asked[url] == nil then
		if kept >= MOST then
			asked, kept = {}, 0
		end
		kept += 1
	end
	asked[url] = tick
	table.insert(queue, url)
	if #queue == 1 then
		ui.after(0, flush)
	end
end

function M.state(url: string): State?
	if not M.names(url) then
		return nil
	end
	want(url, M.tick:get())
	local said = M.states:get()[url]
	if said == "open" or said == "draft" or said == "merged" or said == "closed" then
		return said
	end
	return nil
end

return M
