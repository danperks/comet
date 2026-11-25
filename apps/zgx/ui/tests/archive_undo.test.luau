-- Archiving can be undone (screens/shell/archive_undo, Forge's): each
-- session you archive says so in a toast for five seconds, whose Undo puts
-- it back. A newer archive takes the toast over; a session put back some
-- other way takes its own toast with it, and no other's. On the shell in
-- ui/shell_fixture.luau.

local archive_undo = require("../screens/shell/archive_undo")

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

-- A session archived from its row's corner.
local function archive(app: any, title: string)
	app:hover(`{SIDE} >> role:button "{title}"`)
	app:frames(10)
	app:click(`{SIDE} >> role:button "{title}" >> role:button "Archive"`)
	app:frames(30)
end

local function listed(app: any, title: string): boolean
	return app:has(`{SIDE} >> role:button "{title}"`)
end

-- The toast for a session, by its title.
local function says(app: any, title: string): boolean
	return app:has(`~"Archived “{title}”"`)
end

test("archive undo: the title the toast shows: trimmed, cut at 28 characters", function()
	expect(archive_undo.short("Fix login")).to_be("Fix login")
	expect(archive_undo.short("  Fix login \n")).to_be("Fix login")
	-- None (the toast says a new session's name).
	expect(archive_undo.short("")).to_be("")
	expect(archive_undo.short("   ")).to_be("")
	-- 28 fit as they are; a 29th makes it 28 and an ellipsis.
	local fits = string.rep("a", 28)
	expect(archive_undo.short(fits)).to_be(fits)
	expect(archive_undo.short(fits .. "b")).to_be(fits .. "…")
	-- (Characters, not bytes.)
	expect(archive_undo.short(string.rep("é", 30))).to_be(string.rep("é", 28) .. "…")
	expect(archive_undo.MS).to_be(5000)
end)

test("archive undo: a long title is cut in the toast", function()
	local app = open()
	app:command("long_titles")
	app:frames(30)
	archive(app, "Desktop app performance investigation, second pass")
	expect(calls(app)).to_contain("archive:a2")
	expect(says(app, "Desktop app performance inve…")).to_be(true)
end)

test("archive undo: an archive says so in a toast, whose Undo puts the session back", function()
	local app = open()
	expect(app:has('role:button "Undo"')).to_be(false)
	archive(app, "Ship the release")
	expect(calls(app)).to_contain("archive:b1")
	expect(listed(app, "Ship the release")).to_be(false)
	expect(says(app, "Ship the release")).to_be(true)

	app:click('role:button "Undo"')
	app:frames(30)
	expect(calls(app)).to_contain("unarchive:b1")
	expect(listed(app, "Ship the release")).to_be(true)
	-- Its toast went with the press; the session isn't opened by it.
	expect(says(app, "Ship the release")).to_be(false)
	expect(app:has('role:button "Undo"')).to_be(false)
	expect(app:state("shell_route_path")).to_be("/")
end)

test("archive undo: the toast goes by itself after five seconds, the session staying archived", function()
	local app = open()
	archive(app, "Ship the release")
	-- (A frame is a sixtieth of a second: four seconds in, it still shows.)
	app:frames(210)
	expect(says(app, "Ship the release")).to_be(true)
	app:frames(120)
	expect(says(app, "Ship the release")).to_be(false)
	expect(app:has('role:button "Undo"')).to_be(false)
	expect(listed(app, "Ship the release")).to_be(false)
	expect(calls(app)).never.to_contain("unarchive:b1")
end)

test("archive undo: a newer archive takes the toast over, the one before staying archived", function()
	local app = open()
	archive(app, "Ship the release")
	archive(app, "Answer the review")
	expect(says(app, "Ship the release")).to_be(false)
	expect(says(app, "Answer the review")).to_be(true)
	expect(app:count('role:button "Undo"')).to_be(1)

	app:click('role:button "Undo"')
	app:frames(30)
	expect(calls(app)).to_contain("unarchive:b2")
	expect(calls(app)).never.to_contain("unarchive:b1")
	expect(listed(app, "Answer the review")).to_be(true)
	expect(listed(app, "Ship the release")).to_be(false)
end)

test("archive undo: a session put back some other way takes its toast with it, and no other's", function()
	local app = open()
	archive(app, "Ship the release")
	expect(says(app, "Ship the release")).to_be(true)
	-- (Archived last, it is the first of those archived: the one the
	-- fixture restores, as another device would.)
	app:command("archived_restored_elsewhere")
	app:frames(30)
	expect(listed(app, "Ship the release")).to_be(true)
	expect(says(app, "Ship the release")).to_be(false)
end)

test("archive undo: another session put back leaves the toast where it is", function()
	local app = open()
	archive(app, "Ship the release")
	archive(app, "Answer the review")
	-- Ship the release restored from Settings: not the toast's.
	app:command("shell.settings")
	app:frames(10)
	app:click('#settings-nav >> "Archived"')
	app:frames(20)
	app:hover('#settings-page >> role:group "Ship the release"')
	app:frames(20)
	app:click('#settings-page >> role:group "Ship the release" >> role:button "Restore to sidebar"')
	app:frames(30)
	expect(calls(app)).to_contain("unarchive:b1")
	expect(says(app, "Answer the review")).to_be(true)
	-- Its own restored there: gone.
	app:hover('#settings-page >> role:group "Answer the review"')
	app:frames(20)
	app:click('#settings-page >> role:group "Answer the review" >> role:button "Restore to sidebar"')
	app:frames(30)
	expect(calls(app)).to_contain("unarchive:b2")
	expect(says(app, "Answer the review")).to_be(false)
end)

test("archive undo: a session's menu and the palette archive with the toast too", function()
	local app = open()
	app:right_click(`{SIDE} >> role:button "Answer the review"`)
	app:frames(20)
	app:click('role:menuitem "Archive"')
	app:frames(30)
	expect(calls(app)).to_contain("archive:b2")
	expect(says(app, "Answer the review")).to_be(true)

	app:click(`{SIDE} >> role:button "Write the docs"`)
	app:frames(10)
	app:command("shell.palette")
	app:frames(20)
	app:type('role:textbox "Search"', "archive")
	app:frames(20)
	app:key("Enter")
	app:frames(30)
	expect(calls(app)).to_contain("archive:a2")
	expect(says(app, "Write the docs")).to_be(true)
	expect(says(app, "Answer the review")).to_be(false)
end)
