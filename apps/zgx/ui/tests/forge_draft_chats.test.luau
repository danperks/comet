-- New chats typed and left live in the session list
-- (screens/shell/forge_draft_chats, Forge's): leaving the new-chat page with
-- something on it parks it as a row among the sessions, which opens the
-- page with it again, where it was written for; its corner discards it.
-- Several can be parked; a blank page parks nothing. On the shell in
-- ui/shell_fixture.luau.

local drafts = require("../screens/shell/forge_draft_chats")

local SIDE = "#shell-sidebar"
local BOX = 'role:textbox "Message"'

local function settle(app: any)
	app:frames(40)
end

-- The shell, on a new chat in Atlas (on this computer).
local function open(): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 1000)
	app:frames(30)
	expect(app:error()).to_be_nil()
	app:set_state("shell_project", "atlas")
	settle(app)
	expect(app:state("shell_route_path")).to_be("/")
	expect(app:state("chat_project")).to_be("atlas")
	return app
end

local function row(title: string): string
	return `{SIDE} >> role:button "{title}"`
end

local function listed(app: any, title: string): boolean
	return app:has(row(title))
end

-- The drafts parked, as many.
local function parked(app: any): number
	local n = 0
	for _ in app:state("forge.draft_chats") or {} do
		n += 1
	end
	return n
end

local function calls(app: any): string
	return tostring(app:state("calls") or "")
end

-- Typed on the new-chat page, then a session opened from its row.
local function write(app: any, words: string)
	app:type(BOX, words)
	settle(app)
end
local function leave(app: any, title: string?)
	app:click(row(title or "Fix the build"))
	settle(app)
end

-- Where each row stands in the sidebar, by its line in the tree.
local function line_of(app: any, title: string): number
	local n = 0
	for line in app:tree(SIDE):gmatch("[^\n]+") do
		n += 1
		if line:find(` button "{title}"`, 1, true) then
			return n
		end
	end
	error(`no "{title}" in the sidebar`)
end

test("draft chats: a draft's row is titled by its first line that says anything", function()
	expect(drafts.title("Half a thought")).to_be("Half a thought")
	expect(drafts.title("\n   \n  Second line first  \nthird")).to_be("Second line first")
	-- What it carries, by its name, never its link.
	expect(drafts.title("See [Image 1](zeron-image:1) and [notes.md](zeron-attachment:2)")).to_be("See Image 1 and notes.md")
	-- No words: none (its row says "Attachments").
	expect(drafts.title("")).to_be("")
	expect(drafts.title(" \n\t\n")).to_be("")
	-- Blank: no words but blanks, nothing carried.
	expect(drafts.blank("", 0)).to_be(true)
	expect(drafts.blank("  \n ", 0)).to_be(true)
	expect(drafts.blank("  \n ", 1)).to_be(false)
	expect(drafts.blank("a", 0)).to_be(false)
	expect(drafts.is("forge-draft:3")).to_be(true)
	expect(drafts.is("a1")).to_be(false)
end)

