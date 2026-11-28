-- Forge (cursor-source, cursor-cli-login): Cursor's settings on Settings →
-- Providers say which source the device shown starts new Cursor chats on,
-- and whether its `cursor-agent` CLI is signed in; a choice is saved there,
-- and Sign in runs the CLI's login there while its page opens here. The
-- GPUI app's crates/ui/src/settings/{cursor_source,cursor_cli_login}.rs.
-- On the shell in ui/shell_fixture.luau, the device's answers from
-- ui/forge_cursor_stub.luau.

local PAGE = "#settings-page"
local NAV = "#settings-nav"
local DIALOG = "role:dialog"

-- (The start of each: a tree cuts a long text short.)
local SDK_NOTE = "The pinned Cursor SDK."
local CLI_NOTE = "Your installed cursor-agent."
local SIGNED_OUT = "Not signed in. Chats on the CLI source"

local function shows(app: any, text: string): boolean
	return app:tree(DIALOG):find(text, 1, true) ~= nil
end

local function calls(app: any): { string }
	return (app:state("forge_cursor_stub_calls") :: any) or {}
end

local function asked(app: any, entry: string): number
	local n = 0
	for _, c in calls(app) do
		if c == entry then
			n += 1
		end
	end
	return n
end

-- Waits (past the sign-in's asking again) until `done()`.
local function until_(app: any, done: () -> boolean): boolean
	for _ = 1, 60 do
		if done() then
			return true
		end
		app:wait('"never shown, only waited past"', { timeout_ms = 25 })
	end
	return done()
end

-- Settings → Providers, with Cursor among this computer's agents. `set`
-- says first what the device answers.
local function providers(set: ((app: any) -> ())?): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 900)
	app:frames(30)
	app:command("settings_stub.sign_in")
	if set then
		set(app)
	end
	app:command("shell.settings")
	app:frames(20)
	app:click(`{NAV} >> role:tab "Providers"`)
	app:frames(30)
	app:command("forge_cursor_stub.cursor")
	app:frames(20)
	return app
end

local function open(app: any, agent: string)
	app:click(`{PAGE} >> role:button "{agent} settings"`)
	app:frames(30)
end

test("Cursor settings: they say the device's source, and a choice is saved there", function()
	local app = providers()
	open(app, "Cursor")
	expect(asked(app, "forge.cursor_source::")).to_be(1)
	expect(shows(app, "Source")).to_be(true)
	expect(shows(app, "Run new chats with")).to_be(true)
	expect(app:has(`{DIALOG} >> role:button "Run new chats with" >> "Cursor SDK"`)).to_be(true)
	expect(shows(app, SDK_NOTE)).to_be(true)

	app:click(`{DIALOG} >> role:button "Run new chats with"`)
	app:frames(15)
	app:click('role:menuitem "cursor-agent CLI"')
	app:frames(20)
	expect(asked(app, "forge.cursor_source_set::cli")).to_be(1)
	expect(app:has(`{DIALOG} >> role:button "Run new chats with" >> "cursor-agent CLI"`)).to_be(true)
	expect(shows(app, CLI_NOTE)).to_be(true)
	expect(shows(app, SDK_NOTE)).to_be(false)
	expect(app:error()).to_be_nil()
end)

test("Cursor settings: a save the device refuses puts the choice back and says so", function()
	local app = providers()
	open(app, "Cursor")
	app:set_state("forge_cursor_stub.fail", "offline")
	app:click(`{DIALOG} >> role:button "Run new chats with"`)
	app:frames(15)
	app:click('role:menuitem "cursor-agent CLI"')
	app:frames(20)
	expect(asked(app, "forge.cursor_source_set::cli")).to_be(1)
	expect(app:has(`{DIALOG} >> role:button "Run new chats with" >> "Cursor SDK"`)).to_be(true)
	expect(shows(app, SDK_NOTE)).to_be(true)
	expect(app:has('"Couldn\'t save that"')).to_be(true)
end)

test("Cursor settings: a source the device's environment holds is said, and isn't a choice", function()
	local app = providers(function(app: any)
		app:set_state("forge_cursor_stub.source", { source = "cli", overridden = true })
	end)
	open(app, "Cursor")
	expect(app:has(`{DIALOG} >> role:button "Run new chats with" >> "cursor-agent CLI"`)).to_be(true)
	expect(shows(app, "Set by ZERON_CURSOR_SOURCE on this computer.")).to_be(true)
	expect(shows(app, CLI_NOTE)).to_be(false)
	app:click(`{DIALOG} >> role:button "Run new chats with"`)
	app:frames(15)
	expect(app:has('role:menuitem "Cursor SDK"')).to_be(false)
	expect(asked(app, "forge.cursor_source_set::sdk")).to_be(0)
end)

