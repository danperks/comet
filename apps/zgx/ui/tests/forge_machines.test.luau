-- Forge (`machines`): the Machines page (screens/machines): its rules on
-- their own (screens/machines/rules), then the page on the shell in
-- ui/shell_fixture.luau. A machine's vitals are answered by
-- ui/forge_machines_stub.luau (what was asked is
-- `forge_machines_stub_calls`, each terminal started
-- `forge_machines_stub_terminals`), its screen by ui/screen_stub.luau
-- (`screen_stub_calls`).
--
-- As the old desktop's tests state it (crates/ui shell/machines.rs,
-- host_charts.rs, machine_tools.rs): this machine first, then the ones
-- online, then by name; a phone is no machine; a machine is asked only
-- while the page shows it; another range starts the chart over; an old
-- engine is told from one that can't be reached; and the tools are the
-- page's machine's.

local Rules = require("../screens/machines/rules")

-- ── the rules ──────────────────────────────────────────────────────────────

local function dev(id: string, name: string, platform: string, here: boolean, online: boolean?): any
	return { id = id, name = name, platform = platform, here = here, online = online }
end
local function chat(id: string, project: string?, device: string, status: string?, updated: number, harness: string?): any
	return { id = id, title = id, project = project, device = device, status = status, updated = updated, created = updated, harness = harness }
end
local function ids(list: { any }): string
	local out = {}
	for _, item in list do
		table.insert(out, item.id)
	end
	return table.concat(out, " ")
end

test("Machines rules: this machine first, then the ones online, then by name; phones and the web are no machines", function()
	local list = Rules.machines({
		dev("z", "zeta", "linux", false, true),
		dev("phone", "iPhone", "ios", false, true),
		dev("off", "Alpha", "macos", false, false),
		dev("web", "Browser", "web", false, true),
		dev("me", "Studio", "macos", true, true),
		dev("b2", "beta", "windows", false, true),
		dev("b1", "Beta", "linux", false, true),
		dev("tab", "Tablet", "android", false, true),
	})
	expect(ids(list)).to_be("me b1 b2 z off")
	-- (Only a stale heartbeat is away, as the rest of the app reads it.)
	expect(Rules.online(dev("a", "a", "linux", false, nil))).to_be(true)
	expect(Rules.online(dev("a", "a", "linux", false, false))).to_be(false)
	expect(Rules.online(dev("a", "a", "linux", true, false))).to_be(true)
	expect(Rules.online({ id = "a", name = "a", platform = "linux", here = false, seen = 1 })).to_be(false)
	expect(Rules.platform_icon("macos")).to_be("laptop")
	expect(Rules.platform_icon("linux")).to_be("remote-server")
	expect(Rules.platform_icon("cloud")).to_be("cloud")
	expect(Rules.local_badge("macos")).to_be("mac")
	expect(Rules.local_badge("windows")).to_be("pc")
	expect(Rules.local_badge("linux")).to_be("device")
end)

