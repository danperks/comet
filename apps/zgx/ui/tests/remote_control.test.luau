-- Forge: remote control (the `desktop-remote-control` patch). The window
-- (screens/remote, on ui/remote_control_fixture.luau) and the three ways
-- into it from the main window: a computer's ⋯ in Settings → Devices, the
-- Screen tab's header, the command palette. Its host calls are answered by
-- ui/remote_stub.luau (what was asked is `remote_stub_calls`), the view's by
-- ui/screen_stub.luau.
--
-- As the old desktop's tests state it (crates/ui shell/remote_control.rs):
-- the window asks the host what it has, then asks the person (mirror or a
-- new display, remembered or not) unless the host leaves no choice; the
-- toolbar says how the link is and switches displays; Capture keys is on
-- until turned off; Disconnect ends it.

local function calls(app: any): { string }
	return (app:state("remote_stub_calls") :: any) or {}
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

local function window(...: string): any
	local app = mount("remote_control_fixture.luau")
	app:resize(1280, 800)
	app:frames(20)
	expect(app:error()).to_be_nil()
	for _, command in { ... } do
		app:command(command)
		app:frames(10)
	end
	return app
end
local function status(app: any, line: string): boolean
	return app:has(`#remote-status >> "{line}"`)
end

test("Remote control: it asks the host for its displays, then asks which; the answer goes with whether to remember", function()
	local app = window()
	expect(app:has('#remote-name >> "Studio Mini"')).to_be(true)
	expect(status(app, "Asking for its displays…")).to_be(true)
	expect(app:has('#remote-note >> "Asking the host for its displays…"')).to_be(true)
	expect(app:has("#remote-prompt")).to_be(false)
	-- Nothing to switch between, or reconnect to, before a share.
	expect(app:has("#remote-displays")).to_be(false)
	expect(app:has("#remote-reconnect")).to_be(false)

	app:command("remote_stub.listed")
	app:frames(20)
	expect(status(app, "Choose a display")).to_be(true)
	expect(app:has('#remote-prompt >> "Choose a display"')).to_be(true)
	expect(app:has('#remote-choose-mirror >> "Mirror the current display"')).to_be(true)
	expect(app:has(`#remote-choose-mirror >> "See and control what's on its screen now."`)).to_be(true)
	expect(app:has('#remote-choose-new >> "New display"')).to_be(true)
	expect(app:has('#remote-choose-new >> "A separate desktop the size of this window."')).to_be(true)
	expect(app:has('#remote-prompt >> "Remember for this device"')).to_be(true)
	expect(app:has("#remote-note")).to_be(false)

	-- Remembered, and a new display: said to the host as chosen.
	app:click("#remote-remember >> role:switch")
	app:frames(10)
	app:click("#remote-choose-new")
	app:frames(20)
	expect(calls(app)[1]).to_be("choose:newDisplay:true")
	expect(app:has("#remote-prompt")).to_be(false)
	expect(status(app, "Connecting…")).to_be(true)
	expect(app:has('#remote-note >> "Connecting…"')).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("Remote control: not remembered unless asked, and mirroring is the other answer", function()
	local app = window("remote_stub.listed")
	app:click("#remote-choose-mirror")
	app:frames(20)
	expect(calls(app)[1]).to_be("choose:mirror:false")
	expect(app:error()).to_be_nil()
end)

test("Remote control: live, the toolbar says how the link is and a made display's size, and the picture drives the host", function()
	local app = window("remote_stub.listed")
	app:click("#remote-choose-new")
	app:frames(10)
	app:command("screen_stub.frame")
	app:frames(20)
	expect(app:has("#remote-picture")).to_be(true)
	expect(app:has("#remote-note")).to_be(false)
	expect(status(app, "Live")).to_be(true)
	app:command("remote_stub.display")
	app:frames(10)
	expect(status(app, "Live · 1280×764")).to_be(true)
	app:command("remote_stub.link_good")
	app:frames(10)
	expect(status(app, "Good · 12 ms · 1280×764")).to_be(true)
	app:command("remote_stub.link_fair")
	app:frames(10)
	expect(status(app, "Fair · 80 ms · 1280×764")).to_be(true)
	app:command("remote_stub.link_poor")
	app:frames(10)
	expect(status(app, "Poor · 300 ms · 1280×764")).to_be(true)

	-- The pointer and the keys over the picture are the host's.
	app:click("#remote-stage")
	app:key("a")
	app:frames(10)
	local sent = inputs(app)
	expect(count(sent, "down:left")).to_be(1)
	expect(count(sent, "up:left")).to_be(1)
	expect(count(sent, "key:a")).to_be(1)
	expect(app:error()).to_be_nil()
end)

test("Remote control: a made display follows the stage once its size has held still", function()
	local app = window("remote_stub.listed")
	app:click("#remote-choose-new")
	app:frames(10)
	app:command("screen_stub.frame")
	app:command("remote_stub.display")
	app:frames(10)
	local function fits(): { string }
		local out = {}
		for _, call in calls(app) do
			if call:sub(1, 4) == "fit:" then
				table.insert(out, call)
			end
		end
		return out
	end
	expect(eventually(app, function(): boolean
		return #fits() == 1
	end)).to_be(true)
	-- A drag-resize: many sizes, one refit, to the last (the stage is the
	-- window less its toolbar).
	app:resize(1300, 820)
	app:frames(3)
	app:resize(1440, 900)
	app:frames(3)
	expect(eventually(app, function(): boolean
		return #fits() == 2
	end)).to_be(true)
	expect(fits()[2]).to_be("fit:1440x864")
	app:frames(30)
	expect(#fits()).to_be(2)
	expect(app:error()).to_be_nil()
end)

test("Remote control: a link that carries no input is view only", function()
	local app = window("remote_stub.listed", "screen_stub.watch_only")
	app:click("#remote-choose-mirror")
	app:frames(10)
	app:command("screen_stub.frame")
	app:frames(20)
	expect(status(app, "View only (no QUIC route)")).to_be(true)
	app:click("#remote-stage")
	app:key("a")
	app:frames(10)
	expect(count(inputs(app), "down:left")).to_be(0)
	expect(count(inputs(app), "key:a")).to_be(0)
	expect(app:error()).to_be_nil()
end)

test("Remote control: the toolbar switches displays where the host has both, and steps through several monitors", function()
	local app = window("remote_stub.listed")
	app:click("#remote-choose-mirror")
	app:frames(20)
	expect(app:has('#remote-displays >> #remote-mirror >> "Mirror"')).to_be(true)
	expect(app:has('#remote-displays >> #remote-new-display >> "New display"')).to_be(true)
	expect(app:has("#remote-next-display")).to_be(false)
	app:click("#remote-new-display")
	app:frames(10)
	expect(count(calls(app), "switch:newDisplay")).to_be(1)
	app:click("#remote-mirror")
	app:frames(10)
	expect(count(calls(app), "switch:mirror")).to_be(1)
	app:command("remote_stub.several")
	app:frames(10)
	app:click('#remote-next-display >> "Next display"')
	app:frames(10)
	expect(count(calls(app), "next_display")).to_be(1)
	expect(app:error()).to_be_nil()
end)

-- The `ios-screen-share-overhaul` patch's desktop part: a third display, the
-- host's own desktop in the window's shape, offered only where the host
-- says it can.
test("Remote control: a host that can fit a mirror offers it, in the prompt and the toolbar; one that can't never does", function()
	local plain = window("remote_stub.listed")
	expect(plain:has("#remote-choose-mirror-fitted")).to_be(false)
	plain:click("#remote-choose-mirror")
	plain:frames(20)
	expect(plain:has("#remote-displays")).to_be(true)
	expect(plain:has("#remote-mirror-fitted")).to_be(false)

	local app = window("remote_stub.listed_fitted")
	expect(app:has('#remote-choose-mirror-fitted >> "Mirror, fitted to this window"')).to_be(true)
	expect(app:has('#remote-choose-mirror-fitted >> "Its own desktop, resized to this window. Its monitor shows it letterboxed meanwhile."')).to_be(true)
	app:click("#remote-choose-mirror-fitted")
	app:frames(20)
	expect(calls(app)[1]).to_be("choose:mirrorFitted:false")
	-- The toolbar: between the other two.
	expect(app:has('#remote-displays >> #remote-mirror-fitted >> "Mirror, fitted"')).to_be(true)
	app:click("#remote-mirror")
	app:frames(10)
	app:click("#remote-mirror-fitted")
	app:frames(10)
	expect(count(calls(app), "switch:mirrorFitted")).to_be(1)
	expect(app:error()).to_be_nil()
end)

test("Remote control: a host that can only mirror starts at once, with nothing to choose", function()
	local app = window("remote_stub.mirrors")
	expect(app:has("#remote-prompt")).to_be(false)
	expect(app:has("#remote-displays")).to_be(false)
	expect(status(app, "Connecting…")).to_be(true)
	expect(#calls(app)).to_be(0)
	expect(app:error()).to_be_nil()
end)

test("Remote control: a host it can't show is one honest line", function()
	local lines = {
		sharing_off = "Screen sharing is off on this host. Turn on “Allow screen sharing from my other devices” in its Settings → Devices.",
		outdated = "This host's Zeron cannot share its screen",
		permission_host = "Allow Screen Recording on this host",
		no_display = "This host has no display to share",
		starting = "Zeron is still starting",
	}
	for note, line in lines do
		local app = window(`remote_stub.unavailable_{note}`)
		expect(status(app, "Unavailable")).to_be(true)
		expect(app:has(`#remote-note >> "{line}"`)).to_be(true)
		expect(app:has("#remote-picture")).to_be(false)
		expect(app:has("#remote-prompt")).to_be(false)
		expect(app:error()).to_be_nil()
	end
end)

test("Remote control: a share the host ends, or that fails, says so and reconnects", function()
	local app = window("remote_stub.listed")
	app:click("#remote-choose-mirror")
	app:frames(10)
	app:command("screen_stub.frame")
	app:frames(10)
	expect(app:has("#remote-reconnect")).to_be(false)
	app:command("remote_stub.ended")
	app:frames(20)
	expect(status(app, "Disconnected")).to_be(true)
	expect(app:has('#remote-note >> "The remote desktop ended the session."')).to_be(true)
	expect(app:has("#remote-displays")).to_be(false)
	app:click('#remote-reconnect >> "Reconnect"')
	app:frames(20)
	expect(count(calls(app), "reconnect")).to_be(1)
	expect(status(app, "Connecting…")).to_be(true)
	expect(app:has("#remote-reconnect")).to_be(false)

	-- Its link failing: the transport's words where the picture was.
	app:command("remote_stub.failed")
	app:frames(20)
	expect(status(app, "Failed")).to_be(true)
	expect(app:has('#remote-note >> "no private-network route to this screen"')).to_be(true)
	app:click("#remote-reconnect")
	app:frames(10)
	expect(count(calls(app), "reconnect")).to_be(2)
	expect(app:error()).to_be_nil()
end)

test("Remote control: Capture keys is on until turned off, and the stage keeps driving either way", function()
	local app = window("remote_stub.listed")
	app:click("#remote-choose-mirror")
	app:frames(10)
	app:command("screen_stub.frame")
	app:frames(20)
	expect(app:has('#remote-capture-keys >> "Capture keys"')).to_be(true)
	app:click("#remote-stage")
	app:key("a")
	app:frames(10)
	expect(count(inputs(app), "key:a")).to_be(1)
	-- Off: the stage is built again, still the host's to drive.
	app:click("#remote-capture-keys")
	app:frames(20)
	expect(app:count("#remote-stage")).to_be(1)
	expect(app:has("#remote-picture")).to_be(true)
	app:click("#remote-stage")
	app:key("b")
	app:frames(10)
	expect(count(inputs(app), "key:b")).to_be(1)
	expect(app:error()).to_be_nil()
end)

test("Remote control: full screen and Disconnect are the window's", function()
	local app = window("remote_stub.listed")
	app:click('#remote-full-screen >> "Full screen"')
	app:frames(10)
	expect(count(calls(app), "full_screen:true")).to_be(1)
	app:click('#remote-disconnect >> "Disconnect"')
	app:frames(10)
	expect(count(calls(app), "disconnect")).to_be(1)
	expect(app:error()).to_be_nil()
end)

-- The ways in, from the main window (ui/shell_fixture.luau).

local PAGE = "#settings-page"

-- A row's ⋯ opened, its menu settled.
local function menu(app: any, name: string)
	app:click(`{PAGE} >> role:button "More for {name}"`)
	expect(app:wait('role:menu >> role:button "Rename"', { timeout_ms = 15000 })).to_be(true)
	app:wait('"nothing"', { timeout_ms = 400 })
end

local function devices(...: string): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 900)
	app:frames(30)
	app:command("settings_stub.sign_in")
	for _, command in { ... } do
		app:command(command)
	end
	app:command("shell.settings")
	app:frames(20)
	app:click('#settings-nav >> role:tab "Devices"')
	app:frames(30)
	return app
end

test("Remote control: Settings → Devices opens a computer's, and forgets a display once one is remembered", function()
	local app = devices("remote_stub.remember_box")
	-- This computer: remote control, and nothing remembered to forget.
	menu(app, "MacBook Pro")
	expect(app:has('role:menu >> role:button "Remote control"')).to_be(true)
	expect(app:has('role:menu >> "Forget display"')).to_be(false)
	app:click('role:menu >> role:button "Remote control"')
	app:frames(20)
	expect(calls(app)[1]).to_be("open:mac")

	-- devbox, with a display remembered: forgotten, the row goes.
	menu(app, "devbox")
	expect(app:has('role:menu >> "Forget display"')).to_be(true)
	app:click('role:menu >> "Forget display"')
	app:frames(20)
	expect(calls(app)[2]).to_be("forget:box")
	menu(app, "devbox")
	expect(app:has('role:menu >> role:button "Remote control"')).to_be(true)
	expect(app:has('role:menu >> "Forget display"')).to_be(false)
	expect(app:error()).to_be_nil()
end)

test("Remote control: the Screen tab's header opens its host's, stopping the tab's stream first", function()
	local app = mount("shell_fixture.luau")
	app:resize(1200, 800)
	app:frames(30)
	app:click('#shell-sidebar >> role:button "Fix the build"')
	app:frames(20)
	app:click('#titlebar >> role:button "Panel"')
	expect(app:wait("#panel-open-screen", { timeout_ms = 15000 })).to_be(true)
	app:frames(40)
	app:click("#panel-open-screen")
	expect(app:wait("#screen-tab", { timeout_ms = 15000 })).to_be(true)
	app:frames(30)
	app:click("#screen-tab-live")
	app:frames(10)
	app:command("screen_stub.frame")
	app:frames(20)
	expect(app:has("#screen-tab-live-badge")).to_be(true)

	app:click('#screen-tab-remote >> "Remote control"')
	app:frames(20)
	expect(count(calls(app), "open:mac")).to_be(1)
	local screen = (app:state("screen_stub_calls") :: any) or {}
	expect(count(screen, "live:off")).to_be(1)
	expect(app:has("#screen-tab-live-badge")).to_be(false)
	expect(app:error()).to_be_nil()
end)

test("Remote control: the command palette's row opens a page of your computers", function()
	local app = mount("shell_fixture.luau")
	app:resize(1200, 800)
	app:frames(30)
	app:command("shell.palette")
	app:frames(20)
	app:type("#palette-search", "remote")
	app:frames(30)
	expect(app:has('#palette-list >> role:option "Remote control…"')).to_be(true)
	app:click('#palette-list >> role:option "Remote control…"')
	app:frames(30)
	expect(app:has('#palette-list >> role:option "MacBook Pro"')).to_be(true)
	expect(app:has('#palette-list >> role:option "devbox"')).to_be(true)
	app:click('#palette-list >> role:option "devbox"')
	app:frames(20)
	expect(calls(app)[1]).to_be("open:box")
	expect(app:error()).to_be_nil()
end)

test("Remote control: the palette finds it by a computer's name", function()
	local app = mount("shell_fixture.luau")
	app:resize(1200, 800)
	app:frames(30)
	app:command("shell.palette")
	app:frames(20)
	app:type("#palette-search", "devbox")
	app:frames(30)
	expect(app:has('#palette-list >> role:option "Remote control…"')).to_be(true)
	expect(app:error()).to_be_nil()
end)
