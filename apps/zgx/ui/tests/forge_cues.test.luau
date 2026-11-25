-- Forge (sound-pack): the interface's cues (ds/cues). A primary or danger
-- button is heard going down and coming up, a switch as it flips, a menu's
-- row as the pointer comes onto it; a quieter button, a disabled control
-- and a row left are not. What a control did before it still does. On the
-- controls alone (ui/forge_cues_fixture.luau), then on the shell: a new
-- session's arrival, and Settings → Notifications' two switches
-- (ui/shell_fixture.luau, ui/settings_stub.luau).
--
-- (Whether a cue then sounds, its switch and a tick's 150 ms, is the
-- host's: src/forge_sounds.rs.)

local function played(app: any): { string }
	return (app:state("forge_cues_stub_played") :: any) or {}
end

local function clicks(app: any): { string }
	return (app:state("forge_cues_clicks") :: any) or {}
end

local function controls(): any
	local app = mount("forge_cues_fixture.luau")
	app:resize(640, 520)
	app:frames(5)
	return app
end

test("a primary or danger button is heard down and up, and still clicks", function()
	local app = controls()
	app:click("#primary")
	app:frames(3)
	expect(played(app)).to_equal({ "press", "release" })
	expect(clicks(app)).to_equal({ "primary" })
	app:click("#danger")
	app:frames(3)
	expect(played(app)).to_equal({ "press", "release", "press", "release" })
	expect(clicks(app)).to_equal({ "primary", "danger" })
	-- A press of its own is kept, after the cue.
	app:click("#own")
	app:frames(3)
	expect(played(app)).to_equal({ "press", "release", "press", "release", "press", "release" })
	expect(clicks(app)).to_equal({ "primary", "danger", "own-press", "own-release" })
end)

test("a quieter button and a disabled one make no sound", function()
	local app = controls()
	app:click("#secondary")
	app:click("#ghost")
	app:click("#disabled")
	app:frames(3)
	expect(played(app)).to_equal({})
	expect(clicks(app)).to_equal({ "secondary", "ghost" })
end)

test("a switch is heard as it flips, by the pointer or the keys", function()
	local app = controls()
	app:click('role:switch "Frosted"')
	app:frames(3)
	expect(played(app)).to_equal({ "toggle" })
	expect(app:state("forge_cues_switch")).to_be(true)
	expect(clicks(app)).to_equal({ "switch" })
	app:key(" ")
	app:frames(3)
	expect(played(app)).to_equal({ "toggle", "toggle" })
	expect(app:state("forge_cues_switch")).to_be(false)
end)

test("a menu's row ticks as the pointer comes onto it, not as it leaves or over a disabled one", function()
	local app = controls()
	app:hover("#row-one")
	app:frames(3)
	expect(played(app)).to_equal({ "tick" })
	app:hover("#row-two")
	app:frames(3)
	expect(played(app)).to_equal({ "tick", "tick" })
	app:hover("#row-off")
	app:frames(3)
	app:hover("#away")
	app:frames(3)
	expect(played(app)).to_equal({ "tick", "tick" })
	-- A row's own hover is kept, in and out.
	app:hover("#row-own")
	app:frames(3)
	app:hover("#away")
	app:frames(3)
	expect(played(app)).to_equal({ "tick", "tick", "tick" })
	expect(clicks(app)).to_equal({ "row-own-in", "row-own-out" })
	-- A row lit as zgx's own items are.
	app:hover("#lit-one")
	app:frames(3)
	expect(played(app)).to_equal({ "tick", "tick", "tick", "tick" })
	expect(app:state("forge_cues_lit")).to_be(1)
	app:hover("#lit-off")
	app:frames(3)
	expect(played(app)).to_equal({ "tick", "tick", "tick", "tick" })
end)

local NAV = "#settings-nav"
local PAGE = "#settings-page"

local function shell(): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 900)
	app:frames(30)
	return app
end

local function settings(app: any)
	app:command("settings_stub.sign_in")
	app:command("shell.settings")
	app:frames(20)
end

local function count(list: { string }, what: string): number
	local n = 0
	for _, c in list do
		if c == what then
			n += 1
		end
	end
	return n
end

test("a new session is heard arriving", function()
	local app = shell()
	local before = count(played(app), "arrival")
	app:click('#shell-sidebar >> role:button "New chat"')
	app:frames(10)
	expect(count(played(app), "arrival")).to_be(before + 1)
end)

test("Notifications has the sound pack's two switches, on, and tells the host as each flips", function()
	local app = shell()
	settings(app)
	app:click(`{NAV} >> role:tab "Notifications"`)
	app:frames(20)
	local function told(): number
		return count((app:state("settings_stub_calls") :: any) or {}, "sound.pack")
	end
	-- Told as the app opened, before anything was heard.
	expect(told() >= 1).to_be(true)
	local cuelume = `{PAGE} >> role:switch "Cuelume sounds"`
	local interface = `{PAGE} >> role:switch "Interface sounds"`
	expect(app:tree(cuelume)).never.to_contain("unchecked")
	expect(app:tree(interface)).never.to_contain("unchecked")
	expect(app:tree(PAGE)).to_contain("Play the Cuelume versions of the session sounds.")
	expect(app:tree(PAGE)).to_contain("Soft cues for menus, buttons, switches and new sessions.")
	local before = told()
	app:click(interface)
	app:frames(10)
	expect(app:tree(interface)).to_contain("unchecked")
	expect(app:state("forge_sounds_interface")).to_be(false)
	expect(app:state("forge_sounds_cuelume")).to_be(true)
	expect(told()).to_be(before + 1)
	app:click(cuelume)
	app:frames(10)
	expect(app:state("forge_sounds_cuelume")).to_be(false)
	expect(told()).to_be(before + 2)
	-- The Cuelume chimes are the session sounds': out of reach with them.
	app:click(cuelume)
	app:frames(10)
	app:click(`{PAGE} >> role:switch "Session sounds"`)
	app:frames(10)
	app:click(cuelume)
	app:frames(10)
	expect(app:state("forge_sounds_cuelume")).to_be(true)
	-- The interface's cues aren't a session's: still its own to flip.
	app:click(interface)
	app:frames(10)
	expect(app:state("forge_sounds_interface")).to_be(true)
end)

test("the settings search finds the sound pack's switches", function()
	local app = shell()
	settings(app)
	app:type(`{NAV} >> #settings-search`, "interface sounds")
	app:frames(10)
	expect(app:has(`#settings-search-results >> "Interface sounds"`)).to_be(true)
	app:key("Enter")
	app:frames(30)
	expect(app:state("shell_route_path")).to_be("/settings/notifications")
	expect(app:state("settings_search_lit")).to_be("forge_interface")
end)
