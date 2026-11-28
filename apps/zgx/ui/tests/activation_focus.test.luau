-- Coming back to the window gives the composer the keys, as Forge does
-- (screens/shell/activation_focus): only when nothing holds them, and
-- only where the composer is where they would go. On the shell in
-- ui/shell_fixture.luau, whose `fixture.window_activated` stands in for
-- the window coming to the front (the window itself sent back and
-- brought forward: src/focus_tests.rs).

local activation_focus = require("../screens/shell/activation_focus")

local BOX = 'role:textbox "Message"'
local SIDE = "#shell-sidebar"

local function settle(app: any)
	app:frames(30)
end

local function shell(): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 800)
	settle(app)
	expect(app:error()).to_be_nil()
	return app
end

local function focused(app: any): string
	for line in app:tree():gmatch("[^\n]+") do
		if line:find(" focused", 1, true) then
			return line
		end
	end
	return ""
end

local function has_keys(app: any): boolean
	return focused(app):find('textbox "Message"', 1, true) ~= nil
end

-- (The keys given back to the window: Escape in the composer.)
local function away(app: any)
	app:click(`#chat-composer >> {BOX}`)
	app:key("Escape")
	settle(app)
	expect(focused(app)).to_be("")
end

local function come_back(app: any)
	app:command("fixture.window_activated")
	settle(app)
end

test("activation focus: only an empty focus moves to the composer", function()
	expect(activation_focus.should_focus(false, true)).to_be(true)
	-- A terminal (or editor, rename, menu) keeps its focus.
	expect(activation_focus.should_focus(true, true)).to_be(false)
	-- Settings and the panel fall back elsewhere.
	expect(activation_focus.should_focus(false, false)).to_be(false)
	expect(activation_focus.should_focus(true, false)).to_be(false)
end)

test("activation focus: back on a new chat or a session with nothing focused, the composer has the keys", function()
	local app = shell()
	away(app)
	come_back(app)
	expect(has_keys(app)).to_be(true)

	app:click(`{SIDE} >> role:button "Write the docs"`)
	settle(app)
	away(app)
	come_back(app)
	expect(app:state("shell_route_path")).to_be("/session/a2")
	expect(has_keys(app)).to_be(true)
end)

test("activation focus: a rename's field keeps the keys", function()
	local app = shell()
	app:right_click(`{SIDE} >> role:button "Write the docs"`)
	settle(app)
	app:click('role:menuitem "Rename"')
	settle(app)
	local field = focused(app)
	expect(field).to_contain("textbox")
	expect(has_keys(app)).to_be(false)
	come_back(app)
	expect(focused(app)).to_be(field)
end)

test("activation focus: the palette's field keeps the keys", function()
	local app = shell()
	app:command("shell.palette")
	settle(app)
	local field = focused(app)
	expect(field).to_contain("textbox")
	expect(has_keys(app)).to_be(false)
	come_back(app)
	expect(focused(app)).to_be(field)
end)

test("activation focus: Settings keeps the keys from the composer under it", function()
	local app = shell()
	app:click(`{SIDE} >> role:button "Write the docs"`)
	settle(app)
	away(app)
	app:command("shell.settings")
	settle(app)
	local was = focused(app)
	expect(has_keys(app)).to_be(false)
	come_back(app)
	expect(has_keys(app)).to_be(false)
	expect(focused(app)).to_be(was)
end)

test("activation focus: the panel that had the keyboard last keeps it", function()
	local app = shell()
	app:click(`{SIDE} >> role:button "Fix the build"`)
	settle(app)
	app:click('#titlebar >> role:button "Panel"')
	app:frames(40)
	app:click("#panel-open-files")
	app:frames(40)
	-- Its tab has the keyboard: it stays there.
	app:click("#panel-strip >> role:tab")
	settle(app)
	local tab = focused(app)
	expect(tab).to_contain(" tab ")
	come_back(app)
	expect(focused(app)).to_be(tab)
	-- A press on the chat takes the keyboard from the panel: nothing has
	-- it, and coming back gives it to the composer.
	away(app)
	come_back(app)
	expect(has_keys(app)).to_be(true)
end)
