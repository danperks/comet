-- Forge (sidebar-activity): Show's "Last active" hides or shows how long
-- ago a session moved (the "2h" in its row's corner). Off, a session in a
-- state still shows it there, and Archive is still under the pointer. On
-- until changed; the panel home's rows follow. (The fork called the switch
-- Activity, which here is the Activity view's name.) On the shell in
-- ui/shell_fixture.luau.

local SIDE = "#shell-sidebar"
local PANEL = "#panel-home-side-list"
local KEY = "screens/shell/sidebar.luau::"
local ACTIVITY = `{KEY}forge_sidebar_show_activity`

local function settle(app: any)
	app:frames(40)
end

local function open(): any
	local app = mount("shell_fixture.luau")
	app:resize(1402, 1000)
	settle(app)
	return app
end

-- A row's time, as its corner shows it: nil, none showing.
local function time_of(app: any, scope: string, label: string): string?
	for line in app:tree(`{scope} >> role:button "{label}"`):gmatch("[^\n]+") do
		local text = line:match(' text "([^"]*)"')
		if text and not line:find(" hidden", 1, true) and (text == "now" or text:match("^%d+[smhdw]$")) then
			return text
		end
	end
	return nil
end
local function has_line(app: any, label: string, what: string): boolean
	for line in app:tree(`{SIDE} >> role:button "{label}"`):gmatch("[^\n]+") do
		if line:find(what, 1, true) and not line:find(" hidden", 1, true) then
			return true
		end
	end
	return false
end

test("Forge sidebar activity: on until changed, a row at rest shows how long ago it moved", function()
	local app = open()
	expect(app:state(ACTIVITY)).to_be(true)
	expect(time_of(app, SIDE, "Tidy the tests")).to_be("2h")
	expect(time_of(app, SIDE, "Answer the review")).to_be("1d")
	-- (One in a state shows that instead, as ever.)
	expect(time_of(app, SIDE, "Fix the build")).to_be(nil)
	expect(has_line(app, "Fix the build", '"Working"')).to_be(true)
end)

test("Forge sidebar activity: off, no row shows a time; a state and Archive still show", function()
	local app = open()
	app:set_state(ACTIVITY, false)
	settle(app)
	for _, title in { "Tidy the tests", "Write the docs", "Answer the review" } do
		expect(`{title}: {time_of(app, SIDE, title)}`).to_be(`{title}: nil`)
	end
	expect(has_line(app, "Fix the build", '"Working"')).to_be(true)
	expect(has_line(app, "Ship the release", '"Awaiting Input"')).to_be(true)
	-- Under the pointer: Archive, as before.
	app:hover(`{SIDE} >> role:button "Tidy the tests"`)
	app:frames(20)
	expect(has_line(app, "Tidy the tests", 'button "Archive"')).to_be(true)
	-- And in regular rows.
	app:set_state(`{KEY}shell_sidebar_compact`, false)
	settle(app)
	expect(time_of(app, SIDE, "Answer the review")).to_be(nil)
	-- Back on.
	app:set_state(ACTIVITY, true)
	settle(app)
	expect(time_of(app, SIDE, "Answer the review")).to_be("1d")
end)

test("Forge sidebar activity: the view menu's Last active turns it off and on", function()
	local app = open()
	app:click(`{SIDE} >> role:button "Sidebar view options"`)
	settle(app)
	expect(app:tree('role:checkbox "Last active"')).to_contain(" checked")
	app:click('role:checkbox "Last active"')
	settle(app)
	expect(app:state(ACTIVITY)).to_be(false)
	expect(time_of(app, SIDE, "Tidy the tests")).to_be(nil)
	-- (The menu stays open for the next.)
	app:click('role:checkbox "Last active"')
	settle(app)
	expect(app:state(ACTIVITY)).to_be(true)
	expect(time_of(app, SIDE, "Tidy the tests")).to_be("2h")
end)

test("Forge sidebar activity: the panel home's rows follow", function()
	local app = open()
	app:command("side_chats")
	app:frames(5)
	app:click(`{SIDE} >> role:button "Fix the build"`)
	app:frames(20)
	app:click('#titlebar >> role:button "Panel"')
	expect(app:wait(PANEL, { timeout_ms = 15000 })).to_be(true)
	settle(app)
	local row = "Open side chat Look into the flake"
	local shown = time_of(app, PANEL, row)
	expect(shown ~= nil).to_be(true)
	app:set_state(ACTIVITY, false)
	settle(app)
	expect(time_of(app, PANEL, row)).to_be(nil)
end)