test("Machines rules: a machine's sessions are counted by what they're doing, and its projects say who needs you", function()
	local chats = {
		chat("w1", "p1", "m", "working", 10, "claude"),
		chat("w2", "p1", "m", "waiting", 20, "claude"),
		chat("i1", "p1", "m", "input", 30, "codex"),
		chat("a1", "p2", "m", "approval", 40, "claude"),
		chat("f1", "p2", "m", "failed", 50, "codex"),
		chat("d1", nil, "m", "done", 60, "claude"),
		chat("r1", "p3", "m", nil, 70, nil),
		chat("x1", "p1", "other", "working", 80, "claude"),
	}
	local mine = Rules.chats_on(chats, "m")
	expect(#mine).to_be(7)
	local c = Rules.count(mine)
	expect(`{c.working} {c.awaiting} {c.errored} {c.completed} {c.idle} {c.total} {c.live}`).to_be("2 2 1 1 1 7 4")

	local rows = Rules.project_rows({
		{ id = "p1", name = "One", device = "m", path = "/Users/ada/src/one/", git = true },
		{ id = "p2", name = "Two", device = "m", path = "/srv/two", git = false },
		{ id = "p3", name = "Three", device = "m", path = "three", git = false },
	}, mine)
	-- (Someone waiting on you is said before one merely working.)
	expect(`{rows[1].sessions} {rows[1].attention} {rows[1].path_label}`).to_be("3 awaiting src/one")
	expect(`{rows[2].sessions} {rows[2].attention} {rows[2].path_label}`).to_be("2 awaiting srv/two")
	expect(`{rows[3].sessions} {rows[3].attention} {rows[3].path_label}`).to_be("1 nil three")

	-- Its agents, the most used first, then by name.
	local mix = Rules.harness_mix(mine)
	expect(`{mix[1].harness}:{mix[1].count} {mix[2].harness}:{mix[2].count}`).to_be("claude:4 codex:2")
	expect(#mix).to_be(2)

	-- Its sessions to jump into: the ones that need you, then the ones
	-- working, then the rest, the latest first in each.
	expect(ids(Rules.recent(mine))).to_be("a1 i1 w2 w1 r1 d1 f1")
	expect(ids(Rules.recent(mine, 2))).to_be("a1 i1")
end)

test("Machines rules: a chart is seeded by the machine's history and grows by each reading; another range starts it over", function()
	local feed = Rules.feed()
	expect(`{feed.status} {feed.range} {#feed.points}`).to_be("waiting 5m 0")
	-- A reading before the history lands is kept after it.
	feed = Rules.apply_sample(feed, { t = 100_000, cpu = 0.5 })
	expect(`{feed.status} {#feed.points}`).to_be("live 1")
	feed = Rules.seed(feed, "5m", { step = 5_000, points = { { t = 80_000, cpu = 0.1 }, { t = 85_000, cpu = 0.2 }, { t = 100_000, cpu = 0.3 } } })
	expect(#feed.points).to_be(3)
	expect(feed.step).to_be(5_000)
	-- A reading sooner than a step after the last is the latest, and no new
	-- point; one a step on is.
	feed = Rules.apply_sample(feed, { t = 102_000, cpu = 0.6 })
	expect(`{#feed.points} {(feed.latest :: any).cpu}`).to_be("3 0.6")
	feed = Rules.apply_sample(feed, { t = 105_000, cpu = 0.7 })
	expect(#feed.points).to_be(4)
	-- What's older than the range falls off.
	feed = Rules.apply_sample(feed, { t = 80_000 + 5 * 60_000 + 1, cpu = 0.8 })
	expect(feed.points[1].t).to_be(85_000)
	-- A history for a range no longer shown is dropped.
	expect(Rules.seed(feed, "1h", { step = 30_000, points = {} })).to_be(feed)
	-- Another range: the chart starts over, the latest reading kept.
	local hour = Rules.reset_range(feed, "1h")
	expect(`{hour.range} {#hour.points} {hour.status} {(hour.latest :: any).cpu}`).to_be("1h 0 live 0.8")
	expect(Rules.reset_range(hour, "1h")).to_be(hour)
	expect(Rules.default_step("24h")).to_be(60_000)
end)

test("Machines rules: an engine with no metrics is told from one that can't be reached, and a live chart survives a missed beat", function()
	expect(Rules.apply_error(Rules.feed(), "unsupported").status).to_be("unsupported")
	expect(Rules.apply_error(Rules.feed(), "offline").status).to_be("unreachable")
	expect(Rules.apply_error(Rules.feed(), "failed").status).to_be("unreachable")
	local live = Rules.apply_sample(Rules.feed(), { t = 1_000, cpu = 0.5 })
	expect(Rules.apply_error(live, "offline")).to_be(live)
	-- … and a reading after a failure is live again.
	expect(Rules.apply_sample(Rules.apply_error(Rules.feed(), "offline"), { t = 1_000, cpu = 0.5 }).status).to_be("live")
end)

test("Machines rules: a chart's line breaks where readings are missing for long, and runs through a short gap", function()
	local feed = Rules.feed()
	local points = {}
	-- A reading every 5 s for a minute, then nothing for a minute, then one
	-- after a gap of two steps, then the last.
	for i = 0, 12 do
		table.insert(points, { t = 1_000_000 + i * 5_000, cpu = 0.5 })
	end
	table.insert(points, { t = 1_120_000, cpu = 0.2 })
	table.insert(points, { t = 1_130_000, cpu = 0.4 })
	feed = Rules.seed(feed, "5m", { step = 5_000, points = points })
	local s = Rules.series(feed, Rules.PICK.cpu)
	expect(#s.values).to_be(60)
	expect(#s.times).to_be(60)
	local function at(t: number): any
		for i, time in s.times do
			if math.abs(time - t) < 1 then
				return s.values[i]
			end
		end
		return "none"
	end
	expect(at(1_060_000)).to_be(0.5)
	-- (The minute with nothing: no line through it.)
	expect(at(1_090_000)).to_be(false)
	expect(at(1_120_000)).to_be(0.2)
	-- (Two steps apart: drawn through, halfway between.)
	expect(math.abs(at(1_125_000) - 0.3) < 1e-9).to_be(true)
	expect(at(1_130_000)).to_be(0.4)
	expect(s.peak).to_be(0.5)
	expect(s.drawn).to_be(16)
	-- What a machine doesn't measure draws nothing.
	expect(Rules.series(feed, Rules.PICK.memory).drawn).to_be(0)
end)

test("Machines rules: sizes, rates, shares and uptimes read as a person says them", function()
	expect(Rules.bytes(512)).to_be("512 B")
	expect(Rules.bytes(1536)).to_be("1.5 KB")
	expect(Rules.bytes(16 * 1024 * 1024 * 1024)).to_be("16.0 GB")
	expect(Rules.bps(2048)).to_be("2.0 KB/s")
	expect(Rules.percent(0.256)).to_be("26%")
	expect(Rules.ratio(1, 4)).to_be(0.25)
	expect(Rules.ratio(1, 0)).to_be(nil)
	expect(Rules.ratio(nil, 4)).to_be(nil)
	expect(Rules.uptime(42)).to_be("42s")
	expect(Rules.uptime(3 * 60)).to_be("3m")
	expect(Rules.uptime(3 * 3600 + 5 * 60)).to_be("3h 5m")
	expect(Rules.uptime(2 * 86400 + 4 * 3600 + 59)).to_be("2d 4h")
	expect(Rules.path_label("/")).to_be("")
	expect(Rules.path_label("C:\\work\\atlas")).to_be("work/atlas")
	local axis = Rules.rate_axis(3 * 1024 * 1024)
	expect(`{axis.unit} {axis.scale}`).to_be(`MB/s {1024 * 1024}`)
end)

-- ── the page ───────────────────────────────────────────────────────────────

local LIST = "#machines-list"

local function asked(app: any): { string }
	return (app:state("forge_machines_stub_calls") :: any) or {}
end
local function screens(app: any): { string }
	return (app:state("screen_stub_calls") :: any) or {}
end
local function started(app: any): { string }
	return (app:state("forge_machines_stub_terminals") :: any) or {}
end
local function count(list: { string }, what: string): number
	local n = 0
	for _, item in list do
		if item == what then
			n += 1
		end
	end
	return n
end
local function starting(list: { string }, with: string): number
	local n = 0
	for _, item in list do
		if string.sub(item, 1, #with) == with then
			n += 1
		end
	end
	return n
end

-- The shell, a chat shown.
local function shell(): any
	local app = mount("shell_fixture.luau")
	app:resize(1400, 900)
	app:frames(30)
	expect(app:error()).to_be_nil()
	app:click('#shell-sidebar >> role:button "Fix the build"')
	app:frames(30)
	return app
end

-- … and the Machines page opened from the sidebar's foot.
local function page(): any
	local app = shell()
	app:click("#machines-trigger")
	expect(app:wait("#machines", { timeout_ms = 15000 })).to_be(true)
	app:frames(20)
	return app
end

local function choose(app: any, name: string)
	app:click(`{LIST} >> role:tab "{name}"`)
	app:frames(40)
end

test("Machines: a button beside Settings opens the page on this machine; Back and Esc go back where the chats were", function()
	local app = shell()
	local before = app:state("shell_route_path")
	expect(app:has("#machines")).to_be(false)
	-- Beside settings' button, at the sidebar's foot.
	expect(app:has('#shell-sidebar >> #machines-trigger')).to_be(true)
	app:click("#machines-trigger")
	expect(app:wait("#machines", { timeout_ms = 15000 })).to_be(true)
	app:frames(20)
	expect(before).to_be("/session/a1")
	expect(app:state("shell_route_path")).to_be("/machines/mac")
	-- The account's machines: this one first, named as this Mac, and shown.
	expect(app:count(`{LIST} >> .machine-row`)).to_be(2)
	expect(app:has(`{LIST} >> role:tab "MacBook Pro" >> "This Mac"`)).to_be(true)
	expect(app:has(`{LIST} >> role:tab "devbox"`)).to_be(true)
	expect(app:has('#machine-identity >> role:heading "MacBook Pro"')).to_be(true)
	expect(app:has('#machine-local-badge >> "This Mac"')).to_be(true)

	app:click(`{LIST} >> role:button "Back to chats"`)
	app:frames(30)
	expect(app:has("#machines")).to_be(false)
	expect(app:state("shell_route_path")).to_be(before)

	app:click("#machines-trigger")
	expect(app:wait("#machines", { timeout_ms = 15000 })).to_be(true)
	app:frames(20)
	app:key("Escape")
	app:frames(30)
	expect(app:has("#machines")).to_be(false)
	expect(app:state("shell_route_path")).to_be(before)
	expect(app:error()).to_be_nil()
end)

test("Machines: the machine last shown is the one the button opens, and one step back is the chats whichever were looked at", function()
	local app = page()
	local chats = "/session/a1"
	choose(app, "devbox")
	expect(app:state("shell_route_path")).to_be("/machines/box")
	expect(app:has('#machine-identity >> role:heading "devbox"')).to_be(true)
	expect(app:has("#machine-local-badge")).to_be(false)
	choose(app, "MacBook Pro")
	choose(app, "devbox")
	-- A step back: the chats, not the machine before.
	app:command("router.back")
	app:frames(30)
	expect(app:state("shell_route_path")).to_be(chats)
	app:click("#machines-trigger")
	expect(app:wait("#machines", { timeout_ms = 15000 })).to_be(true)
	app:frames(20)
	expect(app:state("shell_route_path")).to_be("/machines/box")
	-- Settings from here stand in its place: leaving them is the chats too.
	app:click('#machines-list >> role:checkbox "Settings"')
	app:frames(30)
	expect(app:has("#settings")).to_be(true)
	expect(app:has("#machines")).to_be(false)
	app:key("Escape")
	app:frames(30)
	expect(app:state("shell_route_path")).to_be(chats)
	expect(app:error()).to_be_nil()
end)

test("Machines: a machine is asked for its history once, then every beat while the page shows it, and never once it doesn't", function()
	local app = shell()
	app:frames(120)
	-- Nothing is asked of any machine before the page shows.
	expect(#asked(app)).to_be(0)
	app:click("#machines-trigger")
	expect(app:wait("#machines", { timeout_ms = 15000 })).to_be(true)
	app:frames(10)
	-- Its history, and a reading at once: with the folder its projects are
	-- in, whose volume is measured too.
	expect(asked(app)[1]).to_be("history:mac:5m")
	expect(asked(app)[2]).to_be("metrics:mac:/work/atlas")
	-- A beat is 500 ms here (30 frames): three more in 100 frames.
	app:frames(100)
	expect(count(asked(app), "history:mac:5m")).to_be(1)
	expect(count(asked(app), "metrics:mac:/work/atlas")).to_be(4)
	-- Another machine: that one is asked, this one no more.
	choose(app, "devbox")
	app:frames(60)
	expect(count(asked(app), "history:box:5m")).to_be(1)
	expect(starting(asked(app), "metrics:box:/srv/borealis") >= 2).to_be(true)
	local mac = starting(asked(app), "metrics:mac")
	app:frames(90)
	expect(starting(asked(app), "metrics:mac")).to_be(mac)
	-- Hidden: nothing more, however long.
	app:key("Escape")
	app:frames(20)
	local n = #asked(app)
	app:frames(200)
	expect(#asked(app)).to_be(n)
	-- Shown again: its chart is still there, so only readings are asked.
	app:click("#machines-trigger")
	expect(app:wait("#machines", { timeout_ms = 15000 })).to_be(true)
	app:frames(60)
	expect(count(asked(app), "history:box:5m")).to_be(1)
	expect(#asked(app) > n).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("Machines: its vitals are charted live, each with what it reads now", function()
	local app = page()
	app:frames(40)
	for _, id in { "cpu", "memory", "storage", "network", "load" } do
		expect(`{id}: {app:has(`#machine-vital-{id} >> .machine-vital-chart`)}`).to_be(`{id}: true`)
		expect(`{id}: {app:has(`#machine-vital-{id} >> .machine-vital-note`)}`).to_be(`{id}: false`)
	end
	expect(app:has("#machine-vital-uptime")).to_be(true)
	expect(app:has('#machine-vital-storage >> "40%"')).to_be(true)
	expect(app:has('#machine-vital-storage >> "300.0 GB free · Projects volume: 60.0 GB free"')).to_be(true)
	expect(string.find(app:text("#machine-vital-cpu >> .machine-vital-detail"), "10 cores · ", 1, true)).to_be(1)
	expect(app:text("#machine-vital-uptime >> .machine-vital-value")).to_be("3d 4h")
	expect(string.find(app:text("#machine-vital-uptime >> .machine-vital-detail"), "412 processes", 1, true) ~= nil).to_be(true)
	-- Who it is, as its own engine says.
	expect(app:has('#machine-meta >> "macOS · arm64 · v0.2.140 · up 3d 4h"')).to_be(true)
	expect(app:has('#machine-host-os >> "macOS 15.5"')).to_be(true)
	expect(app:has('#machine-host-name >> "mac.local"')).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("Machines: another range asks that range's history and starts the chart over; the reading stays", function()
	local app = page()
	app:frames(40)
	local value = app:text("#machine-vital-storage >> .machine-vital-value")
	app:click('#machine-range >> "1h"')
	app:frames(40)
	expect(count(asked(app), "history:mac:1h")).to_be(1)
	expect(app:has("#machine-vital-cpu >> .machine-vital-chart")).to_be(true)
	expect(app:text("#machine-vital-storage >> .machine-vital-value")).to_be(value)
	-- The range is the page's: another machine is asked for the same one.
	choose(app, "devbox")
	expect(count(asked(app), "history:box:1h")).to_be(1)
	expect(count(asked(app), "history:box:5m")).to_be(0)
	app:click('#machine-range >> "24h"')
	app:frames(40)
	expect(count(asked(app), "history:box:24h")).to_be(1)
	-- Back on the first: its chart is for an hour, so it's asked again.
	choose(app, "MacBook Pro")
	expect(count(asked(app), "history:mac:24h")).to_be(1)
	expect(app:error()).to_be_nil()
end)

test("Machines: a machine whose Zeron has no vitals says so, one that can't be reached says that, and readings come back", function()
	local app = shell()
	app:command("forge_machines_stub.unsupported")
	app:click("#machines-trigger")
	expect(app:wait("#machines", { timeout_ms = 15000 })).to_be(true)
	app:frames(100)
	expect(app:has(`#machine-vital-cpu >> .machine-vital-note >> "This machine's Zeron doesn't report vitals yet. Update it to see them."`)).to_be(true)
	expect(app:has("#machine-vital-cpu >> .machine-vital-chart")).to_be(false)
	expect(app:text("#machine-vital-cpu >> .machine-vital-value")).to_be("—")
	-- (Its history isn't asked for again and again.)
	expect(count(asked(app), "history:mac:5m")).to_be(1)

	app:command("forge_machines_stub.offline")
	choose(app, "devbox")
	app:frames(40)
	expect(app:has(`#machine-vital-cpu >> .machine-vital-note >> "Couldn't reach this machine."`)).to_be(true)

	-- Answering again: charted.
	app:command("forge_machines_stub.ok")
	app:frames(60)
	expect(app:has("#machine-vital-cpu >> .machine-vital-chart")).to_be(true)
	expect(app:has("#machine-vital-cpu >> .machine-vital-note")).to_be(false)
	expect(app:error()).to_be_nil()
end)

test("Machines: what a machine doesn't measure has no chart and no number, and the rest still does", function()
	local app = shell()
	app:command("forge_machines_stub.bare")
	app:click("#machines-trigger")
	expect(app:wait("#machines", { timeout_ms = 15000 })).to_be(true)
	app:frames(60)
	expect(app:has("#machine-vital-cpu >> .machine-vital-chart")).to_be(true)
	expect(app:has("#machine-vital-memory >> .machine-vital-chart")).to_be(false)
	expect(app:text("#machine-vital-memory >> .machine-vital-value")).to_be("—")
	expect(app:text("#machine-vital-uptime >> .machine-vital-value")).to_be("—")
	expect(app:error()).to_be_nil()
end)

test("Machines: a machine that's offline isn't asked, and says since when", function()
	local app = shell()
	app:command("fixture.more_devices")
	app:frames(20)
	app:click("#machines-trigger")
	expect(app:wait("#machines", { timeout_ms = 15000 })).to_be(true)
	app:frames(20)
	-- Online ones before the ones away, each by name.
	expect(app:has(`{LIST} >> role:tab "Old MacBook Air" >> "Offline"`)).to_be(true)
	choose(app, "Old MacBook Air")
	app:frames(90)
	expect(starting(asked(app), "metrics:air")).to_be(0)
	expect(starting(asked(app), "history:air")).to_be(0)
	expect(app:has("#machine-offline")).to_be(true)
	expect(app:has(`#machine-vital-cpu >> .machine-vital-note >> "Couldn't reach this machine."`)).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("Machines: its sessions are counted and listed, the ones that need you first; a click opens one", function()
	local app = page()
	choose(app, "devbox")
	expect(app:has('#machine-count-awaiting >> "1"')).to_be(true)
	expect(app:has('#machine-count-working >> "0"')).to_be(true)
	expect(app:has('#machine-sessions >> "Sessions · 1 live of 2"')).to_be(true)
	app:scroll("#machine-page-scroll", 2000)
	app:frames(20)
	app:click('#machine-sessions >> role:button "Ship the release"')
	app:frames(40)
	expect(app:has("#machines")).to_be(false)
	expect(app:state("shell_route_path")).to_be("/session/b1")
	expect(app:error()).to_be_nil()
end)

test("Machines: its projects are listed, and a click starts a new chat in that project on that machine", function()
	local app = page()
	choose(app, "devbox")
	expect(app:has('#machine-projects >> role:button "Borealis"')).to_be(true)
	expect(app:has('#machine-projects >> role:button "Atlas"')).to_be(false)
	app:scroll("#machine-page-scroll", 2000)
	app:frames(20)
	app:click('#machine-projects >> role:button "Borealis"')
	app:frames(40)
	expect(app:has("#machines")).to_be(false)
	expect(app:state("shell_route_path")).to_be("/")
	expect(app:state("chat_project")).to_be("borealis")
	expect(app:state("chat_device")).to_be("box")
	expect(app:error()).to_be_nil()
end)

test("Machines tools: the thumbnail and the Screen tool are one grab of the page's machine; another machine closes it and grabs that one", function()
	local app = page()
	app:frames(30)
	-- One still, on this computer (no device named), in both places.
	expect(count(screens(app), "open:here")).to_be(1)
	expect(app:has("#machine-screen-thumbnail-picture")).to_be(true)
	expect(app:has("#machine-tools >> #screen-tab-picture")).to_be(true)
	expect(app:has('#machine-tools >> #screen-tab-header >> "MacBook Pro"')).to_be(true)
	app:frames(120)
	expect(#screens(app)).to_be(1)

	choose(app, "devbox")
	expect(count(screens(app), "close")).to_be(1)
	expect(count(screens(app), "open:box")).to_be(1)
	expect(app:has('#machine-tools >> #screen-tab-header >> "devbox"')).to_be(true)

	-- Hidden, the page's view of it closes.
	app:key("Escape")
	app:frames(30)
	expect(count(screens(app), "close")).to_be(2)
	expect(app:error()).to_be_nil()
end)

test("Machines tools: live video needs a click, and leaving the Screen tool stops it and keeps the still", function()
	local app = page()
	app:frames(30)
	app:click("#machine-tools >> #screen-tab-live")
	app:frames(20)
	app:command("screen_stub.frame")
	app:frames(20)
	expect(count(screens(app), "live:on")).to_be(1)
	expect(app:has("#machine-tools >> #screen-tab-live-badge")).to_be(true)
	app:click('#machine-tools-tabs >> role:tab "Files"')
	app:frames(30)
	expect(count(screens(app), "live:off")).to_be(1)
	expect(count(screens(app), "close")).to_be(0)
	-- The still is the thumbnail's yet; a click on it shows the Screen tool.
	expect(app:has("#machine-screen-thumbnail-picture")).to_be(true)
	app:click("#machine-screen-thumbnail")
	app:frames(30)
	expect(app:has("#machine-tools >> #screen-tab-picture")).to_be(true)
	expect(count(screens(app), "open:here")).to_be(1)
	expect(app:error()).to_be_nil()
end)

test("Machines tools: a grab that fails is a line in the thumbnail, never a picture", function()
	local app = shell()
	app:command("screen_stub.grab_sharing_off")
	app:click("#machines-trigger")
	expect(app:wait("#machines", { timeout_ms = 15000 })).to_be(true)
	app:frames(40)
	expect(app:has("#machine-screen-thumbnail-picture")).to_be(false)
	expect(app:has("#machine-screen-thumbnail-note")).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("Machines tools: Files shows the machine's project, and another of its projects when picked", function()
	local app = page()
	app:click('#machine-tools-tabs >> role:tab "Files"')
	app:frames(40)
	expect(app:has('#machine-files-project >> "Atlas"')).to_be(true)
	expect(app:has('#machine-files >> "README.md"')).to_be(true)
	choose(app, "devbox")
	expect(app:has('#machine-files-project >> "Borealis"')).to_be(true)
	expect(app:has('#machine-files-project >> "Atlas"')).to_be(false)
	expect(app:error()).to_be_nil()
end)

test("Machines tools: a terminal starts on the page's machine only by a click, in the project Files shows", function()
	local app = page()
	choose(app, "devbox")
	app:frames(60)
	-- Nothing started by showing the page.
	expect(#started(app)).to_be(0)
	app:click('#machine-tools-tabs >> role:tab "Terminal"')
	app:frames(40)
	expect(#started(app)).to_be(1)
	expect(started(app)[1]).to_be("box:borealis:/srv/borealis")
	expect(app:count("#machine-terminal-tabs >> .machine-terminal-tab")).to_be(1)
	-- Another by its button; the tab again starts none.
	app:click("#machine-terminal-new")
	app:frames(40)
	expect(#started(app)).to_be(2)
	expect(app:count("#machine-terminal-tabs >> .machine-terminal-tab")).to_be(2)
	app:click('#machine-tools-tabs >> role:tab "Screen"')
	app:frames(20)
	app:click('#machine-tools-tabs >> role:tab "Terminal"')
	app:frames(40)
	expect(#started(app)).to_be(2)
	-- Each machine has its own: this computer has none yet, and showing it
	-- starts none.
	choose(app, "MacBook Pro")
	expect(app:count("#machine-terminal-tabs >> .machine-terminal-tab")).to_be(0)
	expect(app:has('#machine-tools >> "No terminal open on this machine."')).to_be(true)
	expect(#started(app)).to_be(2)
	choose(app, "devbox")
	expect(app:count("#machine-terminal-tabs >> .machine-terminal-tab")).to_be(2)
	-- Closed, one is left.
	app:click("#machine-terminal-tabs >> .machine-terminal-close[1]")
	app:frames(40)
	expect(app:count("#machine-terminal-tabs >> .machine-terminal-tab")).to_be(1)
	expect(app:error()).to_be_nil()
end)

test("Machines tools: the column hides and shows by its button, and stays as it was left", function()
	local app = page()
	expect(app:has("#machine-tools")).to_be(true)
	app:click("#machine-tools-toggle")
	app:frames(20)
	expect(app:has("#machine-tools")).to_be(false)
	expect(app:has('#machine-tools-toggle >> "Show tools"')).to_be(true)
	-- (The still is the thumbnail's all the same.)
	expect(app:has("#machine-screen-thumbnail-picture")).to_be(true)
	choose(app, "devbox")
	expect(app:has("#machine-tools")).to_be(false)
	-- The thumbnail opens it on the screen.
	app:click("#machine-screen-thumbnail")
	app:frames(30)
	expect(app:has("#machine-tools >> #screen-tab-picture")).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("Machines: an account with no machine says so, and asks nothing", function()
	local app = shell()
	app:command("fixture.no_devices")
	app:frames(20)
	app:click("#machines-trigger")
	expect(app:wait("#machines", { timeout_ms = 15000 })).to_be(true)
	app:frames(60)
	expect(app:has('#machines >> "No machines yet"')).to_be(true)
	expect(app:has("#machine-tools")).to_be(false)
	expect(#asked(app)).to_be(0)
	expect(#screens(app)).to_be(0)
	expect(app:error()).to_be_nil()
end)
