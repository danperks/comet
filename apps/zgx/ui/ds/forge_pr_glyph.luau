-- Forge (markdown-chips): a pull request's link in a reply (ds/markdown):
-- which links could be one's, and the glyph before one by its state. No
-- `ui` here: tests/forge_pr_links.test.luau reads it as it is.
--
--   PrGlyph.names(url)          whether `url` could be a pull request's
--                               (GitHub's `…/pull/N`, Cursor Origin's
--                               `cursor.com/codebase/…/pull/N`): in words
--                               alone; the host has the say on what it is
--   PrGlyph.icon(state, small)  the span icon for "open" | "draft" |
--                               "merged" | "closed": the glyph a pull
--                               request has elsewhere (the composer's
--                               pill), in the state's colour
--                               (`$zeron.pr.*`: merged is violet whatever
--                               the accent). Nil for any other word

local M = {}

function M.names(url: string): boolean
	local host, path = string.match(url, "^https?://([^/?#]+)(/[^?#]*)")
	if not host or not path then
		return false
	end
	host = string.lower(string.match(host, "^[^:]*") or host)
	if host == "github.com" or host == "www.github.com" then
		return string.match(path, "^/[^/]+/[^/]+/pull/%d") ~= nil
	elseif host == "cursor.com" or host == "www.cursor.com" then
		return string.match(path, "^/codebase/[^/]+/[^/]+/pull/%d") ~= nil
	end
	return false
end

local GLYPH: { [string]: string } = {
	open = "pull-request",
	draft = "pull-request-draft",
	merged = "git-merge",
	closed = "pull-request-closed",
}

-- (Every state's the one size and gap, so a link doesn't move when its
-- pull request lands.)
function M.icon(state: string, small: boolean?): { [string]: any }?
	local glyph = GLYPH[state]
	if not glyph then
		return nil
	end
	return { src = `assets/icons/ui/{glyph}.svg`, tint = `$zeron.pr.{state}`, size = if small then 12 else 14, gap = 3 }
end

return M
