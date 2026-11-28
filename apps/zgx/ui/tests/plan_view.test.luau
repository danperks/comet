-- (Forge: `plan-view`.) The panel's Plan tab (screens/panel/plan), on
-- ui/plan_fixture.luau: the tab shows the chat's newest write-up, the home
-- offers it once there is one, it comes forward as one arrives (never on a
-- first look), and Build shows while the plan waits and no turn runs, and
-- asks the host to build it.

local function calls(app: any): string
	return tostring(app:state("calls") or "")
end

local function eventually(app: any, ok: () -> boolean, ms: number?): boolean
	local tries = math.ceil((ms or 15000) / 50)
	for _ = 1, tries do
		if ok() then
			return true
		end
		app:wait('"never shown, only waited past"', { timeout_ms = 50 })
	end
	return ok()
end

local function panel(app: any): any
	return ((app:state("panel_sessions") :: any) or {})["chat:chat-1"] or { tabs = {} }
end

-- The kinds of the chat's panel tabs, in order ("files,plan").
local function kinds(app: any): string
	local out: { string } = {}
	for _, t in panel(app).tabs do
		table.insert(out, t.kind)
	end
	return table.concat(out, ",")
end

-- The kind of the tab in front ("" on the home).
local function front(app: any): string
	local s = panel(app)
	for _, t in s.tabs do
		if t.id == s.active then
			return t.kind
		end
	end
	return ""
end

local function panel_open(app: any): boolean
	return ((app:state("shell_panel_open") :: any) or {})["chat-1"] == true
end

local function mounted(): any
	local app = mount("plan_fixture.luau")
	app:resize(720, 800)
	expect(app:wait("#panel-empty", { timeout_ms = 15000 })).to_be(true)
	app:frames(10)
	return app
end

-- A chat watched from before its plan: the whole transcript read, none in
-- it, then one written.
local function arrived(app: any)
	app:command("plan_none")
	app:frames(5)
	app:command("plan_first")
	expect(app:wait("#plan-tab", { timeout_ms = 15000 })).to_be(true)
	app:frames(10)
end

-- The old `only_a_write_up_the_previous_frame_lacked_brings_the_pane_forward`
-- (crates/ui/src/plan.rs): each case, as the fixture asks the rule.
test("only a write-up the last look lacked brings the tab forward", function()
	local app = mounted()
	local said = app:state("test_arrived") :: any
	expect(said.lacked_then_has).to_be(true)
	expect(said.lacked_then_lacks).to_be(false)
	expect(said.had_then_has).to_be(false)
	-- (A first look seeds.)
	expect(said.first_look_has).to_be(false)
end)

