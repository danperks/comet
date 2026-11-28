-- Forge (sidebar-location): Show's Location is two switches, Workspace and
-- Machine. A row's location line names its project, its device, both (until
-- changed) or neither, with what its group already says left out as
-- before; with neither, the line is gone and the row a line tall. The panel
-- home's rows follow, and `Location` (what the rest reads) is on while
-- either shows. On the shell in ui/shell_fixture.luau.

local SIDE = "#shell-sidebar"
local PANEL = "#panel-home-side-list"
local KEY = "screens/shell/sidebar.luau::"
local WORKSPACE = `{KEY}forge_sidebar_show_workspace`
local MACHINE = `{KEY}forge_sidebar_show_machine`
local LOCATION = `{KEY}shell_sidebar_show_location`

local function settle(app: any)
	app:frames(40)
end

local function open(organize: any): any
	local app = mount("shell_fixture.luau")
	app:resize(1402, 1000)
	settle(app)
	app:set_state(`{KEY}shell_sidebar_compact`, false)
	app:set_state(`{KEY}shell_sidebar_organize`, organize)
	-- (No project tile: its initial among a row's words.)
	app:set_state(`{KEY}shell_sidebar_show_project_icon`, false)
	settle(app)
	return app
end

-- A row under `scope`, by its label: its height, and its words but its
-- title and its corner's time.
local function row(app: any, scope: string, label: string, title: string?): (number, string)
	local tree = app:tree(`{scope} >> role:button "{label}"`)
	local h: number? = nil
	local words: { string } = {}
	for line in tree:gmatch("[^\n]+") do
		if h == nil then
			h = tonumber(line:match(" %-?%d+,%-?%d+ %d+x(%d+)"))
		end
		local text = line:match(' text "([^"]*)"')
		local hidden = line:find(" hidden", 1, true) ~= nil
		if text and not hidden and text ~= (title or label) and text ~= "now" and not text:match("^%d+[smhdw]$") then
			table.insert(words, text)
		end
	end
	return h or 0, table.concat(words, "|")
end
local function says(app: any): string
	local _, words = row(app, SIDE, "Tidy the tests")
	return words
end

test("Forge sidebar location: Workspace and Machine show alone or together", function()
	local app = open({})
	expect(`{app:state(WORKSPACE)} {app:state(MACHINE)}`).to_be("true true")
	expect(says(app)).to_be("Atlas · MacBook Pro")
	local tall = row(app, SIDE, "Tidy the tests")
	app:set_state(WORKSPACE, false)
	settle(app)
	expect(says(app)).to_be("MacBook Pro")
	expect(app:state(LOCATION)).to_be(true)
	app:set_state(WORKSPACE, true)
	app:set_state(MACHINE, false)
	settle(app)
	expect(says(app)).to_be("Atlas")
	-- (Its branch still follows where it runs.)
	local _, docs = row(app, SIDE, "Write the docs")
	expect(docs).to_be("Atlas · docs")
	-- Neither: no line, and the row a line tall. Location is off.
	app:set_state(WORKSPACE, false)
	settle(app)
	expect(says(app)).to_be("")
	local short = row(app, SIDE, "Tidy the tests")
	expect(short < tall).to_be(true)
	expect(app:state(LOCATION)).to_be(false)
	-- One back on: Location with it.
	app:set_state(MACHINE, true)
	settle(app)
	expect(says(app)).to_be("MacBook Pro")
	expect(app:state(LOCATION)).to_be(true)
end)

test("Forge sidebar location: what the group says is still left out", function()
	local app = open({ "project" })
	expect(says(app)).to_be("MacBook Pro")
	app:set_state(WORKSPACE, false)
	settle(app)
	expect(says(app)).to_be("MacBook Pro")
	app:set_state(MACHINE, false)
	settle(app)
	expect(says(app)).to_be("")
	app:set_state(WORKSPACE, true)
	app:set_state(`{KEY}shell_sidebar_organize`, { "device" })
	settle(app)
	expect(says(app)).to_be("Atlas")
end)

test("Forge sidebar location: Location turned off from elsewhere is both off, and on, both on", function()
	local app = open({})
	app:set_state(LOCATION, false)
	settle(app)
	expect(`{app:state(WORKSPACE)} {app:state(MACHINE)}`).to_be("false false")
	expect(says(app)).to_be("")
	app:set_state(LOCATION, true)
	settle(app)
	expect(`{app:state(WORKSPACE)} {app:state(MACHINE)}`).to_be("true true")
	expect(says(app)).to_be("Atlas · MacBook Pro")
end)

test("Forge sidebar location: the view menu has the two switches where Location was", function()
	local app = open({})
	app:click(`{SIDE} >> role:button "Sidebar view options"`)
	settle(app)
	expect(app:has('role:checkbox "Location"')).to_be(false)
	expect(app:tree('role:checkbox "Workspace"')).to_contain(" checked")
	expect(app:tree('role:checkbox "Machine"')).to_contain(" checked")
	-- Each toggles alone; the menu stays open for the next.
	app:click('role:checkbox "Workspace"')
	settle(app)
	expect(`{app:state(WORKSPACE)} {app:state(MACHINE)}`).to_be("false true")
	expect(app:tree('role:checkbox "Workspace"')).to_contain("unchecked")
	expect(says(app)).to_be("MacBook Pro")
	app:click('role:checkbox "Machine"')
	settle(app)
	expect(`{app:state(WORKSPACE)} {app:state(MACHINE)}`).to_be("false false")
	expect(says(app)).to_be("")
end)

test("Forge sidebar location: the panel home's rows follow", function()
	local app = open({})
	app:command("side_chats")
	app:frames(5)
	app:click(`{SIDE} >> role:button "Fix the build"`)
	app:frames(20)
	app:click('#titlebar >> role:button "Panel"')
	expect(app:wait(PANEL, { timeout_ms = 15000 })).to_be(true)
	settle(app)
	local function panel(): string
		local _, words = row(app, PANEL, "Open side chat Look into the flake", "Look into the flake")
		return words
	end
	expect(panel()).to_be(says(app))
	app:set_state(WORKSPACE, false)
	settle(app)
	expect(says(app)).to_be("MacBook Pro")
	expect(panel()).to_be("MacBook Pro")
	app:set_state(MACHINE, false)
	settle(app)
	expect(panel()).to_be("")
end)
