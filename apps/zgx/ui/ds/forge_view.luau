--!strict
-- Forge: the view options the fork adds to what a session's row shows,
-- wherever sessions are listed (ds/session_row: the sidebar's rows and the
-- panel home's). The app keeps them and says so once (`bind`, from
-- screens/shell/sidebar, where they're kept beside the sidebar's own);
-- unbound (a plugin's VM, a bare fixture), each is as the fork's default.
--
--   workspace   a row's location line names its project   (sidebar-location)
--   machine     … and its device
--   activity    its corner shows how long ago it moved        (sidebar-activity)
--   status_dot  its state is a small mark beside its time     (sidebar-status-dot)
--
-- And where a row's project icon stands (sidebar-project-icon): by its
-- project's name on the location line while that line names it, else
-- before its title as upstream has it (`icon_by_name`).
--
-- Each is read through a function, so a row follows it in place. No `ui`
-- and no other module here.

local M = {}

type Read = () -> boolean
local function yes(): boolean
	return true
end
local function no(): boolean
	return false
end

local bound: { [string]: Read } = {
	workspace = yes,
	machine = yes,
	activity = yes,
	status_dot = no,
}

-- The app's own: each a state (`:get()`) or a function. One it doesn't
-- name stays as it was.
function M.bind(options: { [string]: any })
	for name, v in options do
		if bound[name] ~= nil then
			bound[name] = if type(v) == "function"
				then v
				else function(): boolean
					return v:get() == true
				end
		end
	end
end

function M.workspace(): boolean
	return bound.workspace()
end
function M.machine(): boolean
	return bound.machine()
end
function M.activity(): boolean
	return bound.activity()
end

-- A project's icon by its name: its side, in points.
M.ICON_BY_NAME = 12
-- Whether a row's project icon stands by the project's name on its second
-- line: a regular row (`compact` off) whose line shows where it runs
-- (`location`) and names its project there (`named`: it has one, and its
-- group isn't it), with Workspace on. Else it leads the title.
function M.icon_by_name(compact: boolean, location: boolean, named: boolean): boolean
	return not compact and location and named and bound.workspace()
end

function M.status_dot(): boolean
	return bound.status_dot()
end

-- A row's corner at rest, where the fork's options change it: a key for
-- what stands there (ds/session_row `standing` builds it), or nil for the
-- corner as it always was (its state's glyph, else its time).
--   "forge:none"              nothing: at rest, with Last active off
--   "forge:mark:<state>"      Status dot's mark alone (Last active off)
--   "forge:timed:<state>"     the mark, then its time
function M.corner(status: string?): string?
	local timed = bound.activity()
	if status == nil then
		return if timed then nil else "forge:none"
	end
	if not bound.status_dot() then
		return nil
	end
	return if timed then `forge:timed:{status}` else `forge:mark:{status}`
end

-- What `corner` named: its state, and whether its time shows beside it.
function M.marked(key: string): (string?, boolean)
	local how, state = key:match("^forge:(%a+):(.+)$")
	return state, how == "timed"
end

return M
