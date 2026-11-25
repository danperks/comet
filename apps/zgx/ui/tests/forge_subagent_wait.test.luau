-- Forge (`subagent-wait`): a live turn that only waits on the subagents it
-- spawned says "Waiting for N subagents…" under its reply, in its working
-- word's place, with no word, spinner or clock; and its working word again
-- once it works itself. The host counts them (src/forge_subagent_wait.rs);
-- on ui/chat_fixture.luau, `forge_wait_*` put the count on the reply's row.

local SubagentWait = require("../screens/chat/forge_subagent_wait")

test("the line counts the subagents waited on, and is quiet", function()
	local one = SubagentWait.line({ streaming = true, forge_waiting = 1 }, false) :: any
	expect(one.text).to_be("Waiting for 1 subagent…")
	-- (No spinner: the agent isn't working.)
	expect(one.spinner).to_be(nil)
	local three = SubagentWait.line({ streaming = true, forge_waiting = 3 }, false) :: any
	expect(three.text).to_be("Waiting for 3 subagents…")
end)

test("nothing is said of a turn that works itself, a prompt on its way, or a settled reply", function()
	expect(SubagentWait.line({ streaming = true }, false)).to_be(nil)
	expect(SubagentWait.line({ streaming = true, forge_waiting = 0 }, false)).to_be(nil)
	expect(SubagentWait.line({ streaming = true, forge_waiting = 2 }, true)).to_be(nil)
	expect(SubagentWait.line({ streaming = false, forge_waiting = 2 }, false)).to_be(nil)
end)

-- The transcript's foot, under the newest reply: what it says.
local function says(app: any, words: string): boolean
	return app:has(`#transcript >> ~"{words}"`)
end

local function replying(): any
	local app = mount("chat_fixture.luau")
	app:resize(960, 760)
	app:command("go_s2")
	app:frames(30)
	app:command("start_reply")
	app:frames(20)
	return app
end

test("a reply waiting on its subagents says so, not its working word", function()
	local app = replying()
	expect(app:has('#transcript >> "Working"')).to_be(true)
	app:command("forge_wait_2")
	app:frames(20)
	expect(says(app, "Waiting for 2 subagents…")).to_be(true)
	expect(app:has('#transcript >> "Working"')).to_be(false)
	-- One finishes: the count follows in place.
	app:command("forge_wait_1")
	app:frames(20)
	expect(says(app, "Waiting for 1 subagent…")).to_be(true)
	expect(says(app, "Waiting for 2")).to_be(false)
	-- The turn works again itself: its working word is back.
	app:command("forge_wait_none")
	app:frames(20)
	expect(says(app, "Waiting for")).to_be(false)
	expect(app:has('#transcript >> "Working"')).to_be(true)
	expect(app:error()).to_be(nil)
end)

test("a turn whose host stopped reporting reads as interrupted, not waiting", function()
	local app = replying()
	app:command("forge_wait_2")
	app:frames(20)
	app:command("reply_stalls")
	app:frames(30)
	expect(says(app, "Interrupted")).to_be(true)
	expect(says(app, "Waiting for")).to_be(false)
end)

test("the line goes with the turn", function()
	local app = replying()
	app:command("forge_wait_2")
	app:frames(20)
	app:command("end_reply")
	app:frames(30)
	expect(says(app, "Waiting for")).to_be(false)
	expect(app:error()).to_be(nil)
end)
