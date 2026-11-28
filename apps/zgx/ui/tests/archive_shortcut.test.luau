-- ⌘W archives the session open, as in Forge (screens/shell/archive_shortcut):
-- the row below it in the sidebar opens in its place, the one above when it
-- was last; not under the palette, nor in Settings. On the shell in
-- ui/shell_fixture.luau. (The key itself, from every focus, and ⇧⌘W's
-- Close: src/shortcut_tests.rs.)

local archive_shortcut = require("../screens/shell/archive_shortcut")
local keys = require("../screens/shell/keys")

local SIDE = "#shell-sidebar"

local function open(): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 1000)
	app:frames(30)
	expect(app:error()).to_be_nil()
	return app
end

local function calls(app: any): string
	return tostring(app:state("calls") or "")
end

local function show(app: any, title: string)
	app:click(`{SIDE} >> role:button "{title}"`)
	app:frames(20)
end

test("archive shortcut: ⌘W is Archive session's, ⇧⌘W Close's", function()
	expect((keys.get("shell.archive") :: any).key).to_be("cmd+w")
	expect((keys.get("shell.close") :: any).key).to_be("cmd+shift+w")
end)

test("archive shortcut: archiving lands on the row below, then the one above", function()
	local list = { "a", "b", "c" }
	expect(archive_shortcut.successor(list, "a")).to_be("b")
	expect(archive_shortcut.successor(list, "b")).to_be("c")
	-- The last: the one above, never round to the first.
	expect(archive_shortcut.successor(list, "c")).to_be("b")
	expect(archive_shortcut.successor({ "only" }, "only")).to_be_nil()
	expect(archive_shortcut.successor(list, "gone")).to_be_nil()
	expect(archive_shortcut.successor({}, "a")).to_be_nil()
end)

test("archive shortcut: the session open is archived and the row below opens", function()
	local app = open()
	show(app, "Write the docs")
	expect(app:state("shell_route_path")).to_be("/session/a2")
	app:command("shell.archive")
	app:frames(30)
	expect(calls(app)).to_contain("archive:a2")
	expect(app:state("shell_route_path")).to_be("/session/a3")
	expect(app:has(`{SIDE} >> role:button "Write the docs"`)).to_be(false)
	-- (Archive undo's toast, as for any archive: Undo puts it back, the
	-- session landed on staying open.)
	expect(app:has('~"Archived “Write the docs”"')).to_be(true)
	app:click('role:button "Undo"')
	app:frames(30)
	expect(calls(app)).to_contain("unarchive:a2")
	expect(app:state("shell_route_path")).to_be("/session/a3")
end)

test("archive shortcut: a session whose agent is working is archived like any other", function()
	local app = open()
	show(app, "Fix the build")
	app:command("shell.archive")
	app:frames(30)
	expect(calls(app)).to_contain("archive:a1")
	expect(app:state("shell_route_path")).to_be("/session/a2")
end)

test("archive shortcut: the last row lands on the one above, the only one on a new chat", function()
	local app = open()
	show(app, "Answer the review")
	app:command("shell.archive")
	app:frames(30)
	expect(calls(app)).to_contain("archive:b2")
	expect(app:state("shell_route_path")).to_be("/session/b1")
	for _, id in { "b1", "a3", "a2" } do
		app:command("shell.archive")
		app:frames(30)
		expect(calls(app)).to_contain(`archive:{id}`)
	end
	expect(app:state("shell_route_path")).to_be("/session/a1")
	app:command("shell.archive")
	app:frames(30)
	expect(calls(app)).to_contain("archive:a1")
	expect(app:state("shell_route_path")).to_be("/")
end)

test("archive shortcut: nothing on a new chat, under the palette, or in Settings", function()
	local app = open()
	-- A new chat: no session yet.
	app:command("shell.archive")
	app:frames(20)
	expect(calls(app)).never.to_contain("archive:")

	show(app, "Write the docs")
	app:command("shell.palette")
	app:frames(20)
	app:command("shell.archive")
	app:frames(20)
	expect(calls(app)).never.to_contain("archive:")
	app:key("Escape")
	app:frames(20)

	app:command("shell.settings")
	app:frames(20)
	local settings = app:state("shell_route_path")
	expect(string.sub(settings, 1, 9)).to_be("/settings")
	app:command("shell.archive")
	app:frames(20)
	expect(calls(app)).never.to_contain("archive:")
	expect(app:state("shell_route_path")).to_be(settings)
end)

test("archive shortcut: a session archived already stays as it is, never unarchived", function()
	local app = open()
	-- (One archived opens from the palette.)
	app:command("shell.palette")
	app:frames(20)
	app:type('role:textbox "Search"', "Old experiment")
	app:frames(30)
	app:key("Enter")
	app:frames(30)
	expect(app:state("shell_route_path")).to_be("/session/z1")
	app:command("shell.archive")
	app:frames(30)
	expect(calls(app)).never.to_contain("archive:")
	expect(app:state("shell_route_path")).to_be("/session/z1")
	expect(app:has('role:button "Undo"')).to_be(false)
end)

test("archive shortcut: the palette offers Archive session, which lands on a new chat as before", function()
	local app = open()
	show(app, "Write the docs")
	app:command("shell.palette")
	app:frames(20)
	app:type('role:textbox "Search"', "archive")
	app:frames(20)
	expect(app:has('#palette-list >> role:option "Archive session"')).to_be(true)
	app:key("Enter")
	app:frames(30)
	expect(calls(app)).to_contain("archive:a2")
	expect(app:state("shell_route_path")).to_be("/")
end)
