--!strict
-- Forge (transcript-density): how much of a turn's tool calls and thinking
-- a transcript shows, one of four levels (Settings → Appearance →
-- Transcript, the GPUI app's crates/ui density.rs and transcript/levels.rs),
-- by the keys the account keeps them under:
--
--   compact      Summary      each turn's work folds into one "Worked for…"
--                             line (upstream's compact layout, the
--                             transcript's `compact`)
--   in-progress  In progress  groups stay closed, working or not; the one
--                             that ends the transcript shows one row under
--                             its line: the call running now, else the last
--   default      Full         groups fold, and the transcript's latest one
--                             stays open, settled or not
--   detailed     Expanded     every group opens, and every call and thought
--                             in it starts opened
--
-- What a reader opened or folded themselves stays as they left it, at
-- every level (ds/activity keeps it).
--
-- The app keeps the level and says so once (`bind`, from
-- screens/settings/forge_density); unbound (a plugin's VM, a bare fixture)
-- it is Full with no latest group, which is upstream's own: a group open
-- while it works, folded once done. ds/transcript and ds/activity read it
-- here, through a function, so they follow it in place. No `ui` and no
-- other module here.

local M = {}

-- In the order they're offered.
M.LEVELS = { "compact", "in-progress", "default", "detailed" }
M.DEFAULT = "default"

function M.known(key: any): boolean
	return table.find(M.LEVELS, key) ~= nil
end

local bound: () -> string = function(): string
	return M.DEFAULT
end

-- The app's own: a function of the level now (read where it shows, so
-- followed).
function M.bind(read: () -> string)
	bound = read
end

function M.level(): string
	local now = bound()
	return if M.known(now) then now else M.DEFAULT
end

-- Whether a group of tools stands open, before its reader says otherwise:
-- `live`, it's the tail of a reply being written; `latest`, the transcript's
-- latest group.
function M.opens(level: string, live: boolean, latest: boolean): boolean
	if level == "detailed" then
		return true
	elseif level == "in-progress" then
		return false
	elseif level == "default" then
		return live or latest
	end
	return live
end

-- Whether a call or a thought starts opened (Expanded).
function M.expanded(): boolean
	return M.level() == "detailed"
end

-- Whether a closed group shows a row under its line (In progress, the
-- group that ends the transcript).
function M.peeks(level: string, open: boolean, trailing: boolean): boolean
	return level == "in-progress" and trailing and not open
end

-- The one call or thought that row is: the one the host named (the latest
-- still running, when that isn't the last: src/chat/density.rs `shown`),
-- else the group's last.
function M.shown<T>(tools: { T }, named: string?): T?
	if named then
		for i = #tools, 1, -1 do
			if (tools[i] :: any).id == named then
				return tools[i]
			end
		end
	end
	return tools[#tools]
end

-- A reply's last group of tools among its blocks, and whether it ends them.
function M.last_group(blocks: { any }): (string?, boolean)
	for i = #blocks, 1, -1 do
		if blocks[i].kind == "tools" then
			return blocks[i].id, i == #blocks
		end
	end
	return nil, false
end

-- How many messages back from a transcript's end its latest group is looked
-- for (Full): past that, none is the latest, and all fold. A chat that ends
-- in a long run of words alone doesn't read its whole history to find one.
M.REACH = 24

return M
