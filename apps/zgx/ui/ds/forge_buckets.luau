--!strict
-- Forge (sidebar-buckets): the sidebar's Organize choices that file
-- sessions under buckets rather than a project or a device. "Last updated"
-- and "Created" file each under Today, Yesterday, Last 7 days or Older, by
-- local calendar day (last night's session is Yesterday at half past
-- midnight); "Status" under Needs attention, Working, Unread or Done.
--
-- Buckets stand in that order whatever the sort (which still orders the
-- rows inside each one); an empty bucket isn't drawn. A bucketed view is
-- one level alone (ds/session_row `levels`: `{ "updated" }`), its groups'
-- keys `updated:today`, `created:older`, `status:needs-attention`…
--
-- No `ui` here but the day's clock, and no other module: the rules are
-- plain functions (a test reads them on its own).

local M = {}

-- The bucketed levels, as Organize holds them.
M.LEVELS = { updated = true, created = true, status = true } :: { [string]: boolean }
function M.is(level: any): boolean
	return type(level) == "string" and M.LEVELS[level] == true
end

local AGE = { "today", "yesterday", "last-7-days", "older" }
local STATUS = { "needs-attention", "working", "unread", "done" }
-- Each level's buckets, in the order they stand.
M.ORDER = { updated = AGE, created = AGE, status = STATUS } :: { [string]: { string } }

local NAME: { [string]: string } = {
	today = "ds.sidebar.forge_buckets.today",
	yesterday = "ds.sidebar.forge_buckets.yesterday",
	["last-7-days"] = "ds.sidebar.forge_buckets.last_7_days",
	older = "ds.sidebar.forge_buckets.older",
	["needs-attention"] = "ds.sidebar.forge_buckets.needs_attention",
	working = "ds.sidebar.forge_buckets.working",
	unread = "ds.sidebar.forge_buckets.unread",
	done = "ds.sidebar.forge_buckets.done",
}
local ICON: { [string]: string } = {
	today = "clock-circle",
	yesterday = "clock-circle",
	["last-7-days"] = "calendar",
	older = "calendar",
	["needs-attention"] = "bell",
	working = "status-working",
	unread = "inbox",
	done = "check-circle",
}

-- A group's key (`updated:today`; inside nothing: a bucketed view has one
-- level), and the bucket a key names (nil: not a bucket's).
function M.key(level: string, bucket: string): string
	return `{level}:{bucket}`
end
function M.bucket_of(key: string): string?
	local level, bucket = string.match(key, "^(%a+):(.+)$")
	if level and bucket and M.LEVELS[level] and NAME[bucket] then
		return bucket
	end
	return nil
end
-- A bucket group's name, as its message's key (nil: not a bucket's key),
-- and its tile's glyph.
function M.label(key: string): string?
	local bucket = M.bucket_of(key)
	return if bucket then NAME[bucket] else nil
end
function M.icon(bucket: string): string
	return ICON[bucket] or "list"
end

-- The day a time falls on where the user is, as a count of days (two
-- times' difference: the calendar days between them).
local function civil(y: number, m: number, d: number): number
	local yy = if m <= 2 then y - 1 else y
	local era = yy // 400
	local yoe = yy - era * 400
	local doy = (153 * (if m > 2 then m - 3 else m + 9) + 2) // 5 + d - 1
	local doe = yoe * 365 + yoe // 4 - yoe // 100 + doy
	return era * 146097 + doe - 719468
end
function M.day(at: number): number
	local d = os.date("*t", math.floor(at)) :: any
	return civil(d.year, d.month, d.day)
end

-- Calendar days ago, to its bucket.
function M.by_days(days: number): string
	if days <= 0 then
		return "today"
	elseif days == 1 then
		return "yesterday"
	elseif days <= 6 then
		return "last-7-days"
	end
	return "older"
end
-- A time's bucket as of `now` (no time known: Older).
function M.by_age(at: number?, now: number): string
	if at == nil or at ~= at or at == -math.huge then
		return "older"
	end
	return M.by_days(M.day(now) - M.day(at))
end
-- A session's state (ds/status's kinds; none, at rest) to its bucket:
-- asking or failed needs you; under way is working; finished and not looked
-- at is unread; the rest are done.
local BY_STATUS: { [string]: string } = {
	input = "needs-attention",
	approval = "needs-attention",
	plan = "needs-attention",
	failed = "needs-attention",
	limited = "needs-attention",
	working = "working",
	connecting = "working",
	waiting = "working",
	done = "unread",
	woke = "unread",
}
function M.by_status(status: string?): string
	return if status then BY_STATUS[status] or "done" else "done"
end

-- What a session is filed by: its state, when it last moved (never: when
-- it was made) or when it was made, as `os.time()` seconds.
export type Filed = { status: string?, updated: number?, created: number? }
function M.of(level: string, s: Filed, now: number): string
	if level == "status" then
		return M.by_status(s.status)
	elseif level == "created" then
		return M.by_age(s.created or s.updated, now)
	end
	return M.by_age(s.updated or s.created, now)
end

-- The groups folded when a level is first chosen: Last updated opens on
-- Today and Yesterday (and with the Archived shelf folded,
-- `archived_folded`).
function M.folded_at_first(level: string): { string }
	if level == "updated" then
		return { M.key(level, "last-7-days"), M.key(level, "older") }
	end
	return {}
end
function M.archived_folded(level: string): boolean
	return level == "updated"
end

-- The day now, followed: what reads it runs again as the day turns (a
-- session filed under Today is Yesterday's after midnight). One timer,
-- asleep until then.
local has_ui = type(ui) == "table" or type(ui) == "userdata"
local today: State<number>? = nil
if has_ui then
	local st = ui.state("forge_buckets_day", M.day(os.time()))
	today = st
	ui.effect(function()
		st:get()
		local d = os.date("*t", os.time()) :: any
		local left = 86400 - (d.hour * 3600 + d.min * 60 + d.sec)
		ui.after((left + 1) * 1000, function()
			st:set(M.day(os.time()))
		end)
	end)
end
function M.today(): number
	return if today then today:get() else M.day(os.time())
end

return M
