-- Forge: Settings → Devices → This device: "Allow screen sharing from my
-- other devices" (ui/screens/settings/screen_share.luau), the old desktop's
-- `the_switch_mirrors_this_engine_and_reverts_a_failed_save`. Off until
-- turned on; the switch mirrors what the engine keeps, a flip shows at once
-- and goes to it, and one it doesn't keep puts the switch back and says so.
-- With no engine to ask, it says so and does nothing. On the shell in
-- ui/shell_fixture.luau, the calls answered by ui/screen_stub.luau.

local PAGE = "#settings-page"
local NAV = "#settings-nav"
local LABEL = "Allow screen sharing from my other devices"
local SWITCH = `{PAGE} >> role:switch "{LABEL}"`

local function open(before: { string }?): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 900)
	app:frames(30)
	app:command("settings_stub.sign_in")
	for _, c in before or {} do
		app:command(c)
	end
	app:command("shell.settings")
	app:frames(20)
	app:click(`{NAV} >> role:tab "Devices"`)
	app:frames(30)
	return app
end

local function shows(app: any, scope: string, text: string): boolean
	return app:tree(scope):find(text, 1, true) ~= nil
end

local function calls(app: any): { string }
	return (app:state("screen_stub_calls") :: any) or {}
end

local function count(app: any, entry: string): number
	local n = 0
	for _, c in calls(app) do
		if c == entry then
			n += 1
		end
	end
	return n
end

local function on(app: any): boolean
	return not string.find(app:tree(SWITCH), "unchecked", 1, true)
end

test("the switch mirrors this engine, off until turned on, and a flip goes to it", function()
	local app = open()
	-- Under the devices, in a section of its own, saying what it lets in.
	expect(shows(app, PAGE, "This device")).to_be(true)
	expect(app:has(`{PAGE} >> #setting-screen_sharing >> "Lets your other signed-in devices view this screen and control its mouse and keyboard. Off by default."`)).to_be(true)
	-- Read from the engine as the page opens, and off.
	expect(count(app, "sharing") >= 1).to_be(true)
	expect(on(app)).to_be(false)
	expect(app:state("screen_stub_allow")).to_be(false)
	-- A flip: on, and the engine keeps it.
	app:click(SWITCH)
	app:frames(10)
	expect(count(app, "set_sharing:true")).to_be(1)
	expect(on(app)).to_be(true)
	expect(app:state("screen_stub_allow")).to_be(true)
	-- Left and come back to: still what the engine keeps.
	app:click(`{NAV} >> role:tab "General"`)
	app:frames(20)
	app:click(`{NAV} >> role:tab "Devices"`)
	app:frames(30)
	expect(on(app)).to_be(true)
	-- And off again.
	app:click(SWITCH)
	app:frames(10)
	expect(count(app, "set_sharing:false")).to_be(1)
	expect(on(app)).to_be(false)
	expect(app:state("screen_stub_allow")).to_be(false)
end)

test("a save the engine doesn't keep puts the switch back and says so", function()
	local app = open()
	app:command("screen_stub.refuse_next")
	app:click(SWITCH)
	app:frames(20)
	expect(count(app, "set_sharing:true")).to_be(1)
	expect(on(app)).to_be(false)
	expect(app:state("screen_stub_allow")).to_be(false)
	expect(app:wait('"Couldn\'t save that"', { timeout_ms = 5000 })).to_be(true)
	-- The next one goes.
	app:click(SWITCH)
	app:frames(10)
	expect(on(app)).to_be(true)
	expect(app:state("screen_stub_allow")).to_be(true)
end)

test("with no engine to ask, the row says so and the switch does nothing", function()
	local app = open({ "screen_stub.offline" })
	expect(shows(app, PAGE, "Zeron isn't running on this computer.")).to_be(true)
	expect(on(app)).to_be(false)
	app:click(SWITCH)
	app:frames(10)
	expect(count(app, "set_sharing:true")).to_be(0)
	expect(on(app)).to_be(false)
end)

test("Settings' search finds the switch, under its section", function()
	local app = open()
	app:type(`{NAV} >> #settings-search`, "screen sharing")
	app:frames(20)
	expect(app:has(`#settings-search-results >> "{LABEL}"`)).to_be(true)
	expect(shows(app, "#settings-search-results", "Devices · This device")).to_be(true)
end)