test("Cursor settings: only Cursor has them, and only on a device that answers", function()
	local app = providers()
	open(app, "Claude Code")
	expect(shows(app, "Native subagents")).to_be(true)
	expect(shows(app, "Run new chats with")).to_be(false)
	expect(shows(app, "CLI sign-in")).to_be(false)
	expect(#calls(app)).to_be(0)

	-- A device whose engine knows neither: Cursor's other settings alone.
	local old = providers(function(app: any)
		app:set_state("forge_cursor_stub.source", false)
		app:set_state("forge_cursor_stub.cli", false)
	end)
	open(old, "Cursor")
	expect(asked(old, "forge.cursor_source::")).to_be(1)
	expect(asked(old, "forge.cursor_cli::")).to_be(1)
	expect(shows(old, "Native subagents")).to_be(true)
	expect(shows(old, "Run new chats with")).to_be(false)
	expect(shows(old, "CLI sign-in")).to_be(false)
	expect(old:error()).to_be_nil()
end)

test("Cursor settings: the CLI's sign-in: started there, waited on, then who it is", function()
	local app = providers()
	open(app, "Cursor")
	expect(asked(app, "forge.cursor_cli::")).to_be(1)
	expect(shows(app, "CLI sign-in")).to_be(true)
	expect(shows(app, "cursor-agent")).to_be(true)
	expect(shows(app, SIGNED_OUT)).to_be(true)
	expect(app:has(`{DIALOG} >> role:button "Sign in"`)).to_be(true)

	app:click(`{DIALOG} >> role:button "Sign in"`)
	app:frames(20)
	expect(asked(app, "forge.cursor_cli_sign_in::")).to_be(1)
	expect(shows(app, "Finish signing in in your browser.")).to_be(true)
	expect(app:has(`{DIALOG} >> role:button "Reopen link"`)).to_be(true)
	-- Asked after while it waits.
	expect(until_(app, function(): boolean
		return asked(app, "forge.cursor_cli::") >= 3
	end)).to_be(true)
	expect(shows(app, "Finish signing in in your browser.")).to_be(true)

	-- Its page again: the login run again there.
	app:click(`{DIALOG} >> role:button "Reopen link"`)
	app:frames(20)
	expect(asked(app, "forge.cursor_cli_sign_in::")).to_be(2)

	app:command("forge_cursor_stub.finished")
	expect(until_(app, function(): boolean
		return app:has(`{DIALOG} >> role:button "Sign in again"`)
	end)).to_be(true)
	expect(shows(app, "Signed in")).to_be(true)
	expect(shows(app, SIGNED_OUT)).to_be(false)
	expect(app:has(`{DIALOG} >> role:button "Reopen link"`)).to_be(false)
	-- Signed in, it's asked after no more.
	local n = asked(app, "forge.cursor_cli::")
	app:wait('"never shown, only waited past"', { timeout_ms = 150 })
	expect(asked(app, "forge.cursor_cli::")).to_be(n)
	-- Who, as an address is shown: plain here, hidden while addresses are.
	expect(shows(app, "ada@example.net")).to_be(true)
	app:set_state("private_text_hidden", true)
	app:frames(10)
	expect(shows(app, "ada@example.net")).to_be(false)
	-- No page's address came to the scripts: the host opened it itself.
	expect(app:tree():find("https://", 1, true)).to_be_nil()
	expect(app:error()).to_be_nil()
end)

test("Cursor settings: no CLI on the device: said, with nothing to press", function()
	local app = providers(function(app: any)
		app:set_state("forge_cursor_stub.cli", { installed = false, signed_in = false, pending = false })
	end)
	open(app, "Cursor")
	expect(shows(app, "cursor-agent isn't installed on this computer.")).to_be(true)
	expect(app:has(`{DIALOG} >> role:button "Sign in"`)).to_be(false)
	expect(app:has(`{DIALOG} >> role:button "Sign in again"`)).to_be(false)
end)

test("Cursor settings: a sign-in that doesn't start says why in the app's words, and can be tried again", function()
	local app = providers()
	open(app, "Cursor")
	app:set_state("forge_cursor_stub.fail", "no_link")
	app:click(`{DIALOG} >> role:button "Sign in"`)
	app:frames(20)
	expect(shows(app, "cursor-agent didn't give a sign-in link. Try again.")).to_be(true)
	expect(asked(app, "forge.cursor_cli::")).to_be(1)
	app:set_state("forge_cursor_stub.fail", "something the engine said")
	app:click(`{DIALOG} >> role:button "Sign in"`)
	app:frames(20)
	expect(shows(app, "Couldn't start the sign-in.")).to_be(true)
	expect(shows(app, "something the engine said")).to_be(false)
	-- Again, and it starts.
	app:click(`{DIALOG} >> role:button "Sign in"`)
	app:frames(20)
	expect(shows(app, "Finish signing in in your browser.")).to_be(true)
end)

test("Cursor settings: another device's Cursor is asked on that device", function()
	local app = providers()
	app:click(`{PAGE} >> role:button "Device"`)
	app:frames(10)
	app:click('role:menuitem "devbox"')
	app:frames(30)
	app:command("forge_cursor_stub.cursor")
	app:frames(20)
	open(app, "Cursor")
	local device: string? = nil
	for _, c in calls(app) do
		device = string.match(c, "^forge%.cursor_source:([^:]+):$") or device
	end
	expect(device).never.to_be_nil()
	app:click(`{DIALOG} >> role:button "Run new chats with"`)
	app:frames(15)
	app:click('role:menuitem "cursor-agent CLI"')
	app:frames(20)
	expect(asked(app, `forge.cursor_source_set:{device}:cli`)).to_be(1)
	app:click(`{DIALOG} >> role:button "Sign in"`)
	app:frames(20)
	expect(asked(app, `forge.cursor_cli_sign_in:{device}:`)).to_be(1)
end)
