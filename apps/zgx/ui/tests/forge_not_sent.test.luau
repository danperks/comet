-- Forge `cancelled-send-marker`: a message Stop cancelled before it ran
-- stays in the transcript, its words dimmed, "Not sent: stopped before it
-- ran" under them, and "Send again" sends them as a new message. On the
-- chat's fixture (ui/chat_fixture.luau, ui/forge_turns_stub.luau: the host's
-- `not_sent` on the row).

local CAPTION = '~"Not sent: stopped before it ran"'
local AGAIN = 'role:button "Send again"'

local function settle(app: any)
	app:frames(30)
end

-- The chat open, a reply being written.
local function open(): any
	local app = mount("chat_fixture.luau")
	app:resize(900, 700)
	app:command("go_s1")
	settle(app)
	app:command("start_reply")
	app:command("stream_words")
	settle(app)
	return app
end

test("a message Stop cancelled says it wasn't sent, and nothing else does", function()
	local app = open()
	expect(app:has(CAPTION)).to_be(false)
	expect(app:has(AGAIN)).to_be(false)
	app:command("forge_turns_stub.stop_cancels")
	settle(app)
	-- Its words stay, under them why, and the way to send them again.
	expect(app:has('~"And then the sidebar"')).to_be(true)
	expect(app:has(CAPTION)).to_be(true)
	expect(app:has(AGAIN)).to_be(true)
	-- One line, for the one message.
	expect(app:count(".message-not-sent")).to_be(1)
	-- No reply is coming for it: nothing says it's on its way.
	expect(app:has('~"Sending"')).to_be(false)
end)

test("Send again asks the host to send its words again", function()
	local app = open()
	app:command("forge_turns_stub.stop_cancels")
	settle(app)
	app:click(AGAIN)
	settle(app)
	expect(tostring(app:state("calls"))).to_contain("retry:s1:cancelled")
	-- The cancelled one stays, marked.
	expect(app:has(CAPTION)).to_be(true)
end)
