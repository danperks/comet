-- Forge `queue-send-now`, under Dan's rule (2026-11-20): while a turn runs,
-- Enter queues what's typed, and Enter on the empty composer sends the next
-- queued message now, stopping the turn (so a message entered twice is
-- queued, then sent at once). A queued row has "Send now (interrupt)" too.
-- On the chat's fixture (ui/chat_fixture.luau, ui/forge_turns_stub.luau: the
-- host's `now` on a row it can send).

local QueueNow = require("../ds/forge_queue_now")

local BOX = 'role:textbox "Message"'

local function settle(app: any)
	app:frames(30)
end

local function calls(app: any): string
	return tostring(app:state("calls") or "")
end

-- The chat open, its turn running if `running`.
local function open(running: boolean): any
	local app = mount("chat_fixture.luau")
	app:resize(900, 700)
	app:command("go_s1")
	settle(app)
	if running then
		app:command("start_reply")
		app:command("stream_words")
		settle(app)
	end
	return app
end

test("the next one is the queue's first, if it can go", function()
	expect(QueueNow.head { { id = "a", now = true }, { id = "b", now = true } }).to_be("a")
	expect(QueueNow.head {}).to_be(nil)
	expect(QueueNow.head(nil)).to_be(nil)
	-- A host that doesn't send a queued row on request.
	expect(QueueNow.head { { id = "a" } }).to_be(nil)
	-- Held, kept back or in the composer: left alone, and so is the one behind.
	expect(QueueNow.head { { id = "a", now = true, locked = "Editing on devbox" }, { id = "b", now = true } }).to_be(nil)
	expect(QueueNow.head { { id = "a", now = true, waiting = "Waits for a size" } }).to_be(nil)
	expect(QueueNow.head { { id = "a", now = true, editing = true } }).to_be(nil)
end)

test("Enter with words while a turn runs queues them, and stops nothing", function()
	local app = open(true)
	app:command("forge_turns_stub.queue_two")
	settle(app)
	app:type(BOX, "one more thing")
	app:key("Enter")
	settle(app)
	expect(calls(app)).to_contain("send:s1:one more thing")
	expect(calls(app):find(":now:", 1, true)).to_be(nil)
	expect(calls(app):find("interrupt:", 1, true)).to_be(nil)
	expect(app:text(BOX)).to_be("")
end)

test("Enter on the empty composer while a turn runs sends the first queued message now", function()
	local app = open(true)
	app:command("forge_turns_stub.queue_two")
	settle(app)
	app:click(BOX)
	app:key("Enter")
	settle(app)
	-- The top of the queue, not the newest; once.
	expect(calls(app)).to_contain("queue:s1:now:q1")
	expect(calls(app):find("queue:s1:now:q2", 1, true)).to_be(nil)
	expect(calls(app):find("interrupt:", 1, true)).to_be(nil)
end)

