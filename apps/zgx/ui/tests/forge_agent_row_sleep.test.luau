-- Forge (agent-row-sleep): an Agent whose coordinator sleeps says so in its
-- sidebar row (screens/shell/forge_agents), in the transcript trailer's
-- words and with its moon, in place of Idle or Paused; needs you, a turn
-- running, an error and a reply not seen still win. The rule
-- (@account/forge_agent_rules), then the row on the shell in
-- ui/shell_fixture.luau: the registry from ui/forge_agents_stub.luau (Ada at
-- work in "ada-chat", Bo paused in "bo-chat"), the chats asleep set as the
-- host publishes them (`fork.sleeps`, src/agent_tools/sleep.rs).

local rules = require("@account/forge_agent_rules")

local SLEEPING = "Sleeping · wakes in 12 minutes"

test("Agent row sleep: a countdown takes the place of Idle and Paused only", function()
	expect(rules.row_line("idle", "Idle", SLEEPING)).to_be(SLEEPING)
	expect(rules.row_line("paused", "Paused", SLEEPING)).to_be(SLEEPING)
	expect(rules.shows_sleep("idle", SLEEPING)).to_be(true)
	expect(rules.shows_sleep("paused", "Waking up…")).to_be(true)
	-- Why a row is not just waiting wins.
	for kind, label in { needs_you = "Needs you", working = "Working · 2 workers", failed = "Error", unread = "New reply" } do
		expect(rules.row_line(kind, label, SLEEPING)).to_be(label)
		expect(rules.shows_sleep(kind, SLEEPING)).to_be(false)
	end
	-- Not asleep: its status, and no moon.
	expect(rules.row_line("idle", "Idle", nil)).to_be("Idle")
	expect(rules.row_line("paused", "Paused", "")).to_be("Paused")
	expect(rules.shows_sleep("idle", nil)).to_be(false)
	expect(rules.shows_sleep("paused", "")).to_be(false)
end)

test("Agent row sleep: the countdown's clock moves only as its words turn", function()
	-- Seconds under a minute and a half: the next second.
	expect(rules.sleep_turns_in(4250)).to_be(251)
	expect(rules.sleep_turns_in(89999)).to_be(1000)
	-- "1 minutes" turns to seconds at a minute and a half, not at the minute.
	expect(rules.sleep_turns_in(90000)).to_be(1)
	expect(rules.sleep_turns_in(100000)).to_be(10001)
	-- Minutes after that: the next whole minute down.
	expect(rules.sleep_turns_in(12 * 60000 + 500)).to_be(501)
	expect(rules.sleep_turns_in(3 * 3600000 + 59999)).to_be(60000)
	-- Due: "Waking up…" until the sleep leaves the list.
	expect(rules.sleep_turns_in(0)).to_be(nil)
	expect(rules.sleep_turns_in(-5000)).to_be(nil)
end)

local function settle(app: any)
	app:frames(30)
end

local function open(): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 900)
	settle(app)
	app:command("forge_agents_stub.registry")
	settle(app)
	return app
end

local function asleep(app: any, sleeps: { any })
	app:set_state("fork.sleeps", sleeps)
	settle(app)
end

local function sleep(chat: string, in_ms: number): any
	local now = os.time() * 1000
	return { id = chat, wake_at = now + in_ms, slept_at = now, reason = "waiting on CI", host = "" }
end

local HOURS = 3 * 3600000 + 20 * 60000

test("Agent row sleep: a paused Agent asleep says when it wakes, with a moon", function()
	local app = open()
	expect(app:tree("#forge-agent-bo")).to_contain("Paused")
	expect(app:count(".forge-agent-moon")).to_be(0)
	asleep(app, { sleep("bo-chat", HOURS) })
	local row = app:tree("#forge-agent-bo")
	expect(row).to_contain("Sleeping · wakes in 3 hours")
	expect(row).never.to_contain("Paused")
	expect(app:count("#forge-agent-bo >> .forge-agent-moon")).to_be(1)
	-- Woken (the sleep leaves the list): as it was.
	asleep(app, {})
	expect(app:tree("#forge-agent-bo")).to_contain("Paused")
	expect(app:count(".forge-agent-moon")).to_be(0)
end)

test("Agent row sleep: an Agent at work keeps its status, and another chat's sleep is nobody's", function()
	local app = open()
	asleep(app, { sleep("ada-chat", HOURS), sleep("s1", HOURS) })
	expect(app:tree("#forge-agent-ada")).to_contain("Working · 2 workers")
	expect(app:tree("#forge-agent-ada")).never.to_contain("Sleeping")
	expect(app:tree("#forge-agent-bo")).to_contain("Paused")
	expect(app:count(".forge-agent-moon")).to_be(0)
end)

test("Agent row sleep: the countdown runs down to Waking up… with nothing asking", function()
	local app = open()
	asleep(app, { sleep("bo-chat", 3000) })
	local row = app:tree("#forge-agent-bo")
	expect(row:find("Sleeping · wakes in %d seconds?") ~= nil).to_be(true)
	-- Past its time and still listed: the prompt is on its way.
	app:wait("#never-shown", { timeout_ms = 4500 })
	app:frames(5)
	expect(app:tree("#forge-agent-bo")).to_contain("Waking up…")
	expect(app:count("#forge-agent-bo >> .forge-agent-moon")).to_be(1)
end)
