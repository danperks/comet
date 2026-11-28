-- Forge `turn-recovery`: a prompt whose turn ended without showing anything
-- is back in the empty composer, a line under the transcript saying why; a
-- turn stopped
-- part-way through an answer offers "Stopped. Continue", which sends
-- "Continue where you left off." on the same session. On the chat's fixture
-- (ui/chat_fixture.luau, ui/forge_turns_stub.luau: the host's `forge.turn`).

local Rules = require("../screens/chat/forge_turn_rules")

local BOX = 'role:textbox "Message"'
local BACK = '~"No reply came back, so your message is in the box again."'
local CONTINUE = '#forge-turn-stopped >> role:button "Continue"'

local function settle(app: any)
	app:frames(30)
end

local function calls(app: any): string
	return tostring(app:state("calls") or "")
end

-- The chat open; a reply being written if `running`.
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

-- crates/ui `turn_recovery.rs` `silence_hands_back_only_into_an_empty_box`
-- (the host's half: src/chat/turn_recovery.rs `silence_hands_back`).
test("silence hands back only into an empty box", function()
	expect(Rules.hands_back("", 0)).to_be(true)
	expect(Rules.hands_back("their new prompt", 0)).to_be(false)
	expect(Rules.hands_back("", 1)).to_be(false)
end)

test("the line for a prompt handed back goes as its words are edited, or its chat left", function()
	local handed = { chat = "c", draft = "fix the sidebar" }
	expect(Rules.handed_shows(handed, "c", "fix the sidebar")).to_be(true)
	expect(Rules.handed_shows(handed, "c", "fix it")).to_be(false)
	expect(Rules.handed_shows(handed, "d", "fix the sidebar")).to_be(false)
	expect(Rules.handed_shows(nil, "c", "fix the sidebar")).to_be(false)
end)

-- crates/ui `turn_recovery.rs`
-- `continue_is_offered_after_a_stop_until_something_is_typed`.
test("Continue is offered after a stop until something is typed", function()
	local offer = { stopped = "a1", running = false, queued = 0, text = "", cargo = 0, busy = false }
	local function with(change: { [string]: any }): any
		local o = table.clone(offer) :: any
		for k, v in change do
			o[k] = v
		end
		return o
	end
	expect(Rules.continue_offered(offer)).to_be(true)
	expect(Rules.continue_offered(with { text = "  \n" })).to_be(true)
	expect(Rules.continue_offered(with { text = "other" })).to_be(false)
	expect(Rules.continue_offered(with { cargo = 1 })).to_be(false)
	-- A turn running, or a message queued to run instead.
	expect(Rules.continue_offered(with { running = true })).to_be(false)
	expect(Rules.continue_offered(with { queued = 1 })).to_be(false)
	-- The composer on something else (an edit, a question).
	expect(Rules.continue_offered(with { busy = true })).to_be(false)
	-- No reply cut short.
	local none = with {}
	none.stopped = nil
	expect(Rules.continue_offered(none)).to_be(false)
	expect(Rules.RESUME_PROMPT).to_be("Continue where you left off.")
end)

test("a prompt whose turn showed nothing is back in the empty composer, with why", function()
	local app = open(false)
	expect(app:has(BACK)).to_be(false)
	app:command("forge_turns_stub.silent")
	settle(app)
	expect(app:text(BOX)).to_be("fix the sidebar")
	expect(app:has(BACK)).to_be(true)
	-- Taken: the host says it once.
	expect(tostring(app:state("forge_turns_taken"))).to_be("s1:m1,")
	-- Its words edited: the line goes, and stays gone.
	app:click(BOX)
	app:key("Backspace")
	settle(app)
	expect(app:text(BOX)).to_be("fix the sideba")
	expect(app:has(BACK)).to_be(false)
	app:type(BOX, "r")
	settle(app)
	expect(app:text(BOX)).to_be("fix the sidebar")
	expect(app:has(BACK)).to_be(false)
end)

test("with something typed, the silent prompt is let go", function()
	local app = open(false)
	app:type(BOX, "their new prompt")
	settle(app)
	app:command("forge_turns_stub.silent")
	settle(app)
	expect(app:text(BOX)).to_be("their new prompt")
	expect(app:has(BACK)).to_be(false)
	expect(tostring(app:state("forge_turns_taken"))).to_be("s1:m1,")
end)

test("a turn stopped part-way offers Continue, which sends the resume prompt", function()
	local app = open(true)
	expect(app:has('~"Stopped."')).to_be(false)
	app:command("forge_turns_stub.stopped")
	settle(app)
	expect(app:has('~"Stopped."')).to_be(true)
	-- Said under the transcript, not in the composer's alerts.
	expect(app:has('role:button "Open Alerts"')).to_be(false)
	app:click(CONTINUE)
	settle(app)
	expect(calls(app)).to_contain("send:s1:Continue where you left off.")
	-- Nothing of it was put in the composer.
	expect(app:text(BOX)).to_be("")
end)

test("Continue goes once something is typed, or a message waits to run instead", function()
	local typed = open(true)
	typed:command("forge_turns_stub.stopped")
	settle(typed)
	expect(typed:has('~"Stopped."')).to_be(true)
	typed:type(BOX, "other")
	settle(typed)
	expect(typed:has('~"Stopped."')).to_be(false)

	local queued = open(true)
	queued:command("forge_turns_stub.stopped")
	queued:command("forge_turns_stub.queue_two")
	settle(queued)
	expect(queued:has('~"Stopped."')).to_be(false)
	expect(queued:has(CONTINUE)).to_be(false)
end)

test("a turn that runs, or one stopped with a message cancelled, is told apart", function()
	-- Running: nothing to continue.
	local running = open(true)
	expect(running:has('~"Stopped."')).to_be(false)
	-- Stopped, with a steered message cancelled: both say so.
	local app = open(true)
	app:command("forge_turns_stub.stopped")
	app:command("forge_turns_stub.stop_cancels")
	settle(app)
	expect(app:has('~"Stopped."')).to_be(true)
	expect(app:has('~"Not sent: stopped before it ran"')).to_be(true)
end)
