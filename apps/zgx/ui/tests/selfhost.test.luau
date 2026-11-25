-- A self-hosted server with no sign-in (`AUTH_MODE=none`, src/auth.rs
-- `open_edge`): Settings → Devices offers a phone its pairing code
-- (screens/settings/pairing, the host's `account.pairing`), and Account is
-- the server's (screens/settings/self_hosted), with nothing of a Zeron
-- account's. On Zeron's own servers neither shows. On the shell in
-- ui/shell_fixture.luau, the host's answers from ui/settings_stub.luau.

local PAGE = "#settings-page"
local NAV = "#settings-nav"

local function shows(app: any, scope: string, text: string): boolean
	return app:tree(scope):find(text, 1, true) ~= nil
end

local function asked(app: any, entry: string): boolean
	for _, c in (app:state("settings_stub_calls") :: any) or {} do
		if c == entry then
			return true
		end
	end
	return false
end

-- Settings, on `page`: on Zeron's own server, or (`self_hosted`) on one of
-- your own, after whatever `before` sets up.
local function open(page: string, self_hosted: boolean, before: string?): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 900)
	app:frames(30)
	app:command(if self_hosted then "settings_stub.self_hosted" else "settings_stub.sign_in")
	if before then
		app:command(before)
	end
	app:command("shell.settings")
	app:frames(20)
	app:click(`{NAV} >> role:tab "{page}"`)
	app:frames(30)
	return app
end

test("Zeron's own server offers no pairing code", function()
	local app = open("Devices", false)
	expect(asked(app, "account.pairing")).to_be(true)
	expect(shows(app, PAGE, "Pair a phone")).to_be(false)
	expect(app:has("#pairing-code")).to_be(false)
end)

test("a self-hosted server shows its pairing code and address, and copies the address", function()
	local app = open("Devices", true)
	expect(asked(app, "account.pairing")).to_be(true)
	expect(shows(app, PAGE, "Pair a phone")).to_be(true)
	expect(shows(app, PAGE, "In the Zeron iPhone app, choose Self-hosted server")).to_be(true)
	expect(shows(app, PAGE, "https://zeron.example.dev")).to_be(true)
	expect(app:has("#pairing-code")).to_be(true)
	app:click(`{PAGE} >> role:button "Copy URL"`)
	app:frames(10)
	expect(app:clipboard()).to_be("https://zeron.example.dev")
end)

test("a server only this computer reaches gets no code, and says how to give it an address", function()
	local app = open("Devices", true, "settings_stub.pairing_loopback")
	expect(shows(app, PAGE, "Pair a phone")).to_be(true)
	-- (Why there's no code, with the address this computer uses.)
	expect(shows(app, PAGE, "This computer reaches the server at http://127.0.0.1:8787")).to_be(true)
	expect(shows(app, PAGE, "In the Zeron iPhone app")).to_be(false)
	expect(app:has("#pairing-code")).to_be(false)
end)

test("a server that doesn't answer says so, and Try again asks again", function()
	local app = open("Devices", true, "settings_stub.pairing_unreachable")
	expect(shows(app, PAGE, "Couldn't reach the server to build a pairing code.")).to_be(true)
	expect(app:has("#pairing-code")).to_be(false)
	app:command("settings_stub.pairing_code")
	app:click(`{PAGE} >> role:button "Try again"`)
	app:frames(30)
	expect(shows(app, PAGE, "Couldn't reach the server")).to_be(false)
	expect(app:has("#pairing-code")).to_be(true)
end)

test("Account on a self-hosted server is the server's: no profile, no sign-out", function()
	local app = open("Account", true)
	expect(shows(app, PAGE, "This Zeron syncs through your own server.")).to_be(true)
	expect(shows(app, PAGE, "https://zeron.example.dev")).to_be(true)
	expect(shows(app, PAGE, "This server has no sign-in.")).to_be(true)
	for _, gone in { "Sign out", "Delete account", "Username", "Photo" } do
		expect(shows(app, PAGE, gone)).to_be(false)
	end
	-- (Nothing of a Zeron account is asked of it.)
	expect(asked(app, "account.me")).to_be(false)
	expect(asked(app, "account.sign_out")).to_be(false)
	app:click(`{PAGE} >> role:button "Copy URL"`)
	app:frames(10)
	expect(app:clipboard()).to_be("https://zeron.example.dev")
end)

test("Account on Zeron's own server is still your profile", function()
	local app = open("Account", false)
	expect(shows(app, PAGE, "This Zeron syncs through your own server.")).to_be(false)
	expect(shows(app, PAGE, "Sign out")).to_be(true)
end)
