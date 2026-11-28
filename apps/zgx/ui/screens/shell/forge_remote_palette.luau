-- Forge: the command palette's "Remote control…" (the
-- `desktop-remote-control` patch): one row, which opens a page of your
-- computers a desktop can be shown from, this one included. One row rather
-- than one a device: the palette ranks what matches a search above your
-- chats and files, and a row a device would be there for every search that
-- touches "remote control" or a device's name.
--
--   palette.items()   the row (none while there is no computer), for
--                     screens/shell/palette's root

local locale = require("@ds/locale")
local sessions = require("@account/sessions")
local remote = require("@account/remote")
local rows = require("@app/screens/settings/forge_remote_rows")

local M = {}

local function computers(): { sessions.Device }
	local out = {}
	for _, d in sessions.now:get().devices do
		if remote.shows(d) then
			table.insert(out, d)
		end
	end
	return out
end

local function page(): any
	return {
		id = "remote",
		title = locale.s("screen.remote.title"),
		placeholder = locale.s("screen.remote.search"),
		items = function(): { any }
			local out = {}
			for _, d in computers() do
				table.insert(out, {
					id = `remote:{d.id}`,
					label = d.name,
					section = locale.s("screen.remote.computers"),
					icon = "monitor",
					verb = locale.s("shell.palette.open"),
					run = function()
						rows.open(d)
					end,
				})
			end
			return out
		end,
	}
end

function M.items(): { any }
	local found = computers()
	if #found == 0 then
		return {}
	end
	-- (Found by a computer's name too.)
	local names = {}
	for _, d in found do
		table.insert(names, d.name)
	end
	return {
		{
			id = "a-remote",
			label = locale.s("screen.remote.palette"),
			section = locale.s("shell.palette.app"),
			icon = "monitor",
			keywords = `{locale.s("screen.remote.terms")} {table.concat(names, " ")}`,
			page = page,
		},
	}
end

return M
