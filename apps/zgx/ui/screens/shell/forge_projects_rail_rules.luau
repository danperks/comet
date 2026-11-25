-- Forge (`sidebar-rail`): the rules of the sidebar's Projects panel
-- (screens/shell/forge_projects_rail), with nothing of the interface in
-- them: which machines it lists and in what order, each one's projects the
-- most recently active first, and what a row folds behind a count. The GPUI
-- app's crates/ui/src/shell/projects_flyout.rs.

local Machines = require("../machines/rules")

local M = {}

export type Device = Machines.Device
export type Project = { id: string, name: string, device: string, path: string?, repository: string?, created: number? }
export type Chat = { id: string, project: string?, updated: number?, created: number? }

-- A project's chip on a machine's row: `id`, the checkout on that machine;
-- `key`, its project as the sidebar's filter names it (the oldest checkout
-- of its repository); `selected`, the list is narrowed to it.
export type Chip = { id: string, key: string, label: string, selected: boolean }
-- One machine and its projects. `badge`: "mac", "pc" or "device" for this
-- one; `selected`: the Machines page is showing it.
export type Row = { id: string, name: string, badge: string?, icon: string, online: boolean, selected: boolean, projects: { Chip } }

-- A chip's side, the gap between two, a machine's name's width and its
-- inset each side.
M.CHIP = 22
M.GAP = 3
M.NAME = 116
M.PAD = 6

-- Where a platform's rows sit: machines, then servers, then cloud.
function M.group(platform: string): number
	return if platform == "linux" then 1 elseif platform == "cloud" then 2 else 0
end

-- The oldest checkout of `p`'s repository, on any device (its name and its
-- picture stand for them all, and its id is what the filter holds): the
-- sidebar's own rule. A project with no repository is its own.
function M.representative(p: Project, all: { Project }): Project
	local best = p
	local function older(a: Project, b: Project): boolean
		local x, y = a.created or math.huge, b.created or math.huge
		if x ~= y then
			return x < y
		end
		return a.id < b.id
	end
	if p.repository then
		for _, q in all do
			if q.repository == p.repository and older(q, best) then
				best = q
			end
		end
	end
	return best
end

-- The machines in the Machines page's order (this one, the ones online,
-- then by name), machines before servers before cloud, each with the
-- projects checked out on it. A project's recency on a machine is its
-- newest session there, else the checkout's creation. `filter`: the
-- sidebar's project filter; `shown`: the machine the Machines page is on.
function M.rows(devices: { Device }, projects: { Project }, chats: { Chat }, filter: string?, shown: string?): { Row }
	local newest: { [string]: number } = {}
	for _, c in chats do
		if c.project then
			local at = c.updated or c.created or 0
			if newest[c.project] == nil or at > newest[c.project] then
				newest[c.project] = at
			end
		end
	end
	-- (The order within each group stands: a sort by group, then by place.)
	local ordered = Machines.machines(devices)
	local place: { [string]: number } = {}
	for i, d in ordered do
		place[d.id] = i
	end
	table.sort(ordered, function(a: Device, b: Device): boolean
		local ga, gb = M.group(a.platform), M.group(b.platform)
		if ga ~= gb then
			return ga < gb
		end
		return place[a.id] < place[b.id]
	end)
	local out: { Row } = {}
	for _, d in ordered do
		local here: { { project: Project, at: number } } = {}
		for _, p in projects do
			if p.device == d.id then
				table.insert(here, { project = p, at = newest[p.id] or p.created or 0 })
			end
		end
		table.sort(here, function(a, b): boolean
			if a.at ~= b.at then
				return a.at > b.at
			end
			return a.project.id < b.project.id
		end)
		local seen: { [string]: boolean } = {}
		local chips: { Chip } = {}
		for _, item in here do
			local rep = M.representative(item.project, projects)
			if not seen[rep.id] then
				seen[rep.id] = true
				table.insert(chips, { id = item.project.id, key = rep.id, label = rep.name, selected = filter == rep.id })
			end
		end
		table.insert(out, {
			id = d.id,
			name = d.name,
			badge = if d.here then Machines.local_badge(d.platform) else nil,
			icon = Machines.platform_icon(d.platform),
			online = Machines.online(d),
			selected = shown == d.id,
			projects = chips,
		})
	end
	return out
end

-- The chips that fit in `capacity` slots, and how many are left behind a
-- count: the count takes a slot of its own when anything is left over.
function M.visible(chips: { Chip }, capacity: number): ({ Chip }, number)
	if #chips <= capacity then
		return chips, 0
	end
	local shown = math.max(capacity - 1, 0)
	local out: { Chip } = {}
	for i = 1, shown do
		out[i] = chips[i]
	end
	return out, #chips - shown
end

-- The chips a machine's row has room for, in a panel `width` wide.
function M.capacity(width: number): number
	local room = width - 2 * M.PAD - M.NAME
	return math.max(1, math.floor((room + M.GAP) / (M.CHIP + M.GAP)))
end

return M
