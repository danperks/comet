-- Forge (sidebar-status-dot): the view's "Status dot". On, a row's state
-- in its corner is a small mark beside its time (the working ring while
-- it's under way, else a dot in the state's hue), not the state's glyph in
-- the time's place; a row at rest shows no mark, only its time. With Last
-- active off, the mark alone. Off until changed; the panel home's rows
-- follow. On the shell in ui/shell_fixture.luau.

local SIDE = "#shell-sidebar"
local PANEL = "#panel-home-side-list"
local KEY = "screens/shell/sidebar.luau::"
local DOT = `{KEY}forge_sidebar_status_dot`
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

type Corner = { time: string?, time_x: number?, mark: string?, mark_x: number?, mark_w: number? }
-- A row's corner: its time, and its state's mark (named as the state is),
-- each where it stands.
local function corner(app: any, scope: string, label: string): Corner
	local out: Corner = {}
	for line in app:tree(`{scope} >> role:button "{label}"`):gmatch("[^\n]+") do
		if line:find(" hidden", 1, true) then
			continue
		end
		local x, w = line:match(" (%-?%d+),%-?%d+ (%d+)x%d+")
		local text = line:match(' text "([^"]*)"')
		if text and (text == "now" or text:match("^%d+[smhdw]$")) then
			out.time, out.time_x = text, tonumber(x)
		end
		local named = line:match('^%s*@%d+ [^"]*"([^"]*)" %-?%d+,')
		if named and not text and not line:find(" button ", 1, true) and named ~= label then
			out.mark, out.mark_x, out.mark_w = named, tonumber(x), tonumber(w)
		end
	end
	return out
end

test("Forge sidebar status dot: off until changed, a state's glyph stands in the time's place", function()
	local app = open()
	expect(app:state(DOT)).to_be(false)
	local busy = corner(app, SIDE, "Fix the build")
	expect(busy.mark).to_be("Working")
	expect(busy.mark_w).to_be(16)
	expect(busy.time).to_be(nil)
	expect(app:count(".forge-status-dot")).to_be(0)
	local rest = corner(app, SIDE, "Tidy the tests")
	expect(`{rest.mark} {rest.time}`).to_be("nil 2h")
end)

test("Forge sidebar status dot: on, a small mark beside the time; a row at rest shows no mark", function()
	local app = open()
	app:set_state(DOT, true)
	settle(app)
	-- Working: its ring, small, before its time.
	local busy = corner(app, SIDE, "Fix the build")
	expect(busy.mark).to_be("Working")
	expect(busy.time).to_be("1m")
	expect((busy.mark_w :: number) < 16).to_be(true)
	expect((busy.mark_x :: number) < (busy.time_x :: number)).to_be(true)
	-- Asking: a dot, before its time.
	local asking = corner(app, SIDE, "Ship the release")
	expect(asking.mark ~= nil).to_be(true)
	expect(asking.time).to_be("3h")
	expect((asking.mark_w :: number) <= 8).to_be(true)
	expect((asking.mark_x :: number) < (asking.time_x :: number)).to_be(true)
	-- At rest: its time alone.
	local rest = corner(app, SIDE, "Tidy the tests")
	expect(`{rest.mark} {rest.time}`).to_be("nil 2h")
	-- One mark a row in a state (two of the five are).
	expect(app:count(`{SIDE} >> .forge-status-dot`)).to_be(2)
	-- Finished unseen: a dot of its own.
	app:command("finish")
	settle(app)
	local done = corner(app, SIDE, "Fix the build")
	expect(done.mark ~= nil and done.mark ~= "Working").to_be(true)
	expect(done.time ~= nil).to_be(true)
	-- Regular rows too.
	app:set_state(`{KEY}shell_sidebar_compact`, false)
	settle(app)
	expect(corner(app, SIDE, "Ship the release").time).to_be("3h")
	expect(corner(app, SIDE, "Ship the release").mark ~= nil).to_be(true)
end)

test("Forge sidebar status dot: with Last active off, the mark alone", function()
	local app = open()
	app:set_state(DOT, true)
	app:set_state(ACTIVITY, false)
	settle(app)
	local busy = corner(app, SIDE, "Fix the build")
	expect(`{busy.mark} {busy.time}`).to_be("Working nil")
	local rest = corner(app, SIDE, "Tidy the tests")
	expect(`{rest.mark} {rest.time}`).to_be("nil nil")
	-- Archive is still under the pointer.
	app:hover(`{SIDE} >> role:button "Tidy the tests"`)
	app:frames(20)
	expect(app:has(`{SIDE} >> role:button "Tidy the tests" >> role:button "Archive"`)).to_be(true)
end)

test("Forge sidebar status dot: the view menu's switch, beside Compact's", function()
	local app = open()
	app:click(`{SIDE} >> role:button "Sidebar view options"`)
	settle(app)
	expect(app:has("#sidebar-forge-status-dot")).to_be(true)
	expect(app:tree("#sidebar-forge-status-dot")).to_contain("Status dot")
	app:click('#sidebar-forge-status-dot >> role:switch "Status dot"')
	settle(app)
	expect(app:state(DOT)).to_be(true)
	expect(corner(app, SIDE, "Fix the build").time).to_be("1m")
	app:click('#sidebar-forge-status-dot >> role:switch "Status dot"')
	settle(app)
	expect(app:state(DOT)).to_be(false)
	expect(corner(app, SIDE, "Fix the build").time).to_be(nil)
end)

test("Forge sidebar status dot: the panel home's rows follow", function()
	local app = open()
	app:command("side_chats")
	app:command("forge_sidebar_stub.side_working")
	app:frames(5)
	app:click(`{SIDE} >> role:button "Fix the build"`)
	app:frames(20)
	app:click('#titlebar >> role:button "Panel"')
	expect(app:wait(PANEL, { timeout_ms = 15000 })).to_be(true)
	settle(app)
	expect(app:count(`{PANEL} >> .forge-status-dot`)).to_be(0)
	app:set_state(DOT, true)
	settle(app)
	expect(app:count(`{PANEL} >> .forge-status-dot`) > 0).to_be(true)
end)