test("a write-up arriving in the chat being watched opens its Plan tab in front", function()
	local app = mounted()
	app:command("plan_none")
	app:frames(5)
	expect(kinds(app)).to_be("")
	expect(app:has("#panel-open-plan")).to_be(false)
	app:command("plan_first")
	expect(app:wait("#plan-tab", { timeout_ms = 15000 })).to_be(true)
	expect(kinds(app)).to_be("plan")
	expect(front(app)).to_be("plan")
	expect(panel_open(app)).to_be(true)
	-- The tab is titled Plan, and shows the write-up.
	expect(app:has('#panel-strip >> role:tab "Plan"')).to_be(true)
	expect(app:has('#plan-tab-body >> "Import contacts from CSV"')).to_be(true)
	expect(app:has('#plan-tab-body >> "Duplicate emails: skip and report them, never overwrite."')).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("a first look at a chat that planned long ago stays quiet, and the home offers the tab", function()
	local app = mounted()
	-- Its newest entries first (no plan in them, the rest not yet read),
	-- then the whole of it, the plan in its history.
	app:command("plan_tail")
	app:frames(5)
	app:command("plan_first")
	app:frames(10)
	expect(kinds(app)).to_be("")
	expect(panel_open(app)).to_be(false)
	-- The home offers it now; a click opens it, once.
	expect(app:wait("#panel-open-plan", { timeout_ms = 15000 })).to_be(true)
	app:click("#panel-open-plan")
	expect(app:wait("#plan-tab", { timeout_ms = 15000 })).to_be(true)
	expect(kinds(app)).to_be("plan")
	expect(app:has('#plan-tab-body >> "Import contacts from CSV"')).to_be(true)
	-- A newer write-up shows in the same tab: the latest wins.
	app:command("plan_second")
	expect(app:wait('#plan-tab-body >> "Import contacts, take two"', { timeout_ms = 15000 })).to_be(true)
	expect(app:has('#plan-tab-body >> "Import contacts from CSV"')).to_be(false)
	expect(kinds(app)).to_be("plan")
end)

test("the home's letter opens the Plan tab once the chat holds a write-up", function()
	local app = mounted()
	app:command("plan_tail")
	app:frames(5)
	app:key("p")
	app:frames(10)
	expect(kinds(app)).to_be("")
	app:command("plan_first")
	expect(app:wait("#panel-open-plan", { timeout_ms = 15000 })).to_be(true)
	app:key("p")
	expect(app:wait("#plan-tab", { timeout_ms = 15000 })).to_be(true)
	expect(kinds(app)).to_be("plan")
end)

test("a plan revised leaves its tab where it is: only one that arrives brings it forward", function()
	local app = mounted()
	arrived(app)
	-- The home in front of it.
	app:click('role:button "New Tab"')
	expect(app:wait("#panel-empty", { timeout_ms = 15000 })).to_be(true)
	expect(front(app)).to_be("")
	-- A revision of a plan it had is not an arrival: the tab stays behind.
	app:command("plan_second")
	app:frames(10)
	expect(front(app)).to_be("")
	-- The plan gone (its entry removed) and one written again: forward, in
	-- the tab it has, never a second.
	app:command("plan_none")
	app:frames(5)
	app:command("plan_first")
	expect(eventually(app, function(): boolean
		return front(app) == "plan"
	end)).to_be(true)
	expect(kinds(app)).to_be("plan")
end)

test("another chat's plan, or none, shows the tab empty", function()
	local app = mounted()
	arrived(app)
	app:command("plan_elsewhere")
	expect(app:wait('"No plan yet"', { timeout_ms = 15000 })).to_be(true)
	expect(app:has("#plan-tab")).to_be(false)
	expect(app:has('"When the agent writes one it shows up here."')).to_be(true)
	app:command("plan_closed")
	app:frames(5)
	expect(app:has('"No plan yet"')).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("Build shows while the plan waits to be built and no turn runs", function()
	local app = mounted()
	arrived(app)
	expect(app:has("#plan-build")).to_be(true)
	-- A turn running: gone, and back when it ends.
	app:command("running_on")
	expect(app:wait("#plan-build", { gone = true, timeout_ms = 15000 })).to_be(true)
	app:command("running_off")
	expect(app:wait("#plan-build", { timeout_ms = 15000 })).to_be(true)
	-- The agent wrote to the tree since the plan: nothing left to build.
	app:command("plan_built")
	expect(app:wait("#plan-build", { gone = true, timeout_ms = 15000 })).to_be(true)
	expect(app:has('#plan-tab-body >> "Import contacts from CSV"')).to_be(true)
end)

test("Build asks the host to build the chat's plan, once", function()
	local app = mounted()
	arrived(app)
	app:click("#plan-build")
	expect(eventually(app, function(): boolean
		return calls(app) == "build:chat-1::::"
	end)).to_be(true)
	-- Pressed: away until its turn is seen, so the plan isn't sent twice.
	expect(app:wait("#plan-build", { gone = true, timeout_ms = 15000 })).to_be(true)
	app:command("running_on")
	app:frames(5)
	app:command("running_off")
	-- The turn over with nothing written to the tree: it waits again.
	expect(app:wait("#plan-build", { timeout_ms = 15000 })).to_be(true)
	expect(calls(app)).to_be("build:chat-1::::")
end)

test("Build takes the composer's unsent model and effort with it", function()
	local app = mounted()
	arrived(app)
	app:command("pick")
	app:frames(5)
	expect(app:state("test_picks")).to_be(1)
	app:click("#plan-build")
	expect(eventually(app, function(): boolean
		return calls(app) == "build:chat-1:codex/gpt:codex:high:plan"
	end)).to_be(true)
	-- Sent with it: the chat has them now.
	expect(eventually(app, function(): boolean
		return app:state("test_picks") == 0
	end)).to_be(true)
end)

test("a Build the host refuses says so, and can be tried again", function()
	local app = mounted()
	arrived(app)
	app:command("build_fails")
	app:command("pick")
	app:frames(5)
	app:click("#plan-build")
	expect(app:wait('"Couldn\'t start the build"', { timeout_ms = 15000 })).to_be(true)
	expect(app:wait("#plan-build", { timeout_ms = 15000 })).to_be(true)
	-- (Nothing sent: the pick is still the composer's.)
	expect(app:state("test_picks")).to_be(1)
	app:command("build_works")
	app:click("#plan-build")
	expect(eventually(app, function(): boolean
		return calls(app) == "build:chat-1:codex/gpt:codex:high:plan,build:chat-1:codex/gpt:codex:high:plan"
	end)).to_be(true)
end)
