-- Archiving is never the end of a session (Forge's archive undo, the
-- shipping fork's crates/ui shell/archive_undo.rs): each one you archive (a
-- row's corner, its menu, a middle click on it, the shortcut, the palette)
-- says so in a toast for five seconds, "Archived “Fix login”", whose Undo
-- puts it back. A newer archive takes the toast over, the one before
-- staying archived. A session put back some other way (Settings →
-- Archived, another device) takes its own toast with it, and no other's.
-- What Zeron archives itself (Settings → Activity's idle sessions) says
-- nothing.
--
--   archive_undo.archived(id)   a session about to be archived (while it
--                               is still listed: its title is read here)
--   archive_undo.short(title)   a title as the toast shows it ("" for none)
--   archive_undo.label(title)   the toast's words
--   archive_undo.MS             how long it shows

local M = {}

-- Long enough to notice, short enough to go.
M.MS = 5000
-- The most of a title the toast shows, before an ellipsis.
local TITLE_MAX = 28

-- A title as the toast shows it: trimmed, its first characters with an
-- ellipsis when it's long; "" when there's none.
function M.short(title: string): string
	local trimmed = string.match(title, "^%s*(.-)%s*$") or ""
	local n = utf8.len(trimmed)
	-- (Not text zgx can count: as it is.)
	if not n or n <= TITLE_MAX then
		return trimmed
	end
	return string.sub(trimmed, 1, utf8.offset(trimmed, TITLE_MAX + 1) - 1) .. "…"
end

-- (No interface: a test reading its rules alone, as screens/shell/keys.)
if ui == nil then
	return M
end

local toast = require("@ds/toast")
local locale = require("@ds/locale")
local sessions = require("@account/sessions")

-- What Undo runs (ds/toast: an action is data, declared each load).
local UNDO = "forge.archive_undo"

-- The one archive Undo offers now: its session, its toast, when it was
-- shown, and whether it has since left the sessions listed (`gone`: until
-- then it isn't "put back", only not yet put away).
type Pending = { chat: string, toast: number, at: number, gone: boolean }
local pending = ui.state("forge_archive_undo", nil :: Pending?)

-- The toast's words: Archived “Fix login”; one with no title, a new
-- session's name.
function M.label(title: string): string
	local short = M.short(title)
	return locale.s("shell.archive_undo.archived", { title = if short ~= "" then short else locale.s("shell.archive_undo.untitled") })
end

-- The toast put away and forgotten.
local function retire()
	local p = pending:peek()
	if p then
		pending:set(nil)
		toast.dismiss(p.toast)
	end
end

toast.action(UNDO, function(id: any)
	-- (Its toast went with the press.)
	local p = pending:peek()
	if p and p.chat == id then
		pending:set(nil)
	end
	sessions.unarchive(id)
end)

function M.archived(id: string)
	local title: string? = nil
	for _, c in sessions.now:peek().chats do
		if c.id == id then
			title = c.title or ""
			break
		end
	end
	-- (Not one of the sessions listed: archived already, or gone.)
	if title == nil then
		return
	end
	retire()
	local shown = toast.show {
		title = M.label(title),
		duration = M.MS,
		action = { label = locale.s("shell.archive_undo.undo"), run = UNDO, value = id },
	}
	pending:set({ chat = id, toast = shown, at = ui.now(), gone = false })
end

-- Put back some other way while its toast shows: the toast goes. (Read
-- only while one is offered, and not long past its time: a toast held
-- under the pointer outlives its five seconds, never a minute.)
ui.effect(function()
	local p = pending:get()
	if not p then
		return
	end
	if ui.now() - p.at > 60000 then
		pending:set(nil)
		return
	end
	local listed = false
	for _, c in sessions.now:get().chats do
		if c.id == p.chat then
			listed = true
			break
		end
	end
	if not listed and not p.gone then
		pending:set({ chat = p.chat, toast = p.toast, at = p.at, gone = true })
	elseif p.gone and listed then
		retire()
	end
end)

return M
