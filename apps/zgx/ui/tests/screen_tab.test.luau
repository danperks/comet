-- Forge: the Screen tab (the `screen-share` patch; screens/panel/
-- forge_screen_pane): the display of the machine hosting the chat, as a tab
-- of the right panel. Its host calls are answered by ui/screen_stub.luau:
-- what was asked is `screen_stub_calls`, what the pointer and keys sent
-- `screen_stub_inputs`.
--
-- As the old desktop's tests state it (crates/ui shell/screen_surface.rs):
-- opening the tab grabs one still and never a stream; live video needs a
-- click; leaving stops it and coming back is a fresh still; a failed grab is
-- a line, never a picture.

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

local function calls(app: any): { string }
	return (app:state("screen_stub_calls") :: any) or {}
end
local function count(list: { string }, what: string): number
	local n = 0
	for _, item in list do
		if item == what then
			n += 1
		end
	end
	return n
end
local function inputs(app: any): { string }
	return (app:state("screen_stub_inputs") :: any) or {}
end

-- The shell, a chat shown, its panel open on its empty page.
local function panel(title: string): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 800)
	app:frames(30)
	expect(app:error()).to_be_nil()
	app:click(`#shell-sidebar >> role:button "{title}"`)
	app:frames(20)
	app:click('#titlebar >> role:button "Panel"')
	expect(app:wait("#panel-open-screen", { timeout_ms = 15000 })).to_be(true)
	app:frames(40)
	return app
end

-- … and the Screen tab opened from it.
local function screen_tab(title: string): any
	local app = panel(title)
	app:click("#panel-open-screen")
	expect(app:wait("#screen-tab", { timeout_ms = 15000 })).to_be(true)
	app:frames(30)
	return app
end

