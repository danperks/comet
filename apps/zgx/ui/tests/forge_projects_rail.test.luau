-- Forge (`sidebar-rail`): the sidebar's Projects row and its panel
-- (screens/shell/forge_projects_rail): the rules on their own
-- (forge_projects_rail_rules), then the row on the shell in
-- ui/shell_fixture.luau, the view's "Project filter" on.
--
-- As the old desktop's tests state it (crates/ui shell/projects_flyout.rs):
-- machines list their projects newest activity first; machines come first,
-- then servers, then cloud; a long row folds its tail into a count; and
-- clicking Projects expands the panel in place, where its chips act.

local Rules = require("../screens/shell/forge_projects_rail_rules")

local DAY = 86400
local NOW = 1_790_000_000

local function ids(list: { any }): string
	local out = {}
	for _, item in list do
		table.insert(out, item.id)
	end
	return table.concat(out, " ")
end

test("Projects rail rules: machines list their projects newest activity first", function()
	local devices = {
		{ id = "local", name = "Laptop", platform = "macos", here = true, online = true },
		{ id = "vps", name = "VPS", platform = "linux", here = false, online = true },
		{ id = "phone", name = "Phone", platform = "ios", here = false, online = true },
	}
	local projects = {
		{ id = "old", name = "old", device = "local", path = "/w/old", created = NOW - 9 * DAY },
		{ id = "fresh", name = "fresh", device = "local", path = "/w/fresh", created = NOW - 5 * DAY },
		{ id = "busy", name = "busy", device = "local", path = "/w/busy", created = NOW - 8 * DAY },
		{ id = "remote", name = "remote", device = "vps", path = "/w/remote", created = NOW },
	}
	local chats = { { id = "c", project = "busy", created = NOW - 3 * DAY, updated = NOW } }
	local rows = Rules.rows(devices :: any, projects, chats, "busy", nil)
	-- This machine first, phones left out.
	expect(ids(rows)).to_be("local vps")
	expect(ids(rows[1].projects)).to_be("busy fresh old")
	expect(#rows[2].projects).to_be(1)
	expect(rows[1].projects[1].selected).to_be(true)
	expect(rows[1].projects[2].selected).to_be(false)
	expect(rows[1].badge).to_be("mac")
	expect(rows[2].badge).to_be(nil)
	expect(rows[1].online and rows[2].online).to_be(true)
	-- The machine the Machines page is on is marked.
	expect(Rules.rows(devices :: any, projects, chats, nil, "vps")[2].selected).to_be(true)
	expect(Rules.rows(devices :: any, projects, chats, nil, "vps")[1].projects[1].selected).to_be(false)
end)

test("Projects rail rules: machines come first, then servers, then cloud", function()
	local devices = {
		{ id = "cloud", name = "Cloud", platform = "cloud", here = false, online = false },
		{ id = "srv", name = "Alpha server", platform = "linux", here = false, online = false },
		{ id = "mbp", name = "Zed's MacBook", platform = "macos", here = false, online = false },
		{ id = "local", name = "This one", platform = "macos", here = true, online = true },
		{ id = "pc", name = "Desk", platform = "windows", here = false, online = false },
	}
	expect(ids(Rules.rows(devices :: any, {}, {}, nil, nil))).to_be("local pc mbp srv cloud")
	-- An online server still comes after the machines away.
	devices[2].online = true
	expect(ids(Rules.rows(devices :: any, {}, {}, nil, nil))).to_be("local pc mbp srv cloud")
end)

test("Projects rail rules: a repository checked out twice on a machine is one chip, named and filtered as the sidebar's project", function()
	local devices = { { id = "local", name = "Laptop", platform = "macos", here = true, online = true }, { id = "vps", name = "VPS", platform = "linux", here = false, online = true } }
	local projects = {
		{ id = "first", name = "Zeron", device = "vps", path = "/w/zeron", repository = "r", created = NOW - 9 * DAY },
		{ id = "second", name = "zeron-2", device = "local", path = "/w/zeron-2", repository = "r", created = NOW - 2 * DAY },
		{ id = "third", name = "zeron-3", device = "local", path = "/w/zeron-3", repository = "r", created = NOW - DAY },
		{ id = "solo", name = "Solo", device = "local", path = "/w/solo", created = NOW - 4 * DAY },
	}
	local rows = Rules.rows(devices :: any, projects, {}, "first", nil)
	-- The newest checkout here stands for the repository on this machine;
	-- its name and its filter are the oldest checkout's, wherever that is.
	expect(ids(rows[1].projects)).to_be("third solo")
	local chip = rows[1].projects[1]
	expect(`{chip.key} {chip.label} {tostring(chip.selected)}`).to_be("first Zeron true")
	expect(rows[1].projects[2].key).to_be("solo")
	expect(ids(rows[2].projects)).to_be("first")
end)

test("Projects rail rules: a long row folds its tail into a count", function()
	local function chips(n: number): { any }
		local out = {}
		for i = 1, n do
			out[i] = { id = `s{i}`, key = `s{i}`, label = `s{i}`, selected = false }
		end
		return out
	end
	local shown, hidden = Rules.visible(chips(3), 3)
	expect(`{#shown} {hidden}`).to_be("3 0")
	-- The count takes a slot.
	shown, hidden = Rules.visible(chips(7), 4)
	expect(`{#shown} {hidden}`).to_be("3 4")
	expect(ids(shown)).to_be("s1 s2 s3")
	-- A default-width sidebar fits five slots.
	expect(Rules.capacity(264) >= 5).to_be(true)
	expect(Rules.capacity(0)).to_be(1)
end)

-- ── the row ────────────────────────────────────────────────────────────────

local SIDE = "#shell-sidebar"
local KEY = "screens/shell/sidebar.luau::"

local function open(): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 800)
	app:frames(30)
	expect(app:error()).to_be_nil()
	app:set_state(`{KEY}shell_sidebar_show_project_filter`, true)
	app:frames(20)
	return app
