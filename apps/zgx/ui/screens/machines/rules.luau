-- Forge (`machines`): the Machines page's rules, on their own (no `ui`: a
-- test requires them). The GPUI app's crates/ui/src/shell/machines.rs and
-- host_charts.rs, and the phone's crates/client/src/machines.rs.
--
-- Which devices are machines and in what order; a machine's sessions
-- counted by what they're doing, its projects and its agents; and a
-- machine's vitals as they arrive: a feed of chart points seeded from the
-- machine's own history and extended by each poll, and a series of it as a
-- chart takes one. A probe that didn't answer is a gap, never a zero.

local M = {}

export type Device = { id: string, name: string, platform: string, here: boolean, online: boolean?, seen: number?, version: string?, cloud: boolean? }
export type Project = { id: string, name: string, device: string, path: string, git: boolean, created: number? }
export type Chat = { id: string, title: string, project: string?, device: string, status: string?, updated: number, created: number, harness: string?, agent: string? }

-- ── the list ───────────────────────────────────────────────────────────────

-- Desktops, laptops and servers: a phone or the web client is no machine
-- you'd open a terminal on.
function M.is_machine(d: Device): boolean
	return d.platform ~= "ios" and d.platform ~= "android" and d.platform ~= "web"
end

-- This device always; another unless its heartbeat has gone stale (as the
-- rest of the app reads it: `online = false` is away, and so is one with a
-- last beat to say, which only one away has).
function M.online(d: Device): boolean
	return d.here or (d.online ~= false and d.seen == nil)
end

-- The machines: this device first, then the ones online, then by name.
function M.machines(devices: { Device }): { Device }
	local out: { Device } = {}
	for _, d in devices do
		if M.is_machine(d) then
			table.insert(out, d)
		end
	end
	table.sort(out, function(a: Device, b: Device): boolean
		if a.here ~= b.here then
			return a.here
		end
		local ao, bo = M.online(a), M.online(b)
		if ao ~= bo then
			return ao
		end
		local an, bn = string.lower(a.name), string.lower(b.name)
		if an ~= bn then
			return an < bn
		end
		return a.id < b.id
	end)
	return out
end

-- The glyph a platform's machines wear (ds.Icon's names).
function M.platform_icon(platform: string): string
	if platform == "macos" or platform == "darwin" then
		return "laptop"
	elseif platform == "linux" then
		return "remote-server"
	elseif platform == "cloud" then
		return "cloud"
	end
	return "monitor"
end

-- A platform as it's written; nil for one unknown (the page says so).
function M.platform_name(platform: string): string?
	if platform == "macos" or platform == "darwin" then
		return "macOS"
	elseif platform == "linux" then
		return "Linux"
	elseif platform == "windows" then
		return "Windows"
	elseif platform == "cloud" then
		return "Cloud"
	elseif platform == "" then
		return nil
	end
	return platform
end

-- Which words say a machine is this one: "mac" (This Mac), "pc" (This PC),
-- "device" (This device).
function M.local_badge(platform: string): string
	if platform == "macos" or platform == "darwin" then
		return "mac"
	elseif platform == "windows" then
		return "pc"
	end
	return "device"
end

-- ── a machine's sessions ───────────────────────────────────────────────────

export type Counts = { working: number, awaiting: number, idle: number, errored: number, completed: number, total: number, live: number }

-- What a session's status counts as: "working" (waiting on its own agents
-- too), "awaiting" (it needs you), "errored", "completed" or "idle".
local BUCKET: { [string]: string } = {
	working = "working",
	connecting = "working",
	waiting = "working",
	input = "awaiting",
	approval = "awaiting",
	plan = "awaiting",
	failed = "errored",
	limited = "errored",
	done = "completed",
	woke = "completed",
}
function M.bucket(status: string?): string
	return if status then BUCKET[status] or "idle" else "idle"
end

-- A machine's sessions (`chats`: the top-level ones not archived, as the
-- sidebar lists them).
function M.chats_on(chats: { Chat }, device: string): { Chat }
	local out: { Chat } = {}
	for _, c in chats do
		if c.device == device then
			table.insert(out, c)
		end
	end
	return out
end

function M.projects_on(projects: { Project }, device: string): { Project }
	local out: { Project } = {}
	for _, p in projects do
		if p.device == device then
			table.insert(out, p)
		end
	end
	return out
end

-- Sessions by what they're doing. `live`: working and awaiting, "something
-- is happening".
function M.count(chats: { Chat }): Counts
	local c: Counts = { working = 0, awaiting = 0, idle = 0, errored = 0, completed = 0, total = 0, live = 0 }
	for _, chat in chats do
		local b = M.bucket(chat.status);
		(c :: any)[b] += 1
		c.total += 1
	end
	c.live = c.working + c.awaiting
	return c
