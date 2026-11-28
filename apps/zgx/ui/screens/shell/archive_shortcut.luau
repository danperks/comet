-- ⌘W archives the session open, as in Forge (the shipping fork's crates/ui
-- settings/archive_shortcut.rs, shell.rs `archive_selected_chat`); Close
-- moves to ⇧⌘W (screens/shell/keys). Its rules, the old app's:
--
--   - only where a chat shows: Settings and a plugin's page have no session
--     to archive, a new chat none yet;
--   - not under the palette or New project's: what's open over the window
--     has the keyboard;
--   - only a session that is listed: one archived already stays (the
--     shortcut archives, never unarchives). One whose agent is working
--     goes like any other;
--   - afterwards the row below it in the sidebar opens, or the one above
--     when it was last: never round to the top (that would lose your
--     place), and a new chat when it was the only one.
--
--   archive_shortcut.target()             the session ⌘W would archive now
--   archive_shortcut.successor(order, id) the row to land on after it

local M = {}

-- The row to land on after archiving `id`, of the sidebar's rows as it
-- shows them: the one below, else the one above; none when it stood alone
-- or isn't listed.
function M.successor(order: { string }, id: string): string?
	local at = table.find(order, id)
	if not at then
		return nil
	end
	return order[at + 1] or order[at - 1]
end

function M.target(): string?
	-- (Asked for here, so `successor` reads alone where there's no
	-- interface: a test of its rule.)
	local route = require("@app/screens/shell/route")
	local view = require("@app/screens/shell/view")
	local sessions = require("@account/sessions")
	if view.palette:peek() or view.add_project:peek() then
		return nil
	end
	local now = route.current:peek()
	local id = if now.name == "session" then now.session else nil
	if not id then
		return nil
	end
	for _, c in sessions.now:peek().chats do
		if c.id == id then
			return id
		end
	end
	return nil
end

return M
