-- Settings → Agents (screens/settings/agents): the account's webhook
-- channels. On the shell in ui/shell_fixture.luau, the channels answered by
-- ui/webhooks_stub.luau (what was asked is `webhooks_stub_calls`), the
-- Agents by ui/forge_agents_stub.luau (Ada, and Bo, who is paused).
--
-- What it keeps: a channel's secret shows only when asked for, and is
-- copied whole either way; a channel whose Agent is paused or gone says
-- so, and takes another; a rotate and a delete ask first, saying the URL
-- stops working; a test says where it went; and each of the page's empty
-- states says what to do next.

local PAGE = "#settings-page"
local NAV = "#settings-nav"
local DEPLOYS, NIGHTLY, OLD = "#webhook-wh_1", "#webhook-wh_2", "#webhook-wh_3"
local URL = "https://edge.zeron.test/webhooks/zwh_k3Y9k3Y9k3Y9k3Y9k3Y9k3Y9k3Y90001"
local SECRET = "k3Y9k3Y9"
local ADD = 'role:dialog "Add a webhook channel"'

-- The page, signed in, after `before` (the stubs' commands).
local function open(before: { string }?): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 1100)
	app:frames(30)
	app:command("settings_stub.sign_in")
	for _, c in before or {} do
		app:command(c)
	end
	app:command("shell.settings")
	app:frames(20)
	app:click(`{NAV} >> role:tab "Agents"`)
	app:frames(30)
	return app
end

local WITH_CHANNELS = { "forge_agents_stub.registry", "webhooks_stub.channels" }

local function shows(app: any, scope: string, text: string): boolean
	return app:tree(scope):find(text, 1, true) ~= nil
end

local function asked(app: any, entry: string): boolean
	for _, c in (app:state("webhooks_stub_calls") :: any) or {} do
		if c == entry then
			return true
		end
	end
	return false
end

local function channel(app: any, id: string): any
	for _, c in (app:state("account_webhooks") :: any).channels do
		if c.id == id then
			return c
		end
	end
	return nil
end

-- A card's ⋯ opened, its menu settled.
local function menu(app: any, name: string)
	app:click(`{PAGE} >> role:button "More for {name}"`)
	expect(app:wait('role:menu >> role:button "Rename"', { timeout_ms = 15000 })).to_be(true)
	app:wait('"nothing"', { timeout_ms = 400 })
end

-- An Agent chosen in a select: its button pressed, then the option.
local function choose(app: any, select: string, option: number)
	app:click(select)
	expect(app:wait(`#select-option-{option}`, { timeout_ms = 15000 })).to_be(true)
	app:wait('"nothing"', { timeout_ms = 400 })
	app:click(`#select-option-{option}`)
	app:frames(20)
end

-- The page's states ─────────────────────────────────────────────────────

