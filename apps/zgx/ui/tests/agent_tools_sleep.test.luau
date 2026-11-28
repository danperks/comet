-- `sleep` on the chat page (ui/agent_tools_fixture.luau, the host stubbed):
-- a chat asleep says so over its composer, with when it wakes and what it
-- waits for, and Wake now asks the engine that holds the sleep.

local function settle(app: any)
	app:frames(30)
end

local function open(id: string): any
	local app = mount("agent_tools_fixture.luau")
	app:resize(900, 700)
	app:command(`go_{id}`)
	settle(app)
	return app
end

local function sleep(app: any, s: any)
	app:set_state("agent_tools_stub.sleep", s)
	settle(app)
end

local function calls(app: any, prefix: string): { string }
	local out = {}
	for _, c in (app:state("agent_tools_stub_calls") :: any) or {} do
		if string.sub(c, 1, #prefix) == prefix then
			table.insert(out, c)
		end
	end
	return out
end

local MINUTE = 60 * 1000
local HOUR = 60 * MINUTE
local LINE = "#tool-sleep-s2"

test("sleep: a chat asleep says when it wakes and what it waits for, in its own chat", function()
	local app = open("s2")
	expect(app:has(LINE)).to_be(false)
	-- (Half a minute over: the words hold while the test runs.)
	sleep(app, { chat = "s2", in_ms = 2 * HOUR + 30 * 1000, reason = "the deploy to finish" })
	expect(app:has(LINE)).to_be(true)
	local line = app:tree(LINE)
	expect(line).to_contain("Sleeping · wakes in 2 hours")
	expect(line).to_contain("the deploy to finish")
	expect(app:has(`{LINE} >> role:button "Wake now"`)).to_be(true)
	-- The transcript keeps its room clear.
	expect((app:state("fork_tool_tray_height") :: number) > 0).to_be(true)
	app:command("go_s1")
	settle(app)
	expect(app:has(LINE)).to_be(false)
	expect(app:has("#tool-sleep-s1")).to_be(false)
end)

test("sleep: the wait reads as the engine says it to the agent", function()
	local app = open("s2")
	local function shown(in_ms: number): string
		sleep(app, { chat = "s2", in_ms = in_ms })
		return app:tree(LINE)
	end
	expect(shown(12 * MINUTE + 30 * 1000)).to_contain("Sleeping · wakes in 12 minutes")
	expect(shown(HOUR + 30 * 1000)).to_contain("Sleeping · wakes in 1 hour")
	expect(shown(2 * HOUR + 5 * MINUTE + 30 * 1000)).to_contain("Sleeping · wakes in 2 hours 5 minutes")
	expect(shown(3 * 24 * HOUR + HOUR)).to_contain("Sleeping · wakes in 3 days")
	-- Past its time and still listed: the wake is on its way.
	expect(shown(-1000)).to_contain("Waking up…")
end)

test("sleep: Wake now asks the engine that holds the sleep, and the line goes with it", function()
	local app = open("s2")
	sleep(app, { chat = "s2", in_ms = 2 * HOUR, host = "box" })
	app:click(`{LINE} >> role:button "Wake now"`)
	settle(app)
	expect(calls(app, "fork.sleep.wake")[1]).to_be("fork.sleep.wake:s2:box")
	expect(app:has(LINE)).to_be(false)
	expect(app:state("fork_tool_tray_height")).to_be(0)
end)

test("sleep: a wake that can't be asked says so and stays", function()
	local app = open("s2")
	sleep(app, { chat = "s2", in_ms = 2 * HOUR, reason = "the deploy to finish" })
	app:set_state("agent_tools_stub.answer", "offline")
	app:click(`{LINE} >> role:button "Wake now"`)
	settle(app)
	expect(app:has(LINE)).to_be(true)
	expect(app:tree(LINE)).to_contain("Couldn't wake it. Try again.")
	app:set_state("agent_tools_stub.answer", "ok")
	app:click(`{LINE} >> role:button "Wake now"`)
	settle(app)
	expect(#calls(app, "fork.sleep.wake")).to_be(2)
	expect(app:has(LINE)).to_be(false)
end)
