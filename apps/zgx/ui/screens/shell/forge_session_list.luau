-- Forge (session-list-sync): the sidebar's view options follow the account
-- (@account/forge_session_list). The options stay the sidebar's own
-- persisted states (screens/shell/sidebar's `options`), so it draws the last
-- known choices before the engine is up; this keeps them and the account
-- in step:
--
-- - A frame from the account: what it has written is set over this
--   device's; a choice it never wrote stays as it is here.
-- - An account holding none (`seed`): this device's choices are written to
--   it, all of them.
-- - A choice changed here: this device's choices are sent, and the host
--   writes those the account lacks or holds otherwise. Nothing before the
--   first frame: until then the account's own are unknown.
--
-- What zgx has of the account's choices: Organize (`organization`), Sort,
-- Workspace and Machine (`showProjectLabel`, `showMachineLabel`), Last
-- active (`showActivity`), Status dot, Compact, and Show's Project icon,
-- Harness, Branch and Pull request. Title first, Remote icon and Side chats
-- are other apps' (zgx's rows are always title first, and have no remote
-- glyph): never written here, and left alone when heard.
--
-- Organize here is levels in order (ds/session_row `levels`), the
-- account's one choice: its first level says which ("project", then
-- "device" inside it, is `byProject`), and a choice heard changes the
-- levels only when it names another (a second level here stays).

local account = require("@account/forge_session_list")
local SessionRow = require("@ds/session_row")

local M = {}

local ORGANIZATION: { [string]: string } = {
	project = "byProject",
	device = "byDevice",
	updated = "byLastUpdated",
	created = "byCreated",
	status = "byStatus",
}
local LEVELS: { [string]: { string } } = {
	byProject = { "project" },
	byDevice = { "device" },
	inOneList = {},
	byLastUpdated = { "updated" },
	byCreated = { "created" },
	byStatus = { "status" },
}
local SORT: { [string]: string } = { updated = "lastUpdated", created = "created" }
local SORTED: { [string]: string } = { lastUpdated = "updated", created = "created" }

-- The account's one choice for Organize's levels.
function M.organization(organize: any): string
	local first = SessionRow.levels(organize)[1]
	return if first then ORGANIZATION[first] or "inOneList" else "inOneList"
end

-- The account's switches, each with the option that keeps it here.
local function switches(o: any): { [string]: State<boolean> }
	local d = o.details
	return {
		showProjectLabel = d.forge_workspace,
		showMachineLabel = d.forge_machine,
		showActivity = d.forge_activity,
		statusDot = d.forge_status_dot,
		compact = o.compact,
		showProjectIcon = d.project_icon,
		showHarness = d.harness,
		showBranch = d.branch,
		showPullRequest = d.pr,
	}
end
-- In a fixed order, for a display's key.
local FIELDS = { "showProjectLabel", "showMachineLabel", "showActivity", "statusDot", "compact", "showProjectIcon", "showHarness", "showBranch", "showPullRequest" }

-- This device's choices, as the account names them (`follow`: read
-- tracked, so an effect runs again as one changes).
function M.display(o: any, follow: boolean?): account.Display
	local function read(st: any): any
		return if follow then st:get() else st:peek()
	end
	local out: { [string]: any } = {
		organization = M.organization(read(o.organize)),
		sort = SORT[read(o.sort)] or "lastUpdated",
	}
	for field, st in switches(o) do
		out[field] = read(st) == true
	end
	return out :: any
end

-- The account's choices over this device's: each one written, where it
-- differs.
function M.apply(o: any, display: account.Display)
	local levels = if display.organization then LEVELS[display.organization] else nil
	if levels and M.organization(o.organize:peek()) ~= display.organization then
		o.organize:set(table.clone(levels))
	end
	local sort = if display.sort then SORTED[display.sort] else nil
	if sort and o.sort:peek() ~= sort then
		o.sort:set(sort)
	end
	for field, st in switches(o) do
		local on = (display :: any)[field]
		if type(on) == "boolean" and (st:peek() == true) ~= on then
			st:set(on)
		end
	end
end

local function key(display: account.Display): string
	local parts = { display.organization or "", display.sort or "" }
	for _, field in FIELDS do
		table.insert(parts, tostring((display :: any)[field]))
	end
	return table.concat(parts, ",")
end

-- Keeps the sidebar's options (`o`) and the account in step, for the
-- window's life.
function M.follow(o: any)
	-- Set from a frame now: not a change of this device's to send back.
	local applying = false
	-- This device's choices as last looked at (nil: not yet).
	local was: string? = nil
	local heard = 0
	ui.effect(function()
		local now = account.now:get()
		if now.frames == heard then
			return
		end
		heard = now.frames
		if now.seed then
			account.write(M.display(o))
			return
		end
		applying = true
		ui.batch(function()
			M.apply(o, now.display)
		end)
		applying = false
		was = key(M.display(o))
	end)
	ui.effect(function()
		local mine = M.display(o, true)
		local now = key(mine)
		local changed = was ~= nil and was ~= now
		was = now
		if changed and not applying and account.now:peek().frames > 0 then
			account.write(mine)
		end
	end)
end

return M
