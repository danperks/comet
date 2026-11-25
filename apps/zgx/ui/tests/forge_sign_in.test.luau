-- Forge (cursor-auth-errors): a run refused because its agent is signed out
-- shows a sign-in card in the transcript, not the raw error: whose login is
-- missing and where, and a Sign in that runs the login on the chat's device
-- and waits until it lands. The GPUI app's
-- crates/ui/src/transcript/sign_in_card.rs. On ui/chat_fixture.luau, the
-- host's side from ui/forge_sign_in_stub.luau.

local CARD = ".forge-sign-in-card"
local ERROR = "Invalid User API Key"

local function calls(app: any): { string }
	return (app:state("forge_sign_in_stub_calls") :: any) or {}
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

local function shows(app: any, text: string): boolean
	return app:tree(CARD):find(text, 1, true) ~= nil
end

-- The chat, its run just refused. `set` says first what the host knows.
local function refused(set: ((app: any) -> ())?): any
	local app = mount("chat_fixture.luau")
	app:resize(1000, 800)
	app:frames(30)
	if set then
		set(app)
	end
	app:command("forge_sign_in_stub.refused")
	app:frames(40)
	return app
end

test("Sign-in card: a signed-out agent's error is a card saying whose login and where", function()
	local app = refused()
	expect(app:has(CARD)).to_be(true)
	expect(shows(app, "Sign in to Cursor")).to_be(true)
	expect(shows(app, "This chat needs a Cursor login on this device.")).to_be(true)
	expect(app:has(`{CARD} >> role:button "Sign in"`)).to_be(true)
	-- Not the error's words (they're the card's tooltip).
	expect(app:tree("#transcript"):find(ERROR, 1, true)).to_be_nil()
	expect(#calls(app)).to_be(0)
	expect(app:error()).to_be_nil()
end)

test("Sign-in card: Sign in runs the login, waits, and says when it lands", function()
	local app = refused()
	app:click(`{CARD} >> role:button "Sign in"`)
	app:frames(20)
	expect(asked(app, "forge.sign_in_start:s1")).to_be(1)
	expect(shows(app, "Finish signing in in your browser…")).to_be(true)
	expect(app:has(`{CARD} >> role:button "Sign in"`)).to_be(false)
	expect(app:has(`{CARD} >> role:button "Cancel"`)).to_be(true)
	-- No page known yet: nothing to open again.
	expect(app:has(`{CARD} >> role:button "Open again"`)).to_be(false)
	app:command("forge_sign_in_stub.page")
	app:frames(10)
	app:click(`{CARD} >> role:button "Open again"`)
	app:frames(10)
	expect(asked(app, "forge.sign_in_reopen:s1")).to_be(1)
	-- A device code the page asks to check is said.
	expect(shows(app, "ABCD-1234")).to_be(false)
	app:command("forge_sign_in_stub.code")
	app:frames(10)
	expect(shows(app, "Check the page shows this code:")).to_be(true)
	expect(shows(app, "ABCD-1234")).to_be(true)

	app:command("forge_sign_in_stub.lands")
	app:frames(20)
	expect(shows(app, "Signed in to Cursor on this device. Send again to carry on.")).to_be(true)
	expect(shows(app, "ABCD-1234")).to_be(false)
	for _, name in { "Sign in", "Cancel", "Open again", "Try again" } do
		expect(app:has(`{CARD} >> role:button "{name}"`)).to_be(false)
	end
	-- The page's address never came to the scripts.
	expect(app:tree():find("https://", 1, true)).to_be_nil()
	expect(app:error()).to_be_nil()
end)

test("Sign-in card: Cancel gives it up, and the card offers Sign in again", function()
	local app = refused()
	app:click(`{CARD} >> role:button "Sign in"`)
	app:frames(20)
	app:click(`{CARD} >> role:button "Cancel"`)
	app:frames(20)
	expect(asked(app, "forge.sign_in_cancel:s1")).to_be(1)
	expect(shows(app, "This chat needs a Cursor login on this device.")).to_be(true)
	expect(app:has(`{CARD} >> role:button "Sign in"`)).to_be(true)
end)

test("Sign-in card: a login that fails says so in the app's words, and can be tried again", function()
	local app = refused()
	app:set_state("forge_sign_in_stub.start", "start")
	app:click(`{CARD} >> role:button "Sign in"`)
	app:frames(20)
	expect(shows(app, "Couldn't start the sign-in.")).to_be(true)
	app:click(`{CARD} >> role:button "Try again"`)
	app:frames(20)
	expect(asked(app, "forge.sign_in_start:s1")).to_be(2)
	expect(shows(app, "Finish signing in in your browser…")).to_be(true)
	app:command("forge_sign_in_stub.fails")
	app:frames(20)
	expect(shows(app, "The sign-in failed.")).to_be(true)
	expect(app:has(`{CARD} >> role:button "Try again"`)).to_be(true)
end)

test("Sign-in card: the login is the chat's device's, named as the chat's", function()
	local cloud = refused(function(app: any)
		app:set_state("forge_sign_in_stub.subject", { harness = "codex", name = "Codex", mark = "openai", place = "cloud" })
	end)
	expect(shows(cloud, "Sign in to Codex")).to_be(true)
	expect(shows(cloud, "This chat needs a Codex login on Cloud.")).to_be(true)

	-- Another device: by its name, or as the chat's machine while it has none.
	local other = refused(function(app: any)
		app:set_state("forge_sign_in_stub.subject", { harness = "cursor", name = "Cursor", mark = "cursor", place = "device", device = "nowhere" })
	end)
	expect(shows(other, "This chat needs a Cursor login on its machine.")).to_be(true)
	other:set_state("forge_sign_in_stub.start", "offline")
	other:click(`{CARD} >> role:button "Sign in"`)
	other:frames(20)
	expect(shows(other, "Couldn't reach its machine to sign in.")).to_be(true)
end)

test("Sign-in card: a login that asks for a pasted code goes to Settings → Providers", function()
	local app = refused()
	app:set_state("forge_sign_in_stub.start", "settings")
	app:click(`{CARD} >> role:button "Sign in"`)
	app:frames(30)
	expect(asked(app, "forge.sign_in_start:s1")).to_be(1)
	expect(app:state("shell_route_path")).to_be("/settings/providers")
end)

test("Sign-in card: a chat the host hasn't listed keeps the error's words", function()
	local app = refused(function(app: any)
		app:set_state("forge_sign_in_stub.subject", false)
	end)
	expect(app:has(CARD)).to_be(false)
	expect(app:tree("#transcript"):find(ERROR, 1, true)).never.to_be_nil()
end)
