-- Forge (link-previews): with Link previews on, a bare address in the
-- composer's draft shows as a chip (ds/forge_link_chips), the page's title
-- once the host knows it, the address made short until then and when it
-- can't be read; the draft's text is the address still, and what's sent is
-- the draft. Off (as it starts), a draft is as upstream's and nothing is
-- asked. On ui/chat_fixture.luau, the host's answers from
-- ui/forge_link_previews_stub.luau (the fetch and what it may read are the
-- host's: src/forge_link_previews.rs).

local BOX = 'role:textbox "Message"'
local TITLED = "https://example.com/docs/intro"
local UNREAD = "https://b.dev/x"

local function settle(app: any)
	app:frames(30)
end

local function chat(on: boolean?): any
	local app = mount("chat_fixture.luau")
	app:resize(1000, 800)
	app:command("go_s2")
	settle(app)
	if on then
		app:command("forge_link_previews_stub.on")
		settle(app)
	end
	return app
end

local function asked(app: any): { string }
	return app:state("forge_link_previews_stub_calls") or {}
end

local function sent(app: any): string
	local calls = app:state("calls")
	return string.match(calls, "send:s2:(.*)$") or ""
end

test("Link previews: off, as it starts: a draft's addresses are text, the host is told so, and nothing is asked", function()
	local app = chat()
	expect(app:state("forge_link_previews_stub_enabled")).to_be(false)
	app:type(BOX, `see {TITLED} and more`)
	settle(app)
	expect(#asked(app)).to_be(0)
	expect(app:text(BOX)).to_be(`see {TITLED} and more`)
	expect(app:error()).to_be_nil()
end)

test("Link previews: on: each address is asked about once, and the draft is the addresses still", function()
	local app = chat(true)
	expect(app:state("forge_link_previews_stub_enabled")).to_be(true)
	app:type(BOX, `see {TITLED} and {UNREAD} then {TITLED} again`)
	settle(app)
	expect(app:error()).to_be_nil()
	expect(asked(app)).to_equal({ TITLED, UNREAD })
	expect(app:text(BOX)).to_be(`see {TITLED} and {UNREAD} then {TITLED} again`)
	-- Each chip drawn once, in its words: the page's title, and the
	-- address made short for the one that can't be read.
	expect(app:state("forge_link_previews_stub_chips")).to_equal({ "Introduction · Example Docs", "b.dev/x" })
	app:key("Enter")
	settle(app)
	expect(sent(app)).to_be(`see {TITLED} and {UNREAD} then {TITLED} again`)
	expect(app:error()).to_be_nil()
end)

test("Link previews: on: an address being typed waits; one in code or a Markdown link is never asked about", function()
	local app = chat(true)
	app:type(BOX, `see {UNREAD}`)
	settle(app)
	expect(#asked(app)).to_be(0)
	app:type(BOX, " ")
	settle(app)
	expect(asked(app)).to_equal({ UNREAD })
	app:type(BOX, "`curl https://in.code/y` [x](https://in.link/z) ")
	settle(app)
	expect(asked(app)).to_equal({ UNREAD })
	expect(app:error()).to_be_nil()
end)

test("Link previews: turned off again: nothing more is asked, and the host hears it", function()
	local app = chat(true)
	app:command("forge_link_previews_stub.off")
	settle(app)
	expect(app:state("forge_link_previews_stub_enabled")).to_be(false)
	app:type(BOX, `see {TITLED} and more`)
	settle(app)
	expect(#asked(app)).to_be(0)
end)

test("Link previews: Backspace after a chip, and Delete before one, take the whole address; the words round it stay", function()
	local app = chat(true)
	app:type(BOX, `see {UNREAD} ok`)
	settle(app)
	-- (Back over "ok" and the space: the caret after the chip.)
	for _ = 1, 3 do
		app:key("ArrowLeft")
		settle(app)
	end
	app:key("Backspace")
	settle(app)
	expect(app:text(BOX)).to_be("see  ok")
	expect(app:error()).to_be_nil()

	local other = chat(true)
	other:type(BOX, `X {UNREAD} ok`)
	settle(other)
	-- (Back over "ok", the space and the chip: the caret before it.)
	for _ = 1, 4 do
		other:key("ArrowLeft")
		settle(other)
	end
	expect((other:selection(BOX))).to_be(2)
	other:key("Delete")
	settle(other)
	expect(other:text(BOX)).to_be("X  ok")
	expect(other:error()).to_be_nil()
end)

test("Link previews: the arrows cross a chip in one step, either way; a click past the line's end is at its end", function()
	local app = chat(true)
	app:type(BOX, `a {UNREAD} b`)
	settle(app)
	local function caret(): number
		return (app:selection(BOX))
	end
	expect(caret()).to_be(19)
	-- From the end: over "b", the space, then the chip.
	for _ = 1, 3 do
		app:key("ArrowLeft")
		settle(app)
	end
	expect(caret()).to_be(2)
	-- And back over it.
	app:key("ArrowRight")
	settle(app)
	expect(caret()).to_be(17)
	-- (The box's middle is past its one line's words.)
	app:click(BOX)
	settle(app)
	expect(caret()).to_be(19)
	expect(app:text(BOX)).to_be(`a {UNREAD} b`)
	expect(app:error()).to_be_nil()
end)

test("Link previews: a chip under the pointer says its whole address; a press on it puts the caret after it", function()
	local app = chat(true)
	-- (Too long for the first of the box's two rows: its chip is the
	-- second, under the box's middle.)
	local long = "https://b.dev/" .. string.rep("long-path/", 6) .. "end"
	app:type(BOX, `some words first {long} b`)
	settle(app)
	app:key("ArrowLeft")
	settle(app)
	app:hover(BOX)
	settle(app)
	-- (And moves on it, as a hand does.)
	app:hover(".forge-link-chip-cover")
	expect(app:wait(`"{long}"`, { timeout_ms = 3000 })).to_be(true)
	app:click(BOX)
	settle(app)
	expect((app:selection(BOX))).to_be(17 + #long)
	-- The pointer gone from it: nothing is left over the chip.
	app:hover('role:button "Send message"')
	settle(app)
	app:wait('"never"', { timeout_ms = 300 })
	expect(app:has(".forge-link-chip-cover")).to_be(false)
	expect(app:text(BOX)).to_be(`some words first {long} b`)
	expect(app:error()).to_be_nil()
end)

-- (Settings is the shell's: ui/shell_fixture.luau, no host behind it.)
test("Link previews: Settings → General has its switch, off until it's turned on", function()
	local app = mount("shell_fixture.luau")
	app:resize(1200, 900)
	app:frames(30)
	app:command("settings_stub.sign_in")
	app:command("shell.settings")
	app:frames(20)
	local page = "#settings-page"
	expect(app:tree(page):find("Show pasted links as page titles.", 1, true) ~= nil).to_be(true)
	expect(app:state("forge_link_previews")).to_be(false)
	app:click(`{page} >> role:switch "Link previews"`)
	app:frames(20)
	expect(app:state("forge_link_previews")).to_be(true)
	expect(app:error()).to_be_nil()
end)
