-- Forge (sidebar-tabs-toggle): Show's "Session tabs" hides or shows the
-- top bar's session tabs strip (`#session-tabs`). On until changed; off,
-- `#session-tabs` is not mounted even when split views or multiple tabs
-- exist, leaving the top bar draggable and split views working as usual.
-- On the shell in ui/shell_fixture.luau.

local SIDE = "#shell-sidebar"
local KEY = "screens/shell/sidebar.luau::"
local TABS = `{KEY}forge_sidebar_show_session_tabs`

local function settle(app: any)
	app:frames(40)
end

local function open(): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 900)
	settle(app)
	return app
end

local function box(app: any, target: string): { x: number, y: number, w: number, h: number }
	local line = app:tree(target):match("[^\n]+") :: string
	local x, y, w, h = line:match(" (%-?[%d%.]+),(%-?[%d%.]+) ([%d%.]+)x([%d%.]+)")
	return {
		x = tonumber(x) :: number,
		y = tonumber(y) :: number,
		w = tonumber(w) :: number,
		h = tonumber(h) :: number,
	}
end

local function open_split_tabs(app: any)
	app:click(`{SIDE} >> role:button "Fix the build"`)
	settle(app)
	app:set_state("inset_split_trees", {
		{ kind = "row", key = "a1", children = { { kind = "leaf", id = "a1" }, { kind = "leaf", id = "a2" } } },
		{ kind = "row", key = "b1", children = { { kind = "leaf", id = "b1" }, { kind = "leaf", id = "b2" } } },
	})
	settle(app)
end

test("Forge sidebar tabs toggle: defaults to on and appears in the sidebar view options menu", function()
	local app = open()
	expect(app:state(TABS)).to_be(true)
	expect(app:has("#session-tabs")).to_be(true)

	app:click(`{SIDE} >> role:button "Sidebar view options"`)
	settle(app)
	expect(app:tree('role:checkbox "Session tabs"')).to_contain(" checked")
	expect(app:error()).to_be_nil()
end)

test("Forge sidebar tabs toggle: view menu toggles #session-tabs off and back on", function()
	local app = open()
	open_split_tabs(app)
	expect(app:has("#session-tabs")).to_be(true)
	expect(app:has("#session-tab-a1")).to_be(true)
	expect(app:has("#session-tab-b1")).to_be(true)

	app:click(`{SIDE} >> role:button "Sidebar view options"`)
	settle(app)
	expect(app:tree('role:checkbox "Session tabs"')).to_contain(" checked")

	app:click('role:checkbox "Session tabs"')
	settle(app)
	expect(app:state(TABS)).to_be(false)
	expect(app:has("#session-tabs")).to_be(false)
	expect(app:has("#session-tabs-scroll")).to_be(false)
	expect(app:has("#session-tab-a1")).to_be(false)

	-- The menu stays open for the next toggle, and turning it back on restores the strip.
	expect(app:tree('role:checkbox "Session tabs"'):find(" checked", 1, true)).to_be(nil)
	app:click('role:checkbox "Session tabs"')
	settle(app)
	expect(app:state(TABS)).to_be(true)
	expect(app:has("#session-tabs")).to_be(true)
	expect(app:has("#session-tab-a1")).to_be(true)
	expect(app:has("#session-tab-b1")).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("Forge sidebar tabs toggle: off hides #session-tabs with split views active without breaking splits or title-bar drag", function()
	local app = open()
	open_split_tabs(app)

	app:set_state(TABS, false)
	settle(app)

	expect(app:has("#session-tabs")).to_be(false)
	-- Both split panes stay mounted and interactive; clicking moves focus and the composer dock.
	expect(app:has("#split-pane-a1")).to_be(true)
	expect(app:has("#split-pane-a2")).to_be(true)
	app:click("#split-pane-a1")
	settle(app)
	local at_a1 = box(app, "#chat-composer-dock").x
	app:click("#split-pane-a2")
	settle(app)
	expect(box(app, "#chat-composer-dock").x ~= at_a1).to_be(true)

	-- Switching to another split tab via the sidebar keeps #session-tabs hidden.
	app:click(`{SIDE} >> role:button "Ship the release"`)
	settle(app)
	expect(app:has("#session-tabs")).to_be(false)
	expect(app:has("#split-pane-b1")).to_be(true)
	expect(app:has("#split-pane-b2")).to_be(true)

	-- Opening a lone chat also keeps #session-tabs hidden.
	app:click(`{SIDE} >> role:button "Tidy the tests"`)
	settle(app)
	expect(app:has("#session-tabs")).to_be(false)

	-- Title-bar drag regions remain intact across the top bar (sidebar open and collapsed).
	expect(app:has("#sidebar-drag")).to_be(true)
	expect(app:has("#shell-drag")).to_be(true)
	local sd = box(app, "#sidebar-drag")
	local gd = box(app, "#shell-drag")
	expect(sd.x + sd.w).to_be(gd.x)
	expect(gd.x + gd.w).to_be(1200)
	app:click("#shell-drag")
	app:frames(5)
	app:click('#titlebar >> role:button "Toggle sidebar"')
	settle(app)
	expect(app:has("#session-tabs")).to_be(false)
	expect(box(app, "#shell-drag").x).to_be(0)
	app:click('#titlebar >> role:button "Toggle sidebar"')
	settle(app)

	-- Toggling back on restores the tabs strip with both split tabs.
	app:set_state(TABS, true)
	settle(app)
	expect(app:has("#session-tabs")).to_be(true)
	expect(app:has("#session-tab-a1")).to_be(true)
	expect(app:has("#session-tab-b1")).to_be(true)
	expect(app:error()).to_be_nil()
end)
