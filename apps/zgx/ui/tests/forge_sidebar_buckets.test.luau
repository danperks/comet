-- Forge (sidebar-buckets): Organize's Last updated, Created and Status. The
-- rules on their own (ds/forge_buckets), then the sidebar on the shell in
-- ui/shell_fixture.luau, its sessions spread over the days by
-- ui/forge_sidebar_stub.luau: each session under its bucket, the buckets in
-- their own order whatever the sort (which orders each one's rows), an
-- empty bucket not drawn, every session of a bucket showing; and Last
-- updated chosen from the menu opening on Today and Yesterday, the Archived
-- shelf folded.

local Buckets = require("@ds/forge_buckets")

local SIDE = "#shell-sidebar"
local KEY = "screens/shell/sidebar.luau::"
local ORGANIZE = `{KEY}shell_sidebar_organize`

-- A time on the wall here, as `os.time()` seconds.
local function wall(year: number, month: number, day: number, hour: number, min: number): number
	local guess = os.time({ year = year, month = month, day = day, hour = hour, min = min, sec = 0 })
	-- (`os.time` reads the table as UTC: back by the zone's offset then.)
	local shown = os.date("*t", guess) :: any
	local off = os.time({ year = shown.year, month = shown.month, day = shown.day, hour = shown.hour, min = shown.min, sec = shown.sec }) - guess
	return guess - off
end

test("Forge sidebar buckets: ages count local calendar days", function()
	local now = wall(2026, 10, 7, 0, 30)
	local cases: { { any } } = {
		{ wall(2026, 10, 7, 0, 10), "today" },
		{ wall(2026, 10, 7, 2, 0), "today" },
		-- Forty minutes ago, and yesterday.
		{ wall(2026, 10, 6, 23, 50), "yesterday" },
		{ wall(2026, 10, 6, 0, 0), "yesterday" },
		{ wall(2026, 10, 5, 23, 59), "last-7-days" },
		{ wall(2026, 10, 1, 0, 0), "last-7-days" },
		{ wall(2026, 10, 1, 0, 0) - 60, "older" },
	}
	for i, case in cases do
		expect(`{i}: {Buckets.by_age(case[1], now)}`).to_be(`{i}: {case[2]}`)
	end
	expect(Buckets.by_age(nil, now)).to_be("older")
	expect(Buckets.by_days(-1)).to_be("today")
	expect(Buckets.by_days(6)).to_be("last-7-days")
	expect(Buckets.by_days(7)).to_be("older")
end)

test("Forge sidebar buckets: statuses file under attention, working, unread and done", function()
	local cases = {
		input = "needs-attention",
		approval = "needs-attention",
		failed = "needs-attention",
		working = "working",
		waiting = "working",
		done = "unread",
	}
	for status, bucket in cases do
		expect(`{status}: {Buckets.by_status(status)}`).to_be(`{status}: {bucket}`)
	end
	-- (At rest: no state.)
	expect(Buckets.by_status(nil)).to_be("done")
	expect(Buckets.label("status:needs-attention")).to_be("ds.sidebar.forge_buckets.needs_attention")
	expect(Buckets.label("updated:last-7-days")).to_be("ds.sidebar.forge_buckets.last_7_days")
	expect(Buckets.label("project:atlas")).to_be(nil)
end)

test("Forge sidebar buckets: last updated falls back to creation, created never looks at updates", function()
	local now = wall(2026, 10, 7, 12, 0)
	local long_ago = now - 40 * 86400
	expect(Buckets.of("updated", { created = long_ago }, now)).to_be("older")
	expect(Buckets.of("updated", { created = long_ago, updated = now }, now)).to_be("today")
	expect(Buckets.of("created", { created = long_ago, updated = now }, now)).to_be("older")
	expect(Buckets.of("status", { created = long_ago, status = "working" }, now)).to_be("working")
	-- Last updated alone starts with its older buckets and the shelf folded.
	expect(table.concat(Buckets.folded_at_first("updated"), ",")).to_be("updated:last-7-days,updated:older")
	expect(#Buckets.folded_at_first("created") + #Buckets.folded_at_first("status")).to_be(0)
	expect(`{Buckets.archived_folded("updated")} {Buckets.archived_folded("created")} {Buckets.archived_folded("status")}`).to_be("true false false")
end)

local function settle(app: any)
	app:frames(40)
end

local function open(): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 900)
	settle(app)
	app:command("forge_sidebar_stub.days")
	settle(app)
	return app
end

-- The sidebar's rows, top to bottom: each button's label.
local function rows(app: any): { string }
	local found: { { y: number, label: string } } = {}
	for line in app:tree(SIDE):gmatch("[^\n]+") do
		local label = line:match(' button "([^"]*)"')
		local y = line:match(" %-?%d+,(%-?%d+) ")
		if label and y and not line:find(" hidden", 1, true) then
			table.insert(found, { y = tonumber(y) :: number, label = label })
		end
	end
	table.sort(found, function(a, b): boolean
		return a.y < b.y
	end)
	local out: { string } = {}
	for _, f in found do
		table.insert(out, f.label)
	end
	return out
end
-- Those of `names` among the rows, in the order they stand.
local function standing(app: any, names: { string }): string
	local out: { string } = {}
	for _, label in rows(app) do
		if table.find(names, label) then
			table.insert(out, label)
		end
	end
	return table.concat(out, ",")
end

local BUCKETS = { "Today", "Yesterday", "Last 7 days", "Older", "Needs attention", "Working", "Unread", "Done" }
local SESSIONS = { "Fix the build", "Write the docs", "Tidy the tests", "Ship the release", "Answer the review" }
local ALL = table.clone(BUCKETS)
table.move(SESSIONS, 1, #SESSIONS, #ALL + 1, ALL)

test("Forge sidebar buckets: Last updated files sessions by the day they last moved", function()
	local app = open()
	app:set_state(ORGANIZE, { "updated" })
	settle(app)
	expect(standing(app, ALL)).to_be("Today,Fix the build,Write the docs,Yesterday,Tidy the tests,Last 7 days,Ship the release,Older,Answer the review")
	-- No project or device groups, and the title counts the sessions.
	expect(app:has(`{SIDE} >> role:button "Atlas"`)).to_be(false)
	expect(app:has(`{SIDE} >> role:button "MacBook Pro"`)).to_be(false)
	expect(app:tree(SIDE)).to_contain("Sessions")
end)

test("Forge sidebar buckets: Created files them by the day they were made", function()
	local app = open()
	app:set_state(ORGANIZE, { "created" })
	settle(app)
	-- (Write the docs moved today, and was made ten days ago.)
	expect(standing(app, ALL)).to_be("Today,Fix the build,Yesterday,Tidy the tests,Last 7 days,Ship the release,Older,Write the docs,Answer the review")
end)

test("Forge sidebar buckets: Status files them by what they need, an empty bucket not drawn, the sort ordering each one's rows", function()
	local app = open()
	app:set_state(ORGANIZE, { "status" })
	settle(app)
	-- (None finished unseen: no Unread.)
	expect(standing(app, ALL)).to_be("Needs attention,Ship the release,Working,Fix the build,Done,Write the docs,Tidy the tests,Answer the review")
	app:set_state(`{KEY}shell_sidebar_sort`, "created")
	settle(app)
	expect(standing(app, ALL)).to_be("Needs attention,Ship the release,Working,Fix the build,Done,Tidy the tests,Write the docs,Answer the review")
	-- Fix the build finishes: unread, and nothing working.
	app:command("finish")
	settle(app)
	expect(standing(app, ALL)).to_be("Needs attention,Ship the release,Unread,Fix the build,Done,Tidy the tests,Write the docs,Answer the review")
end)

test("Forge sidebar buckets: a bucket shows every session, with no Show more", function()
	local app = open()
	app:command("forge_sidebar_stub.many")
	app:set_state(ORGANIZE, { "updated" })
	settle(app)
	local labels = rows(app)
	for i = 1, 8 do
		expect(`More {i}: {table.find(labels, `More {i}`) ~= nil}`).to_be(`More {i}: true`)
	end
	expect(app:has(".group-pager")).to_be(false)
	-- (By project, the same sessions page.)
	app:set_state(ORGANIZE, { "project" })
	settle(app)
	expect(app:has(".group-pager")).to_be(true)
end)

test("Forge sidebar buckets: chosen from the menu, Last updated opens on Today and Yesterday with the Archived shelf folded; chosen again, what's open stays", function()
	local app = open()
	app:set_state(`{KEY}shell_sidebar_show_archived`, true)
	app:set_state(ORGANIZE, {})
	settle(app)
	expect(table.find(rows(app), "Old experiment") ~= nil).to_be(true)
	app:click(`{SIDE} >> role:button "Sidebar view options"`)
	settle(app)
	-- The three, after the levels and None.
	expect(app:has("#sidebar-forge-organize-updated")).to_be(true)
	expect(app:has("#sidebar-forge-organize-created")).to_be(true)
	expect(app:tree("#sidebar-forge-organize-status")).to_contain("Status")
	app:click("#sidebar-forge-organize-updated")
	settle(app)
	expect(table.concat((app:state(ORGANIZE) :: any) or {}, ",")).to_be("updated")
	expect(app:tree("#sidebar-forge-organize-updated")).to_contain("checked")
	-- Folded: their headers there, their sessions not (one asking still
	-- shows, as in any folded group).
	expect(standing(app, ALL)).to_be("Today,Fix the build,Write the docs,Yesterday,Tidy the tests,Last 7 days,Ship the release,Older")
	expect(table.find(rows(app), "Old experiment")).to_be(nil)
	-- Older opened; Last updated picked again: still open.
	app:key("Escape")
	settle(app)
	app:click(`{SIDE} >> role:button "Older"`)
	settle(app)
	expect(standing(app, { "Older", "Answer the review" })).to_be("Older,Answer the review")
	app:click(`{SIDE} >> role:button "Sidebar view options"`)
	settle(app)
	app:click("#sidebar-forge-organize-updated")
	settle(app)
	expect(standing(app, { "Older", "Answer the review" })).to_be("Older,Answer the review")
	-- Another grouping, then back: folded again.
	app:click("#sidebar-forge-organize-status")
	settle(app)
	expect(table.concat((app:state(ORGANIZE) :: any) or {}, ",")).to_be("status")
	expect(standing(app, { "Done", "Answer the review" })).to_be("Done,Answer the review")
	app:click("#sidebar-forge-organize-updated")
	settle(app)
	expect(standing(app, { "Older", "Answer the review" })).to_be("Older")
	-- A level's row leaves the buckets.
	app:click('role:checkbox "By project"')
	settle(app)
	expect(table.concat((app:state(ORGANIZE) :: any) or {}, ",")).to_be("project")
	expect(app:has(`{SIDE} >> role:button "Atlas"`)).to_be(true)
end)

test("Forge sidebar buckets: as its rail, a tile for each bucket", function()
	-- (The sidebar alone, open and as its rail: ui/sidebar_fixture.luau.)
	local app = mount("sidebar_fixture.luau")
	app:resize(600, 900)
	app:set_state("test_sidebar_organize", { "status" })
	settle(app)
	local tiles: { string } = {}
	for line in app:tree("#rail"):gmatch("[^\n]+") do
		local label = line:match(' button "([^"]*)"')
		if label and table.find(BUCKETS, label) then
			table.insert(tiles, label)
		end
	end
	expect(table.concat(tiles, ",")).to_be("Needs attention,Working,Done")
	expect(app:has('#rail >> role:button "Atlas"')).to_be(false)
end)