end

-- The most urgent first: it needs you, it's working, it failed, it's done,
-- it's idle.
local RANK: { [string]: number } = { awaiting = 0, working = 1, errored = 2, completed = 3, idle = 4 }

export type ProjectRow = { id: string, name: string, path: string, path_label: string, git: boolean, sessions: number, attention: string? }

-- The last two parts of a path ("/Users/dan/code/zeron": "code/zeron").
function M.path_label(path: string): string
	local trimmed = string.gsub(path, "[/\\]+$", "")
	local parts: { string } = {}
	for part in string.gmatch(trimmed, "[^/\\]+") do
		table.insert(parts, part)
	end
	if #parts == 0 then
		return trimmed
	elseif #parts == 1 then
		return parts[1]
	end
	return `{parts[#parts - 1]}/{parts[#parts]}`
end

-- A machine's projects, each with its sessions there counted and the most
-- urgent thing one of them is doing ("awaiting" or "working"; nil, nothing
-- live).
function M.project_rows(projects: { Project }, chats: { Chat }): { ProjectRow }
	local out: { ProjectRow } = {}
	for _, p in projects do
		local n = 0
		local attention: string? = nil
		for _, c in chats do
			if c.project == p.id then
				n += 1
				local b = M.bucket(c.status)
				if (b == "working" or b == "awaiting") and (attention == nil or RANK[b] < RANK[attention]) then
					attention = b
				end
			end
		end
		table.insert(out, { id = p.id, name = p.name, path = p.path, path_label = M.path_label(p.path), git = p.git == true, sessions = n, attention = attention })
	end
	return out
end

-- An agent as the page names it, by its harness.
local AGENTS: { [string]: string } = {
	["claude-code"] = "Claude",
	codex = "Codex",
	cursor = "Cursor",
	devin = "Devin",
	grok = "Grok",
	hermes = "Hermes",
	fx = "fx",
	pi = "Pi",
	opencode = "opencode",
	antigravity = "Antigravity",
	muse = "Muse",
	mock = "Mock",
}
function M.agent_name(harness: string): string
	local known = AGENTS[harness]
	if known then
		return known
	end
	-- (A registry agent: its slug.)
	local slug = string.match(harness, "^acp%.(.+)$")
	return slug or harness
end

export type Mix = { harness: string, name: string, mark: string?, count: number }

-- How many of a machine's sessions use each agent: the most used first,
-- then by name. A session with no agent yet isn't counted.
function M.harness_mix(chats: { Chat }): { Mix }
	local by: { [string]: Mix } = {}
	local out: { Mix } = {}
	for _, c in chats do
		local h = c.harness
		if h and h ~= "" then
			local row = by[h]
			if not row then
				row = { harness = h, name = M.agent_name(h), mark = c.agent, count = 0 }
				by[h] = row
				table.insert(out, row)
			end
			row.count += 1
		end
	end
	table.sort(out, function(a: Mix, b: Mix): boolean
		if a.count ~= b.count then
			return a.count > b.count
		end
		if a.name ~= b.name then
			return a.name < b.name
		end
		return a.harness < b.harness
	end)
	return out
end

-- The most sessions the page lists.
M.SESSIONS = 50

-- A machine's sessions to jump into: the ones that need you first, then
-- the working ones, then the rest, newest first in each; at most
-- `M.SESSIONS`.
function M.recent(chats: { Chat }, limit: number?): { Chat }
	local out = table.clone(chats)
	local function rank(c: Chat): number
		return math.min(RANK[M.bucket(c.status)], 2)
	end
	table.sort(out, function(a: Chat, b: Chat): boolean
		local ra, rb = rank(a), rank(b)
		if ra ~= rb then
			return ra < rb
		end
		if a.updated ~= b.updated then
			return a.updated > b.updated
		end
		return a.id < b.id
	end)
	local most = limit or M.SESSIONS
	while #out > most do
		table.remove(out)
	end
	return out
end

-- ── vitals ─────────────────────────────────────────────────────────────────

-- One probe (`forge.machines.metrics`), and a chart's point of it (and of
-- the machine's history): the same names, a point with the charted ones.
export type Sample = {
	t: number,
	hostname: string?,
	os: string?,
	arch: string?,
	version: string?,
	cores: number?,
	cpu: number?,
	cpu_user: number?,
	cpu_system: number?,
	mem_used: number?,
	mem_total: number?,
	disk_used: number?,
	disk_total: number?,
	work_used: number?,
	work_total: number?,
	rx: number?,
	tx: number?,
	load1: number?,
	load5: number?,
	load15: number?,
	uptime: number?,
	processes: number?,
}
export type Point = { t: number, cpu: number?, mem_used: number?, mem_total: number?, disk_used: number?, disk_total: number?, rx: number?, tx: number?, load1: number? }
export type History = { step: number, points: { Point } }