test("Screen tab: the empty panel offers the chat's host's screen; opening it grabs one still and never a stream", function()
	local app = panel("Fix the build")
	-- Nothing is asked of a host before the tab opens.
	expect(#calls(app)).to_be(0)
	expect(app:has('#panel-open-screen >> "Screen"')).to_be(true)
	app:click("#panel-open-screen")
	expect(app:wait("#screen-tab", { timeout_ms = 15000 })).to_be(true)
	app:frames(40)
	-- A tab named for the host (this chat runs on this computer: no device
	-- is named to the engine), one grab, the still on the stage.
	expect(app:has('#panel-strip >> role:tab "MacBook Pro"')).to_be(true)
	expect(app:has('#screen-tab-header >> "MacBook Pro"')).to_be(true)
	expect(count(calls(app), "open:here")).to_be(1)
	expect(app:has("#screen-tab-picture")).to_be(true)
	expect(app:has("#screen-tab-note")).to_be(false)
	-- Later frames ask nothing more, and nothing went live.
	app:frames(60)
	expect(#calls(app)).to_be(1)
	expect(app:has('#screen-tab-live >> "Go live"')).to_be(true)
	expect(app:has("#screen-tab-live-badge")).to_be(false)
	expect(app:error()).to_be_nil()
end)

test("Screen tab: a chat on another device asks that device, by its id", function()
	local app = screen_tab("Ship the release")
	expect(app:has('#panel-strip >> role:tab "devbox"')).to_be(true)
	expect(count(calls(app), "open:box")).to_be(1)
	expect(app:error()).to_be_nil()
end)

test("Screen tab: going live needs a click, shows Live once frames come, and Stop live goes back to the still", function()
	local app = screen_tab("Fix the build")
	app:click("#screen-tab-live")
	app:frames(20)
	expect(count(calls(app), "live:on")).to_be(1)
	-- Asked for, the host not reached yet: the still holds the stage, no badge.
	expect(app:has('#screen-tab-live >> "Stop live"')).to_be(true)
	expect(app:has("#screen-tab-picture")).to_be(true)
	expect(app:has("#screen-tab-live-badge")).to_be(false)
	app:command("screen_stub.frame")
	app:frames(20)
	expect(app:has('#screen-tab-live-badge >> "Live"')).to_be(true)
	app:click("#screen-tab-live")
	app:frames(20)
	expect(count(calls(app), "live:off")).to_be(1)
	expect(app:has('#screen-tab-live >> "Go live"')).to_be(true)
	expect(app:has("#screen-tab-live-badge")).to_be(false)
	-- A click on the still itself goes live too.
	app:click("#screen-tab-stage")
	app:frames(20)
	expect(count(calls(app), "live:on")).to_be(2)
	expect(app:error()).to_be_nil()
end)

test("Screen tab: over a live picture the pointer and the keys go to the host; over a still, or a watch-only link, nothing does", function()
	local app = screen_tab("Ship the release")
	-- A still: a click goes live, and sends the host nothing.
	app:click("#screen-tab-stage")
	app:frames(20)
	expect(#inputs(app)).to_be(0)
	app:command("screen_stub.frame")
	app:frames(20)
	-- Live over a link that carries input: the click is the host's (down
	-- and up), never the toggle's, and the keyboard follows it.
	app:click("#screen-tab-stage")
	app:frames(10)
	expect(count(inputs(app), "down:left")).to_be(1)
	expect(count(inputs(app), "up:left")).to_be(1)
	expect(count(calls(app), "live:off")).to_be(0)
	-- (A key the test presses has no physical key to name: it goes by its
	-- own name.)
	app:key("a")
	app:frames(10)
	expect(count(inputs(app), "key:a")).to_be(1)
	app:wheel("#screen-tab-stage", { dy = 48, mouse = true })
	app:frames(10)
	expect(count(inputs(app), "wheel")).to_be(1)
	-- Stopped from the header, and live again over a link with no input:
	-- the stage is a picture to watch.
	app:click("#screen-tab-live")
	app:frames(20)
	app:command("screen_stub.watch_only")
	app:click("#screen-tab-live")
	app:frames(10)
	app:command("screen_stub.frame")
	app:frames(20)
	local before = #inputs(app)
	app:click("#screen-tab-stage")
	app:key("b")
	app:frames(10)
	local sent = inputs(app)
	expect(count(sent, "down:left")).to_be(1)
	expect(count(sent, "key:b")).to_be(0)
	-- (Only the keyboard leaving the stage is ever told from here on.)
	for i = before + 1, #sent do
		expect(sent[i]).to_be("blur")
	end
	expect(app:error()).to_be_nil()
end)

test("Screen tab: leaving the tab stops it, and coming back is a fresh still", function()
	local app = screen_tab("Fix the build")
	app:click("#screen-tab-live")
	app:frames(10)
	app:command("screen_stub.frame")
	app:frames(20)
	expect(app:has("#screen-tab-live-badge")).to_be(true)
	-- Another chat: this one's view closes (its stream with it).
	app:click('#shell-sidebar >> role:button "Write the docs"')
	app:frames(40)
	expect(count(calls(app), "close")).to_be(1)
	-- Back: a new grab, a still, nothing live.
	app:click('#shell-sidebar >> role:button "Fix the build"')
	expect(eventually(app, function(): boolean
		return count(calls(app), "open:here") == 2
	end)).to_be(true)
	app:frames(30)
	expect(app:has('#screen-tab-live >> "Go live"')).to_be(true)
	expect(app:has("#screen-tab-live-badge")).to_be(false)
	expect(app:error()).to_be_nil()
end)

test("Screen tab: a failed grab shows a line, never a picture, and nothing to go live with", function()
	local lines = {
		sharing_off = "Screen sharing is off on this host. Turn on “Allow screen sharing from my other devices” in its Settings → Devices.",
		outdated = "This host's Zeron cannot share its screen",
		permission = "Allow Screen Recording",
		timed_out = "The screen grab timed out",
		unavailable = "This screen is unavailable",
		permission_host = "Allow Screen Recording on this host",
		no_display = "This host has no display to share",
	}
	for note, line in lines do
		local app = panel("Ship the release")
		app:command(`screen_stub.grab_{note}`)
		app:click("#panel-open-screen")
		expect(app:wait("#screen-tab", { timeout_ms = 15000 })).to_be(true)
		app:frames(30)
		expect(app:has(`#screen-tab-note >> "{line}"`)).to_be(true)
		expect(app:has("#screen-tab-picture")).to_be(false)
		expect(app:has("#screen-tab-live")).to_be(false)
		-- A click on the stage starts nothing.
		app:click("#screen-tab-stage")
		app:frames(10)
		expect(count(calls(app), "live:on")).to_be(0)
		expect(app:error()).to_be_nil()
	end
end)

test("Screen tab: a grab still out says so; a stream the host ends, or whose link fails, falls back to the still and says why", function()
	local app = panel("Ship the release")
	app:command("screen_stub.hold_grab")
	app:click("#panel-open-screen")
	expect(app:wait("#screen-tab", { timeout_ms = 15000 })).to_be(true)
	app:frames(30)
	expect(app:has('#screen-tab-note >> "Grabbing a frame…"')).to_be(true)
	expect(app:has("#screen-tab-live")).to_be(false)
	app:command("screen_stub.land_grab")
	app:frames(20)
	expect(app:has("#screen-tab-picture")).to_be(true)

	app:click("#screen-tab-live")
	app:frames(10)
	app:command("screen_stub.frame")
	app:frames(10)
	app:command("screen_stub.end_stream")
	app:frames(20)
	expect(app:has('#screen-tab-live >> "Go live"')).to_be(true)
	expect(app:has("#screen-tab-picture")).to_be(true)
	expect(app:has('#screen-tab-failure >> "The stream ended"')).to_be(true)

	app:click("#screen-tab-live")
	app:frames(10)
	app:command("screen_stub.fail_stream")
	app:frames(20)
	-- (The transport's own words, as they are.)
	expect(app:has('#screen-tab-failure >> "no private-network route to this screen"')).to_be(true)
	expect(app:has('#screen-tab-live >> "Go live"')).to_be(true)
	expect(app:error()).to_be_nil()
end)
