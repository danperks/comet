-- Forge (sidebar-project-icon): where a row's project icon stands. While
-- its second line names its project (a regular row, Location and Workspace
-- on, its group not its project), the icon is by the name there, 12 points,
-- and not before the title; otherwise it leads the title as upstream has
-- it. Project icon off, nowhere. The panel home's rows follow. On the shell
-- in ui/shell_fixture.luau.

local SIDE = "#shell-sidebar"
local PANEL = "#panel-home-side-list"
local KEY = "screens/shell/sidebar.luau::"
local BY_NAME = ".forge-icon-by-name"

local function settle(app: any)
	app:frames(40)
end

local function open(compact: boolean, organize: { string }): any
	local app = mount("shell_fixture.luau")
	app:resize(1402, 1000)
	settle(app)
	app:set_state(`{KEY}shell_sidebar_compact`, compact)
	app:set_state(`{KEY}shell_sidebar_organize`, organize)
	settle(app)
	return app
end

type Box = { x: number, y: number, w: number, h: number }
local function box(line: string): Box?
	local x, y, w, h = line:match(" (%-?%d+),(%-?%d+) (%d+)x(%d+)")
	if not x then
		return nil
	end
	return { x = tonumber(x) :: number, y = tonumber(y) :: number, w = tonumber(w) :: number, h = tonumber(h) :: number }
end
-- A row's project icon (its initial's box: as tall as its tile, and inside
-- it), and the words it could stand by: the title's and the second line's.
local function row(app: any, scope: string, label: string): { icon: Box?, by_name: boolean, title: Box?, second: Box? }
	local sel = `{scope} >> role:button "{label}"`
	local out = { icon = nil :: Box?, by_name = app:count(`{sel} >> {BY_NAME}`) == 1, title = nil :: Box?, second = nil :: Box? }
	if app:count(`{sel} >> .project-icon`) == 1 then
		out.icon = box(app:tree(`{sel} >> .project-icon`):match("[^\n]+") :: string)
	end
	for line in app:tree(sel):gmatch("[^\n]+") do
		if line:find(" hidden", 1, true) then
			continue
		end
		local b = box(line)
		if line:find(` button "{label}"`, 1, true) then
			out.title = b
		elseif line:find(' text "', 1, true) and line:find(" · ", 1, true) then
			out.second = b
		end
	end
	return out
end

test("Forge sidebar project icon: a regular row's icon stands by its project's name, 12 points", function()
	local app = open(false, {})
	for _, label in { "Fix the build", "Ship the release" } do
		local r = row(app, SIDE, label)
		expect(r.by_name).to_be(true)
		local icon, second = r.icon :: Box, r.second :: Box
		expect(icon.h).to_be(12)
		-- Just left of the line's words (the name comes first), on its line.
		expect(icon.x < second.x).to_be(true)
		expect(second.x - (icon.x + icon.w) <= 10).to_be(true)
		expect(icon.y >= second.y and icon.y + icon.h <= second.y + second.h).to_be(true)
	end
	-- (A branch's glyph still leads its line: the icon after it.)
	expect(app:tree(`{SIDE} >> role:button "Fix the build"`)).to_contain("Atlas · MacBook Pro · fix/build")
	-- One a row with a project, and none before a title.
	expect(app:count(`{SIDE} >> {BY_NAME}`)).to_be(app:count(`{SIDE} >> .project-icon`))
end)

test("Forge sidebar project icon: compact, it leads the title", function()
	local app = open(true, {})
	local r = row(app, SIDE, "Fix the build")
	expect(r.by_name).to_be(false)
	local icon = r.icon :: Box
	expect(icon.h).to_be(16)
	expect(app:count(`{SIDE} >> {BY_NAME}`)).to_be(0)
end)

test("Forge sidebar project icon: a line that doesn't name the project leaves it before the title", function()
	-- Workspace off: the line is the machine alone.
	local app = open(false, {})
	app:set_state(`{KEY}forge_sidebar_show_workspace`, false)
	settle(app)
	local r = row(app, SIDE, "Ship the release")
	expect(r.by_name).to_be(false)
	expect((r.icon :: Box).h).to_be(16)
	expect(app:tree(`{SIDE} >> role:button "Ship the release"`)).to_contain('text "devbox"')
	-- Back on, by the name again.
	app:set_state(`{KEY}forge_sidebar_show_workspace`, true)
	settle(app)
	expect(row(app, SIDE, "Ship the release").by_name).to_be(true)
	-- Location off: no line of where it runs at all.
	app:set_state(`{KEY}shell_sidebar_show_location`, false)
	settle(app)
	r = row(app, SIDE, "Ship the release")
	expect(r.by_name).to_be(false)
	expect((r.icon :: Box).h).to_be(16)
end)

test("Forge sidebar project icon: under its project's header a row has none; Project icon off, none anywhere", function()
	local app = open(false, { "project" })
	expect(row(app, SIDE, "Fix the build").by_name).to_be(false)
	expect(app:count(`{SIDE} >> role:button "Fix the build" >> .project-icon`)).to_be(0)
	app:set_state(`{KEY}shell_sidebar_organize`, {})
	app:set_state(`{KEY}shell_sidebar_show_project_icon`, false)
	settle(app)
	expect(app:count(`{SIDE} >> {BY_NAME}`)).to_be(0)
	expect(app:count(`{SIDE} >> role:button "Fix the build" >> .project-icon`)).to_be(0)
end)

test("Forge sidebar project icon: the panel home's rows follow", function()
	local app = open(false, {})
	app:command("side_chats")
	app:frames(5)
	app:click(`{SIDE} >> role:button "Fix the build"`)
	app:frames(20)
	app:click('#titlebar >> role:button "Panel"')
	expect(app:wait(PANEL, { timeout_ms = 15000 })).to_be(true)
	settle(app)
	local icons = app:count(`{PANEL} >> .project-icon`)
	expect(icons > 0).to_be(true)
	expect(app:count(`{PANEL} >> {BY_NAME}`)).to_be(icons)
	app:set_state(`{KEY}shell_sidebar_compact`, true)
	settle(app)
	expect(app:count(`{PANEL} >> {BY_NAME}`)).to_be(0)
	expect(app:count(`{PANEL} >> .project-icon`)).to_be(icons)
end)