-- The windows a chart shows, as the engine names them.
M.RANGES = { "5m", "1h", "24h" }
M.RANGE = "5m"
-- How often a machine on the page is asked, in ms.
M.POLL_MS = 2000

local SPAN: { [string]: number } = { ["5m"] = 5 * 60_000, ["1h"] = 60 * 60_000, ["24h"] = 24 * 60 * 60_000 }
function M.span_ms(range: string): number
	return SPAN[range] or SPAN[M.RANGE]
end
-- How far apart a range's points are, until its history says.
function M.default_step(range: string): number
	return if range == "24h" then 60_000 else 5_000
end

-- "waiting" (asked, nothing back yet), "live", "unsupported" (its Zeron
-- has no metrics), "unreachable".
export type Feed = { status: string, latest: Sample?, points: { Point }, step: number, range: string }

function M.feed(range: string?): Feed
	local r = range or M.RANGE
	return { status = "waiting", latest = nil, points = {}, step = M.default_step(r), range = r }
end

function M.point_of(s: Sample): Point
	return { t = s.t, cpu = s.cpu, mem_used = s.mem_used, mem_total = s.mem_total, disk_used = s.disk_used, disk_total = s.disk_total, rx = s.rx, tx = s.tx, load1 = s.load1 }
end

-- Another range: the old points belong to another window. (The same one:
-- the feed as it is.)
function M.reset_range(feed: Feed, range: string): Feed
	if feed.range == range then
		return feed
	end
	local out = table.clone(feed)
	out.range, out.step, out.points = range, M.default_step(range), {}
	return out
end