test("a message entered twice is queued, then sent now", function()
	local app = open(true)
	app:type(BOX, "do this instead")
	app:key("Enter")
	settle(app)
	expect(calls(app)).to_contain("send:s1:do this instead")
	-- (The host's queue, with what was sent in it.)
	app:command("forge_turns_stub.queue_two")
	settle(app)
	app:key("Enter")
	settle(app)
	expect(calls(app)).to_contain("queue:s1:now:q1")
end)

test("an empty Enter does nothing with no turn running, or nothing queued", function()
	local idle = open(false)
	idle:command("forge_turns_stub.queue_two")
	settle(idle)
	idle:click(BOX)
	idle:key("Enter")
	settle(idle)
	expect(calls(idle):find(":now:", 1, true)).to_be(nil)
	expect(calls(idle):find("send:", 1, true)).to_be(nil)

	local running = open(true)
	running:click(BOX)
	running:key("Enter")
	settle(running)
	expect(calls(running):find(":now:", 1, true)).to_be(nil)
	expect(calls(running):find("interrupt:", 1, true)).to_be(nil)
end)

test("a first message that's held, or a host that can't, is left alone", function()
	local held = open(true)
	held:command("forge_turns_stub.queue_held")
	settle(held)
	held:click(BOX)
	held:key("Enter")
	settle(held)
	expect(calls(held):find(":now:", 1, true)).to_be(nil)

	local old = open(true)
	old:command("forge_turns_stub.queue_old")
	settle(old)
	old:click(BOX)
	old:key("Enter")
	settle(old)
	expect(calls(old):find(":now:", 1, true)).to_be(nil)
end)

test("the newest row's own action stays on its key", function()
	local app = open(true)
	app:command("forge_turns_stub.queue_two")
	settle(app)
	app:click(BOX)
	app:key("cmd+enter")
	settle(app)
	expect(calls(app)).to_contain("queue:s1:send:q2")
	expect(calls(app):find(":now:", 1, true)).to_be(nil)
end)

test("a queued row is sent now from its own button while a turn runs", function()
	local app = open(true)
	app:command("forge_turns_stub.queue_two")
	settle(app)
	app:hover('role:listitem "2. Second queued"')
	settle(app)
	expect(app:has('role:listitem "2. Second queued" >> role:button "Steer"')).to_be(true)
	expect(app:has('role:listitem "2. Second queued" >> role:button "Send now (interrupt)"')).to_be(true)
	app:click('role:listitem "2. Second queued" >> role:button "Send now (interrupt)"')
	settle(app)
	expect(calls(app)).to_contain("queue:s1:now:q2")
	expect(calls(app):find("queue:s1:send:", 1, true)).to_be(nil)
end)

test("a queued row has no duplicate Send now (interrupt) button when the agent cannot steer", function()
	local app = open(true)
	app:command("forge_turns_stub.queue_two")
	settle(app)
	local s = table.clone(app:state("chat.session") or {})
	s.steers = false
	app:set_state("chat.session", s)
	settle(app)
	app:hover('role:listitem "1. First queued"')
	settle(app)
	expect(app:has('role:listitem "1. First queued" >> role:button "Send now"')).to_be(true)
	expect(app:has('role:listitem "1. First queued" >> role:button "Steer"')).to_be(false)
	expect(app:has('role:button "Send now (interrupt)"')).to_be(false)
end)

test("a queued row has no duplicate Send now (interrupt) button when it reconfigures or carries cargo", function()
	local app = open(true)
	local s = table.clone(app:state("chat.session") or {})
	s.steers = true
	s.queue = {
		{ id = "q1", text = "Switch model", now = true, reconfigures = true },
		{ id = "q2", text = "With file", now = true, cargo = { { id = "c1", kind = "file", name = "note.txt" } } },
		{ id = "q3", text = "Plain steer", now = true },
	}
	app:set_state("chat.session", s)
	settle(app)

	app:hover('role:listitem "1. Switch model"')
	settle(app)
	expect(app:has('role:listitem "1. Switch model" >> role:button "Send now"')).to_be(true)
	expect(app:has('role:listitem "1. Switch model" >> role:button "Send now (interrupt)"')).to_be(false)

	app:hover('role:listitem "2. With file"')
	settle(app)
	expect(app:has('role:listitem "2. With file" >> role:button "Send now"')).to_be(true)
	expect(app:has('role:listitem "2. With file" >> role:button "Send now (interrupt)"')).to_be(false)

	app:hover('role:listitem "3. Plain steer"')
	settle(app)
	expect(app:has('role:listitem "3. Plain steer" >> role:button "Steer"')).to_be(true)
	expect(app:has('role:listitem "3. Plain steer" >> role:button "Send now (interrupt)"')).to_be(true)
end)

test("no row says Send now (interrupt) with no turn to stop, or on a host that can't", function()
	local idle = open(false)
	idle:command("forge_turns_stub.queue_two")
	settle(idle)
	expect(idle:has('role:button "Send now (interrupt)"')).to_be(false)

	local old = open(true)
	old:command("forge_turns_stub.queue_old")
	settle(old)
	expect(old:has('role:button "Send now (interrupt)"')).to_be(false)
end)