test("draft chats: a new chat typed and left is parked as a row, which opens it again", function()
	local app = open()
	write(app, "Half a thought\nand the rest of it")
	expect(parked(app)).to_be(0)
	expect(listed(app, "Half a thought")).to_be(false)

	-- A session opened: the draft is a row among Atlas's, the newest there.
	leave(app)
	expect(app:state("shell_route_path")).to_be("/session/a1")
	expect(app:text(BOX)).to_be("")
	expect(parked(app)).to_be(1)
	expect(listed(app, "Half a thought")).to_be(true)
	expect(line_of(app, "Atlas") < line_of(app, "Half a thought")).to_be(true)
	expect(line_of(app, "Half a thought") < line_of(app, "Borealis")).to_be(true)
	-- (No session's: nothing asked of the engine for it.)
	expect(calls(app)).never.to_contain("forge-draft")

	-- Its row: the new-chat page, with it; the row gone.
	app:click(row("Half a thought"))
	settle(app)
	expect(app:state("shell_route_path")).to_be("/")
	expect(app:text(BOX)).to_be("Half a thought\nand the rest of it")
	expect(parked(app)).to_be(0)
	expect(listed(app, "Half a thought")).to_be(false)
	expect(app:state("shell_selected")).to_be(nil)
	expect(app:error()).to_be_nil()

	-- Left again, it's parked again; a new chat from there starts blank.
	leave(app)
	expect(listed(app, "Half a thought")).to_be(true)
	app:command("shell.new_chat")
	settle(app)
	expect(app:state("shell_route_path")).to_be("/")
	expect(app:text(BOX)).to_be("")
	expect(listed(app, "Half a thought")).to_be(true)
end)

test("draft chats: a blank page parks nothing", function()
	local app = open()
	leave(app)
	expect(parked(app)).to_be(0)
	-- Blanks alone: nothing parked, and the page is blank when it's back.
	app:command("shell.new_chat")
	settle(app)
	write(app, "   ")
	leave(app)
	expect(parked(app)).to_be(0)
	app:command("shell.new_chat")
	settle(app)
	expect(app:text(BOX)).to_be("")
	-- Settings is a page over the chats: the draft stays on its page.
	write(app, "Still here")
	app:command("shell.settings")
	settle(app)
	expect(parked(app)).to_be(0)
	app:key("Escape")
	settle(app)
	expect(app:state("shell_route_path")).to_be("/")
	expect(app:text(BOX)).to_be("Still here")
end)

test("draft chats: several are parked, the newest first, each opened in turn", function()
	local app = open()
	write(app, "First draft")
	leave(app)
	app:command("shell.new_chat")
	settle(app)
	write(app, "Second draft")
	leave(app)
	expect(parked(app)).to_be(2)
	expect(line_of(app, "Second draft") < line_of(app, "First draft")).to_be(true)

	-- One opened from the new-chat page with words on it: those are parked,
	-- the page takes the draft opened.
	app:command("shell.new_chat")
	settle(app)
	write(app, "Third draft")
	app:click(row("First draft"))
	settle(app)
	expect(app:state("shell_route_path")).to_be("/")
	expect(app:text(BOX)).to_be("First draft")
	expect(parked(app)).to_be(2)
	expect(listed(app, "First draft")).to_be(false)
	expect(listed(app, "Second draft")).to_be(true)
	expect(listed(app, "Third draft")).to_be(true)

	-- A new chat asked for from the page (⌘N): what it held is parked, the
	-- page blank.
	app:command("shell.new_chat")
	settle(app)
	expect(app:text(BOX)).to_be("")
	expect(parked(app)).to_be(3)
	expect(listed(app, "First draft")).to_be(true)
end)

test("draft chats: a draft opens where it was written for, its project and device", function()
	local app = open()
	app:set_state("screens/shell/sidebar.luau::shell_sidebar_organize", { "project", "device" })
	app:set_state("screens/shell/sidebar.luau::shell_sidebar_folded", {})
	settle(app)
	-- A new chat in Borealis, on devbox (its header's "+").
	app:hover(row("Borealis"))
	app:frames(20)
	app:click(`{SIDE} >> role:button "New chat in Borealis"`)
	settle(app)
	expect(app:state("chat_project")).to_be("borealis")
	expect(app:state("chat_device")).to_be("box")
	write(app, "For Borealis")
	-- Left for a session of Atlas's: parked among Borealis's.
	leave(app)
	expect(line_of(app, "Borealis") < line_of(app, "For Borealis")).to_be(true)

	-- Opened from a new chat in Atlas: Borealis on devbox again.
	app:command("shell.new_chat")
	settle(app)
	expect(app:state("chat_project")).to_be("atlas")
	app:click(row("For Borealis"))
	settle(app)
	expect(app:state("shell_route_path")).to_be("/")
	expect(app:text(BOX)).to_be("For Borealis")
	expect(app:state("chat_project")).to_be("borealis")
	expect(app:state("chat_device")).to_be("box")
	expect(app:state("shell_device_pick")).to_be(nil)

	-- And from a session.
	leave(app)
	app:click(row("For Borealis"))
	settle(app)
	expect(app:text(BOX)).to_be("For Borealis")
	expect(app:state("chat_project")).to_be("borealis")
	expect(app:state("chat_device")).to_be("box")
end)

test("draft chats: a parked row's corner discards it, nothing archived", function()
	local app = open()
	write(app, "Not worth keeping")
	leave(app)
	write(app, "For the session")
	expect(listed(app, "Not worth keeping")).to_be(true)

	app:hover(row("Not worth keeping"))
	app:frames(10)
	expect(app:has(`{row("Not worth keeping")} >> role:button "Archive"`)).to_be(false)
	app:click(`{row("Not worth keeping")} >> role:button "Discard draft"`)
	settle(app)
	expect(listed(app, "Not worth keeping")).to_be(false)
	expect(parked(app)).to_be(0)
	expect(app:state("chat.composer.drafts")["forge-draft:1"]).to_be(nil)
	-- Not archived: nothing asked of the engine, no toast to undo, and the
	-- chat open stays open, its own draft as it was.
	expect(calls(app)).never.to_contain("archive:")
	expect(app:has('role:button "Undo"')).to_be(false)
	expect(app:state("shell_route_path")).to_be("/session/a1")
	expect(app:text(BOX)).to_be("For the session")
	expect(app:error()).to_be_nil()
end)

test("draft chats: parked drafts are there after a relaunch", function()
	local first = open()
	write(first, "Kept overnight")
	leave(first)
	expect(parked(first)).to_be(1)
	settle(first)

	local app = mount("shell_fixture.luau")
	app:resize(1200, 1000)
	settle(app)
	expect(parked(app)).to_be(1)
	expect(listed(app, "Kept overnight")).to_be(true)
	app:click(row("Kept overnight"))
	settle(app)
	expect(app:text(BOX)).to_be("Kept overnight")
	expect(app:state("chat_project")).to_be("atlas")
	-- Opened, it's the page's own again, and no row at the next launch.
	expect(parked(app)).to_be(0)
	expect(app:state("forge_draft_chats_saved")).to_be(nil)
end)

test("draft chats: its row's menu opens or discards it, and has no session's entries", function()
	local app = open()
	write(app, "From the menu")
	leave(app)
	app:right_click(row("From the menu"))
	app:frames(20)
	expect(app:has('role:menuitem "Archive"')).to_be(false)
	expect(app:has('role:menuitem "Discard draft"')).to_be(true)
	app:click('role:menuitem "Open draft"')
	settle(app)
	expect(app:state("shell_route_path")).to_be("/")
	expect(app:text(BOX)).to_be("From the menu")

	leave(app)
	app:right_click(row("From the menu"))
	app:frames(20)
	app:click('role:menuitem "Discard draft"')
	settle(app)
	expect(listed(app, "From the menu")).to_be(false)
	expect(parked(app)).to_be(0)
	expect(calls(app)).never.to_contain("archive:")
	expect(calls(app)).never.to_contain("delete:")
end)

test("draft chats: an Appshot landing on the new-chat page joins what's typed there", function()
	local app = open()
	write(app, "About this window")
	app:set_state("appshots.captured", {
		n = 1,
		shot = { id = "a1", app = "Safari", bundle = "com.apple.Safari", title = "Release notes", path = "assets/composer/shell.png", bytes = 1024 },
	})
	settle(app)
	expect(app:error()).to_be_nil()
	-- (The page as it stands: nothing parked, the capture beside the words.)
	expect(parked(app)).to_be(0)
	expect(app:state("shell_route_path")).to_be("/")
	expect(app:text(BOX)).to_contain("About this window")
	expect(#(app:state("chat.composer.cargo") or {})).to_be(1)
	-- Left, the row carries both; a draft with no words says what it is.
	leave(app)
	expect(parked(app)).to_be(1)
	expect(#(app:state("chat.composer.drafts")["forge-draft:1"].cargo)).to_be(1)
end)