test("Agents page: signed out it asks for a sign-in, and asks the edge nothing", function()
	local app = mount("shell_fixture.luau")
	app:resize(1200, 1100)
	app:frames(30)
	app:command("webhooks_stub.channels")
	app:command("shell.settings")
	app:frames(20)
	app:click(`{NAV} >> role:tab "Agents"`)
	app:frames(30)
	expect(app:has(`{PAGE} >> "Sign in to use webhooks"`)).to_be(true)
	expect(app:tree(`{PAGE} >> role:button "Add channel"`)).to_contain("disabled")
	expect(asked(app, "list")).to_be(false)
	-- Signed in while it shows: read then.
	app:command("settings_stub.sign_in")
	app:frames(30)
	expect(asked(app, "list")).to_be(true)
	expect(app:has(`{PAGE} >> "Sign in to use webhooks"`)).to_be(false)
	expect(app:has(DEPLOYS)).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("Agents page: with no Agent it says to make one first; with one, how to add a channel", function()
	local app = open({ "forge_agents_stub.empty" })
	expect(app:has(`{PAGE} >> "Webhook channels"`)).to_be(true)
	expect(app:has(`{PAGE} >> ~"POST /webhooks/zwh_"`)).to_be(true)
	expect(app:has(`{PAGE} >> "Create an Agent first"`)).to_be(true)
	expect(app:tree(`{PAGE} >> role:button "Add channel"`)).to_contain("disabled")
	-- An Agent arrives: the way to add one, in place (the section's own
	-- button, and the empty list's).
	app:command("forge_agents_stub.registry")
	app:frames(30)
	expect(app:has(`{PAGE} >> "Create an Agent first"`)).to_be(false)
	expect(app:has(`{PAGE} >> "No channels yet"`)).to_be(true)
	expect(app:count(`{PAGE} >> role:button "Add channel"`)).to_be(2)
	expect(app:tree(`{PAGE} >> role:button "Add channel"[1]`)).never.to_contain("disabled")
	expect(app:error()).to_be_nil()
end)

test("Agents page: channels that can't be read say why, and Try again reads them", function()
	local app = mount("shell_fixture.luau")
	app:resize(1200, 1100)
	app:frames(30)
	app:command("settings_stub.sign_in")
	app:command("forge_agents_stub.registry")
	app:command("webhooks_stub.channels")
	app:set_state("webhooks_stub_list", "offline")
	app:command("shell.settings")
	app:frames(20)
	app:click(`{NAV} >> role:tab "Agents"`)
	app:frames(30)
	expect(app:has(`{PAGE} >> "Couldn't load your channels"`)).to_be(true)
	expect(app:has(`{PAGE} >> ~"You're offline."`)).to_be(true)
	app:set_state("webhooks_stub_list", "ok")
	app:click(`{PAGE} >> role:button "Try again"`)
	app:frames(30)
	expect(app:has(`{PAGE} >> "Couldn't load your channels"`)).to_be(false)
	expect(app:has(DEPLOYS)).to_be(true)
	expect(app:error()).to_be_nil()
end)

-- A channel's card ──────────────────────────────────────────────────────

test("Agents page: a channel shows its name, its runs, its Agent, and its URL masked", function()
	local app = open(WITH_CHANNELS)
	expect(shows(app, DEPLOYS, "Deploys")).to_be(true)
	expect(app:has(`{DEPLOYS} >> "3 triggers · 2 hours ago"`)).to_be(true)
	expect(app:has(`{NIGHTLY} >> "Never triggered"`)).to_be(true)
	expect(app:has(`{DEPLOYS} >> role:button "Agent for Deploys: Ada"`)).to_be(true)
	expect(app:tree(`{DEPLOYS} >> role:switch "Turn on Deploys"`)).never.to_contain("unchecked")
	-- One that's off says so.
	expect(app:has(`{NIGHTLY} >> "Off"`)).to_be(true)
	expect(app:has(`{DEPLOYS} >> "Off"`)).to_be(false)
	expect(app:tree(`{NIGHTLY} >> role:switch "Turn on Nightly"`)).to_contain("unchecked")
	-- No secret anywhere on the page until asked for.
	expect(shows(app, PAGE, SECRET)).to_be(false)
	expect(app:has(`{DEPLOYS} >> "https://edge.zeron.test/webhooks/zwh_••••••••••••0001"`)).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("Agents page: Show URL shows one channel's secret, Hide URL masks it again", function()
	local app = open(WITH_CHANNELS)
	app:click(`{DEPLOYS} >> role:button "Show URL"`)
	app:frames(10)
	expect(app:has(`{DEPLOYS} >> "{URL}"`)).to_be(true)
	expect(app:has(`{DEPLOYS} >> role:button "Hide URL"`)).to_be(true)
	-- The others stay masked.
	expect(shows(app, NIGHTLY, SECRET)).to_be(false)
	app:click(`{DEPLOYS} >> role:button "Hide URL"`)
	app:frames(10)
	expect(shows(app, PAGE, SECRET)).to_be(false)
	expect(app:has(`{DEPLOYS} >> role:button "Show URL"`)).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("Agents page: Copy URL and Copy curl copy the whole URL while it stays masked, and say so for a moment", function()
	local app = open(WITH_CHANNELS)
	app:click(`{DEPLOYS} >> role:button "Copy URL"`)
	app:frames(5)
	expect(app:clipboard()).to_be(URL)
	expect(app:has(`{DEPLOYS} >> role:button "Copied"`)).to_be(true)
	expect(app:has(`{DEPLOYS} >> role:button "Copy curl"`)).to_be(true)
	expect(shows(app, PAGE, SECRET)).to_be(false)
	app:click(`{DEPLOYS} >> role:button "Copy curl"`)
	app:frames(5)
	expect(app:clipboard()).to_be(`curl -X POST '{URL}' -H 'Content-Type: application/json' -d '\{"message":"Hello from a webhook"}'`)
	expect(app:has(`{DEPLOYS} >> role:button "Copy URL"`)).to_be(true)
	expect(app:has(`{DEPLOYS} >> role:button "Copied"`)).to_be(true)
	-- "Copied" goes by itself.
	expect(app:wait(`{DEPLOYS} >> role:button "Copy curl"`, { timeout_ms = 5000 })).to_be(true)
	expect(app:has(`{DEPLOYS} >> role:button "Copied"`)).to_be(false)
	expect(app:error()).to_be_nil()
end)

test("Agents page: a channel whose Agent is paused or gone says so, and takes another", function()
	local app = open(WITH_CHANNELS)
	expect(app:has(`{DEPLOYS} >> "Paused"`)).to_be(false)
	expect(app:has(`{DEPLOYS} >> "Missing"`)).to_be(false)
	expect(app:has(`{DEPLOYS} >> "Wakes with what's posted to this channel."`)).to_be(true)
	expect(app:has(`{NIGHTLY} >> "Paused"`)).to_be(true)
	expect(app:has(`{NIGHTLY} >> "Triggers are refused while this Agent is paused."`)).to_be(true)
	expect(app:has(`{OLD} >> "Missing"`)).to_be(true)
	expect(app:has(`{OLD} >> ~"This Agent was archived or deleted."`)).to_be(true)
	expect(app:has(`{OLD} >> role:button "Agent for Old form: Unknown Agent"`)).to_be(true)
	-- Ada takes it: asked of the edge, and nothing wrong said any more.
	choose(app, `{OLD} >> role:button "Agent for Old form: Unknown Agent"`, 1)
	expect(asked(app, "update:wh_3:agent_id=ada")).to_be(true)
	expect(app:has(`{OLD} >> role:button "Agent for Old form: Ada"`)).to_be(true)
	expect(app:has(`{OLD} >> "Missing"`)).to_be(false)
	expect(app:error()).to_be_nil()
end)

test("Agents page: a refused Agent is put back, and says why", function()
	local app = open(WITH_CHANNELS)
	app:set_state("webhooks_stub_refuse", "agent_not_found")
	choose(app, `{DEPLOYS} >> role:button "Agent for Deploys: Ada"`, 2)
	expect(asked(app, "update:wh_1:agent_id=bo")).to_be(true)
	expect(channel(app, "wh_1").agent_id).to_be("ada")
	local select = `{DEPLOYS} >> role:button "Agent for Deploys: Ada"`
	expect(app:has(select)).to_be(true)
	expect(app:has(`{select} >> "Ada"`)).to_be(true)
	expect(app:has(`{select} >> "Bo"`)).to_be(false)
	expect(app:has('"Couldn\'t change the Agent"')).to_be(true)
	expect(app:has('~"That Agent no longer exists."')).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("Agents page: the switch turns a channel off and on, put back if refused", function()
	local app = open(WITH_CHANNELS)
	app:click(`{DEPLOYS} >> role:switch "Turn on Deploys"`)
	app:frames(20)
	expect(asked(app, "update:wh_1:enabled=false")).to_be(true)
	expect(app:has(`{DEPLOYS} >> "Off"`)).to_be(true)
	expect(app:tree(`{DEPLOYS} >> role:switch "Turn on Deploys"`)).to_contain("unchecked")
	-- Refused: as it was, and why.
	app:set_state("webhooks_stub_refuse", "offline")
	app:click(`{DEPLOYS} >> role:switch "Turn on Deploys"`)
	app:frames(20)
	expect(channel(app, "wh_1").enabled).to_be(false)
	expect(app:tree(`{DEPLOYS} >> role:switch "Turn on Deploys"`)).to_contain("unchecked")
	expect(app:has('"Couldn\'t change the channel"')).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("Agents page: a channel renames in place: Enter saves, Escape cancels", function()
	local app = open(WITH_CHANNELS)
	menu(app, "Deploys")
	app:click('role:menu >> role:button "Rename"')
	app:frames(10)
	expect(app:has(`{PAGE} >> "Name for Deploys"`)).to_be(true)
	expect(app:text(`{PAGE} >> "Name for Deploys"`)).to_be("Deploys")
	app:fill(`{PAGE} >> "Name for Deploys"`, "nope")
	app:key("Escape")
	app:frames(10)
	expect(app:has(`{PAGE} >> "Name for Deploys"`)).to_be(false)
	expect(asked(app, "update:wh_1:name=nope")).to_be(false)
	-- A name too long can't be saved.
	menu(app, "Deploys")
	app:click('role:menu >> role:button "Rename"')
	app:frames(10)
	app:fill(`{PAGE} >> "Name for Deploys"`, string.rep("a", 61))
	app:frames(5)
	expect(app:tree(`{PAGE} >> role:button "Save"`)).to_contain("disabled")
	app:fill(`{PAGE} >> "Name for Deploys"`, "  Releases ")
	app:key("Enter")
	app:frames(10)
	expect(asked(app, "update:wh_1:name=Releases")).to_be(true)
	expect(app:has(`{PAGE} >> "Name for Deploys"`)).to_be(false)
	expect(shows(app, DEPLOYS, "Releases")).to_be(true)
	expect(app:has(`{DEPLOYS} >> role:button "More for Releases"`)).to_be(true)
	expect(app:error()).to_be_nil()
end)

-- Testing, rotating, deleting ───────────────────────────────────────────

test("Agents page: Send test says where it went: delivered, queued, or why not", function()
	local app = open(WITH_CHANNELS)
	app:click(`{DEPLOYS} >> role:button "Send test"`)
	app:frames(20)
	expect(asked(app, "test:zwh_k3Y9k3Y9k3Y9k3Y9k3Y9k3Y9k3Y90001")).to_be(true)
	expect(app:has(`{DEPLOYS} >> "Delivered to Ada"`)).to_be(true)
	-- Its count moved: read again.
	expect(app:has(`{DEPLOYS} >> "4 triggers · just now"`)).to_be(true)
	app:set_state("webhooks_stub_test", "queued")
	app:click(`{DEPLOYS} >> role:button "Send test"`)
	app:frames(20)
	expect(app:has(`{DEPLOYS} >> "Queued until Ada's device is back online"`)).to_be(true)
	expect(app:has(`{DEPLOYS} >> "Delivered to Ada"`)).to_be(false)
	app:set_state("webhooks_stub_test", "agent_paused")
	app:click(`{DEPLOYS} >> role:button "Send test"`)
	app:frames(20)
	expect(app:has(`{DEPLOYS} >> "Test failed. Its Agent is paused. Resume the Agent to trigger it."`)).to_be(true)
	-- Another channel's test is its own: one that's off says so.
	app:click(`{NIGHTLY} >> role:button "Send test"`)
	app:frames(20)
	expect(app:has(`{NIGHTLY} >> "Test failed. The channel is off. Turn it on to trigger it."`)).to_be(true)
	expect(app:has(`{OLD} >> ~"Test failed"`)).to_be(false)
	expect(app:error()).to_be_nil()
end)

test("Agents page: Rotate secret asks first, then shows the new URL", function()
	local app = open(WITH_CHANNELS)
	menu(app, "Deploys")
	app:click('role:menu >> role:button "Rotate secret"')
	app:frames(20)
	local dialog = 'role:dialog "Rotate the secret for Deploys?"'
	expect(app:has(dialog)).to_be(true)
	expect(app:has(`{dialog} >> ~"The current URL stops working at once."`)).to_be(true)
	expect(asked(app, "rotate:wh_1")).to_be(false)
	-- Cancelled: nothing asked.
	app:click(`{dialog} >> role:button "Cancel"`)
	app:frames(20)
	expect(asked(app, "rotate:wh_1")).to_be(false)
	expect(channel(app, "wh_1").url).to_be(URL)
	menu(app, "Deploys")
	app:click('role:menu >> role:button "Rotate secret"')
	app:frames(20)
	app:click(`{dialog} >> role:button "Rotate secret"`)
	app:frames(30)
	expect(asked(app, "rotate:wh_1")).to_be(true)
	expect(app:state("settings_agents_rotating_open")).to_be(false)
	local url = channel(app, "wh_1").url
	expect(url).never.to_be(URL)
	-- The new one shows whole, for wherever the old one was.
	expect(app:has(`{DEPLOYS} >> "{url}"`)).to_be(true)
	expect(app:has('"Secret rotated"')).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("Agents page: a rotate that's refused keeps the URL, and says why", function()
	local app = open(WITH_CHANNELS)
	app:set_state("webhooks_stub_refuse", "offline")
	menu(app, "Deploys")
	app:click('role:menu >> role:button "Rotate secret"')
	app:frames(20)
	app:click('role:dialog >> role:button "Rotate secret"')
	app:frames(30)
	expect(app:state("settings_agents_rotating_open")).to_be(false)
	expect(channel(app, "wh_1").url).to_be(URL)
	expect(shows(app, PAGE, SECRET)).to_be(false)
	expect(app:has('"Couldn\'t rotate the secret"')).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("Agents page: Delete asks first, saying its URL stops working, then the card goes", function()
	local app = open(WITH_CHANNELS)
	menu(app, "Nightly")
	app:click('role:menu >> role:button "Delete"')
	app:frames(20)
	local dialog = 'role:dialog "Delete Nightly?"'
	expect(app:has(dialog)).to_be(true)
	expect(app:has(`{dialog} >> ~"Its URL stops working at once."`)).to_be(true)
	expect(asked(app, "delete:wh_2")).to_be(false)
	app:click(`{dialog} >> role:button "Delete channel"`)
	app:frames(30)
	expect(asked(app, "delete:wh_2")).to_be(true)
	expect(app:state("settings_agents_deleting_open")).to_be(false)
	expect(app:has(NIGHTLY)).to_be(false)
	-- The others are the nodes they were.
	expect(app:has(DEPLOYS)).to_be(true)
	expect(app:has(OLD)).to_be(true)
	expect(app:error()).to_be_nil()
end)

-- Adding ────────────────────────────────────────────────────────────────

test("Agents page: Add channel asks a name and an Agent, and the new channel's URL shows", function()
	local app = open({ "forge_agents_stub.registry", "webhooks_stub.none" })
	-- (The empty list's own way in.)
	app:click(`{PAGE} >> role:button "Add channel"[2]`)
	app:frames(20)
	expect(app:has(ADD)).to_be(true)
	-- The first Agent that isn't paused is chosen; no name, no way on.
	expect(app:has(`{ADD} >> role:button "Agent" >> "Ada"`)).to_be(true)
	expect(app:tree(`{ADD} >> role:button "Add channel"`)).to_contain("disabled")
	app:fill(`{ADD} >> role:textbox "Name"`, string.rep("a", 61))
	app:frames(5)
	expect(app:has(`{ADD} >> "Names are at most 60 characters."`)).to_be(true)
	expect(app:tree(`{ADD} >> role:button "Add channel"`)).to_contain("disabled")
	app:fill(`{ADD} >> role:textbox "Name"`, " GitHub deploys ")
	app:frames(5)
	app:click(`{ADD} >> role:button "Add channel"`)
	app:frames(30)
	expect(asked(app, "create:GitHub deploys:ada")).to_be(true)
	expect(app:state("settings_agents_adding")).to_be(false)
	local made = channel(app, "wh_1")
	expect(made.name).to_be("GitHub deploys")
	expect(app:has(`{DEPLOYS} >> "{made.url}"`)).to_be(true)
	expect(app:has(`{DEPLOYS} >> role:button "Agent for GitHub deploys: Ada"`)).to_be(true)
	expect(app:has('"Channel added"')).to_be(true)
	expect(app:has(`{PAGE} >> "No channels yet"`)).to_be(false)
	expect(app:error()).to_be_nil()
end)

test("Agents page: a channel that can't be added says why in the dialog, which stays", function()
	local app = open(WITH_CHANNELS)
	app:set_state("webhooks_stub_refuse", "limit_reached")
	app:click(`{PAGE} >> role:button "Add channel"`)
	app:frames(20)
	app:fill(`{ADD} >> role:textbox "Name"`, "One more")
	choose(app, `{ADD} >> role:button "Agent"`, 2)
	app:click(`{ADD} >> role:button "Add channel"`)
	app:frames(30)
	expect(asked(app, "create:One more:bo")).to_be(true)
	expect(app:state("settings_agents_adding")).to_be(true)
	expect(app:has(`{ADD} >> ~"You've reached the limit of channels."`)).to_be(true)
	expect(#(app:state("account_webhooks") :: any).channels).to_be(3)
	-- Again, and it goes.
	app:click(`{ADD} >> role:button "Add channel"`)
	app:frames(30)
	expect(app:state("settings_agents_adding")).to_be(false)
	expect(channel(app, "wh_4").agent_id).to_be("bo")
	expect(app:error()).to_be_nil()
end)

-- The rest of Settings ──────────────────────────────────────────────────

test("Agents page: the settings search finds it by webhook, and lands on its channels", function()
	local app = open(WITH_CHANNELS)
	app:click(`{NAV} >> role:tab "General"`)
	app:frames(20)
	app:type(`{NAV} >> #settings-search`, "webhook")
	app:frames(10)
	expect(app:has(`#settings-search-results >> "Webhook channels"`)).to_be(true)
	app:key("Enter")
	app:frames(30)
	expect(app:has(`{PAGE} >> #setting-webhooks`)).to_be(true)
	expect(app:has(DEPLOYS)).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("Agents page: signed out, the channels and what was shown of them are gone", function()
	local app = open(WITH_CHANNELS)
	expect(#(app:state("account_webhooks") :: any).channels).to_be(3)
	app:command("settings_stub.signed_out")
	app:frames(30)
	expect(#(app:state("account_webhooks") :: any).channels).to_be(0)
	expect((app:state("account_webhooks") :: any).phase).to_be("unknown")
	expect(app:has(DEPLOYS)).to_be(false)
	expect(app:has(`{PAGE} >> "Sign in to use webhooks"`)).to_be(true)
	-- (No `app:error()` here: signed out, the shell asks the host for setup
	-- again, `app.onboard`, which a test host hasn't got.)
end)