-- History for `range` replaces the chart, keeping polled points newer than
-- its last one (a poll can land while the history is on its way). One for
-- a range the feed has left is dropped.
function M.seed(feed: Feed, range: string, history: History): Feed
	if feed.range ~= range then
		return feed
	end
	local last = history.points[#history.points]
	local newest = if last then last.t else -math.huge
	local points = table.clone(history.points)
	for _, p in feed.points do
		if p.t > newest then
			table.insert(points, p)
		end
	end
	local out = table.clone(feed)
	out.step = if history.step > 0 then history.step else M.default_step(range)
	out.points = points
	return out
end

-- A poll: the latest reading, and a chart point once a step has passed
-- since the last. Points older than the range are let go.
function M.apply_sample(feed: Feed, sample: Sample): Feed
	local point = M.point_of(sample)
	local step = math.max(feed.step, 1)
	local floor = point.t - M.span_ms(feed.range)
	local points: { Point } = {}
	for _, p in feed.points do
		if p.t >= floor then
			table.insert(points, p)
		end
	end
	local last = feed.points[#feed.points]
	if not last or point.t - last.t >= step then
		table.insert(points, point)
	end
	local out = table.clone(feed)
	out.points, out.latest, out.status = points, sample, "live"
	return out
end

-- A failed poll only matters before the first reading: a live feed keeps
-- its last numbers through a blip. `word`: the host's ("unsupported", or
-- anything else: it can't be reached).
function M.apply_error(feed: Feed, word: string): Feed
	if feed.status == "live" then
		return feed
	end
	local out = table.clone(feed)
	out.status = if word == "unsupported" then "unsupported" else "unreachable"
	return out
end

-- A share of a whole, 0 to 1; nil where either wasn't measured.
function M.ratio(used: number?, total: number?): number?
	if used and total and total > 0 then
		return used / total
	end
	return nil
end

-- What a chart draws of a point, by the chart's name.
M.PICK = {
	cpu = function(p: Point): number?
		return p.cpu
	end,
	memory = function(p: Point): number?
		return M.ratio(p.mem_used, p.mem_total)
	end,
	disk = function(p: Point): number?
		return M.ratio(p.disk_used, p.disk_total)
	end,
	download = function(p: Point): number?
		return p.rx
	end,
	upload = function(p: Point): number?
		return p.tx
	end,
	load = function(p: Point): number?
		return p.load1
	end,
} :: { [string]: (p: Point) -> number? }

-- The most places a chart draws across its width: a longer window's points
-- are averaged into this many.
M.BUCKETS = 120
-- Points farther apart than this many steps aren't joined: the machine was
-- asleep or away between them.
M.GAP_STEPS = 3

export type Series = { times: { number }, values: { number | false }, drawn: number, peak: number }

-- A window of the feed as a chart takes it: `range` back from `to` (the
-- newest point, by default) in equal places, each the mean of the points
-- that fell in it, `false` where none did (a gap). A place between two
-- readings no more than `GAP_STEPS` steps apart is drawn through (polls
-- don't land on the places' beat); a longer silence stays a gap. `times`:
-- each place's end, unix ms. `drawn`: how many places have a value;
-- `peak`: the largest (0 with none).
function M.series(feed: Feed, pick: (p: Point) -> number?, to: number?): Series
	local span = M.span_ms(feed.range)
	local step = math.max(feed.step, 1)
	local n = math.clamp(math.floor(span / step + 0.5), 1, M.BUCKETS)
	local width = span / n
	local last = feed.points[#feed.points]
	local till = to or (if last then last.t else 0)
	local from = till - span
	local sums: { number } = table.create(n, 0)
	local counts: { number } = table.create(n, 0)
	local first_t: { number } = table.create(n, 0)
	local last_t: { number } = table.create(n, 0)
	for _, p in feed.points do
		local v = pick(p)
		if v and p.t > from and p.t <= till then
			local i = math.clamp(math.ceil((p.t - from) / width), 1, n)
			if counts[i] == 0 then
				first_t[i] = p.t
			end
			sums[i] += v
			counts[i] += 1
			last_t[i] = p.t
		end
	end
	local times: { number } = table.create(n, 0)
	local values: { number | false } = table.create(n, false)
	local drawn, peak = 0, 0
	local before: number? = nil
	for i = 1, n do
		times[i] = from + i * width
		if counts[i] > 0 then
			local v = sums[i] / counts[i]
			values[i] = v
			-- The places between this reading and the one before, drawn
			-- through if they're close enough in time.
			if before and i - before > 1 and first_t[i] - last_t[before] <= M.GAP_STEPS * step then
				local a = values[before] :: number
				for k = before + 1, i - 1 do
					values[k] = a + (v - a) * (k - before) / (i - before)
					drawn += 1
				end
			end
			before = i
			drawn += 1
		end
	end
	for _, v in values do
		if v and v > peak then
			peak = v
		end
	end
	return { times = times, values = values, drawn = drawn, peak = peak }
end

-- ── how numbers read ───────────────────────────────────────────────────────

local UNITS = { "B", "KB", "MB", "GB", "TB" }

-- "512 B", "1.5 KB", "12.0 GB" (zeron_proto's `format_bytes`).
function M.bytes(bytes: number): string
	local value = math.max(bytes, 0)
	local unit = 1
	while value >= 1024 and unit < #UNITS do
		value /= 1024
		unit += 1
	end
	if unit == 1 then
		return `{math.floor(value)} B`
	end
	return `{string.format("%.1f", value)} {UNITS[unit]}`
end

function M.bps(bps: number): string
	return `{M.bytes(bps)}/s`
end

-- "42%", never past 100 or under 0.
function M.percent(ratio: number): string
	return `{string.format("%.0f", math.clamp(ratio * 100, 0, 100))}%`
end

-- "3d 4h", "2h 5m", "12m 30s", "45s": its two largest parts.
function M.uptime(secs: number): string
	local s = math.max(0, math.floor(secs))
	local days = s // 86_400
	local hours = (s % 86_400) // 3_600
	local mins = (s % 3_600) // 60
	local rem = s % 60
	if days > 0 then
		return if hours > 0 then `{days}d {hours}h` else `{days}d`
	elseif hours > 0 then
		return if mins > 0 then `{hours}h {mins}m` else `{hours}h`
	elseif mins > 0 then
		return if rem > 0 then `{mins}m {rem}s` else `{mins}m`
	end
	return `{rem}s`
end

-- A rate's axis: the unit its peak reads in ("KB/s"), how many bytes a
-- second one of it is, and a round ceiling in that unit for the peak.
function M.rate_axis(peak: number): { unit: string, scale: number, hi: number }
	local scale, unit = 1, 1
	while peak / scale >= 1024 and unit < #UNITS do
		scale *= 1024
		unit += 1
	end
	return { unit = `{UNITS[unit]}/s`, scale = scale, hi = M.ceiling(peak / scale) }
end

-- A round number at or over `v` (1, 2, 5 times a power of ten; at least 1).
function M.ceiling(v: number): number
	if v <= 1 then
		return 1
	end
	local power = 10 ^ math.floor(math.log10(v))
	for _, m in { 1, 2, 5, 10 } do
		if v <= m * power then
			return m * power
		end
	end
	return 10 * power
end

return M