end

-- A node's top, from the tree's line for it ("x,y wxh").
local function top(app: any, target: string): number
	local line = string.match(app:tree(target), "[^\n]+") or ""
	local y = string.match(line, "%d+,(%d+) %d+x%d+")
	return tonumber(y) or -1
end
local function bottom(app: any, target: string): number
	local line = string.match(app:tree(target), "[^\n]+") or ""
	local y, h = string.match(line, "%d+,(%d+) %d+x(%d+)")
	return (tonumber(y) or -1) + (tonumber(h) or 0)
end

test("Projects rail: the row shows with the view's Project filter, and not without", function()
	local app = mount("shell_fixture.luau")
	app:resize(1200, 800)
	app:frames(30)
	expect(app:has("#projects-rail-row")).to_be(false)
	app:set_state(`{KEY}shell_sidebar_show_project_filter`, true)
	app:frames(20)
	expect(app:has(`{SIDE} >> #projects-rail-row >> "Projects"`)).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("Projects rail: clicking Projects expands the panel in place, and its chips act", function()
	local app = open()
	-- Collapsed at rest.
	expect(app:has("#projects-flyout")).to_be(false)
	local before = top(app, "#projects-rail-row")

	app:click("#projects-rail-row")
	app:frames(20)
	-- In flow under the row, not floating over it; the row itself stays put.
	expect(app:has("#projects-flyout")).to_be(true)
	expect(top(app, "#projects-flyout") >= bottom(app, "#projects-rail-row")).to_be(true)
	expect(top(app, "#projects-rail-row")).to_be(before)
	expect(top(app, `{SIDE} >> role:button "Fix the build"`) >= bottom(app, "#projects-flyout")).to_be(true)
	-- Each machine, with its projects as chips.
	expect(app:has('#projects-machine-mac >> "MacBook Pro"')).to_be(true)
	expect(app:has('#projects-machine-box >> "devbox"')).to_be(true)
	expect(app:has("#projects-machine-mac-row >> #projects-chip-atlas")).to_be(true)
	expect(app:has("#projects-machine-box-row >> #projects-chip-borealis")).to_be(true)

	-- A chip narrows the list to its project, and leaves the panel open.
	app:click("#projects-chip-borealis")
	app:frames(30)
	expect(app:state("shell_sidebar_project")).to_be("borealis")
	expect(app:has(`{SIDE} >> role:button "Ship the release"`)).to_be(true)
	expect(app:has(`{SIDE} >> role:button "Fix the build"`)).to_be(false)
	expect(app:has("#projects-flyout")).to_be(true)
	-- The row says which.
	expect(app:has('#projects-rail-row >> "Borealis"')).to_be(true)
	-- The chip again: every project.
	app:click("#projects-chip-borealis")
	app:frames(30)
	expect(app:state("shell_sidebar_project")).to_be(nil)
	expect(app:has(`{SIDE} >> role:button "Fix the build"`)).to_be(true)
	expect(app:has('#projects-rail-row >> "Projects"')).to_be(true)

	-- A machine's name opens it on the Machines page.
	app:click("#projects-machine-box")
	expect(app:wait("#machines", { timeout_ms = 15000 })).to_be(true)
	app:frames(20)
	expect(app:state("shell_route_path")).to_be("/machines/box")
	app:key("Escape")
	app:frames(30)
	expect(app:has("#machines")).to_be(false)

	-- A second click on the row collapses it.
	expect(app:has("#projects-flyout")).to_be(true)
	app:click("#projects-rail-row")
	app:frames(20)
	expect(app:has("#projects-flyout")).to_be(false)

	-- The search button opens the project menu without expanding.
	app:click("#projects-rail-search")
	app:frames(30)
	expect(app:wait('~"New project"', { timeout_ms = 2000 })).to_be(true)
	expect(app:has('role:option "B Borealis"')).to_be(true)
	expect(app:has("#projects-flyout")).to_be(false)
	-- … and what's picked there narrows the list the same way.
	app:click('role:option "B Borealis"')
	app:frames(30)
	expect(app:state("shell_sidebar_project")).to_be("borealis")
	expect(app:has('#projects-rail-row >> "Borealis"')).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("Projects rail: a machine with more projects than fit folds the rest behind a count, which opens the machine", function()
	local app = open()
	app:command("many_empty_projects")
	app:frames(30)
	app:click("#projects-rail-row")
	app:frames(30)
	local chips = app:count("#projects-machine-mac-row >> .projects-chip")
	expect(chips >= 3).to_be(true)
	expect(chips < 20).to_be(true)
	expect(app:count("#projects-machine-mac-row >> .projects-more")).to_be(1)
	app:click("#projects-machine-more-mac")
	expect(app:wait("#machines", { timeout_ms = 15000 })).to_be(true)
	expect(app:state("shell_route_path")).to_be("/machines/mac")
	expect(app:error()).to_be_nil()
end)
