-- Cursor Cloud in the main window: the sidebar's Bots section and the New Bot
-- dialog, a Cursor project's menu, Settings → Cloud's Cursor Cloud section
-- (reachable with no hosted Cloud), and a Cursor chat's bare chrome. On the
-- shell in ui/shell_fixture.luau, the host's calls answered by
-- ui/cursor_cloud_stub.luau.

local SIDE = "#shell-sidebar"
local PAGE = "#settings-page"
local NAV = "#settings-nav"
local CALLS = "cursor_cloud_stub.luau::cursor_stub_calls"

local function settle(app: any)
	app:frames(30)
end

local function calls(app: any): string
	return table.concat((app:state(CALLS) :: any) or {}, ",")
end

local function open(): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 900)
	settle(app)
	return app
end

local function with_bots(): any
	local app = open()
	app:command("cursor_stub.connect")
	app:command("cursor_stub.bots")
	settle(app)
	return app
end

local function settings(): any
	local app = open()
	-- (Signed in, and no hosted Cloud: it's offered to no one here.)
	app:command("settings_stub.sign_in")
	app:command("shell.settings")
	settle(app)
	app:scroll(NAV, 400)
	app:click(`{NAV} >> role:tab "Cloud"`)
	settle(app)
	return app
end

test("Cursor Cloud: no account and no bots, no Bots section", function()
	local app = open()
	expect(app:has("#cursor-bots")).to_be(false)
end)

test("Cursor Cloud: a connected account shows Bots, with its \"+\" and no rows yet", function()
	local app = open()
	app:command("cursor_stub.connect")
	settle(app)
	expect(app:has("#cursor-bots")).to_be(true)
	expect(app:tree("#cursor-bots")).to_contain("Bots")
	expect(app:has("#cursor-bots-new")).to_be(true)
end)

test("Cursor Cloud: the bots are listed with what they're doing, the account's email once there are two", function()
	local app = with_bots()
	local tree = app:tree("#cursor-bots")
	expect(tree).to_contain("Release helper")
	expect(tree).to_contain("Triage")
	expect(tree).to_contain("Working")
	expect(tree).to_contain("Idle")
	-- One account: no email beside a bot.
	expect(tree).never.to_contain("dev@cursor.test")
	app:command("cursor_stub.second_account")
	settle(app)
	tree = app:tree("#cursor-bots")
	expect(tree).to_contain("Working · dev@cursor.test")
	expect(tree).to_contain("Idle · ops@cursor.test")
end)

test("Cursor Cloud: a bot's row opens its chat", function()
	local app = with_bots()
	app:click(`{SIDE} >> role:button "Open Release helper"`)
	settle(app)
	expect(app:state("shell_route_path")).to_be("/session/cursor-bot:k1:b1")
end)

test("Cursor Cloud: New Bot asks a name, makes the bot on the account and opens it", function()
	local app = open()
	app:command("cursor_stub.connect")
	settle(app)
	app:click("#cursor-bots-new")
	settle(app)
	-- (No name yet: nothing to create.)
	app:fill('role:textbox "Name"', "Nightly")
	settle(app)
	app:click('role:button "Create"')
	settle(app)
	expect(calls(app)).to_contain("create_bot:Nightly:k1")
	expect(app:state("shell_route_path")).to_be("/session/cursor-bot:k1:made")
end)

test("Cursor Cloud: a refused New Bot says why and stays open", function()
	local app = open()
	app:command("cursor_stub.connect")
	app:command("cursor_stub.fail_next")
	settle(app)
	app:click("#cursor-bots-new")
	settle(app)
	app:fill('role:textbox "Name"', "Nightly")
	app:click('role:button "Create"')
	settle(app)
	expect(app:tree("#cursor-create-failure")).to_contain("Cursor said no.")
	expect(app:has('role:textbox "Name"')).to_be(true)
end)

test("Cursor Cloud: deleting a bot asks first, then removes it", function()
	local app = with_bots()
	app:right_click(`{SIDE} >> role:button "Open Triage"`)
	settle(app)
	app:click('role:menuitem "Delete bot"')
	settle(app)
	expect(calls(app)).never.to_contain("delete_bot")
	app:click('role:button "Delete"')
	settle(app)
	expect(calls(app)).to_contain("delete_bot:k2:b2")
	expect(app:tree("#cursor-bots")).never.to_contain("Triage")
	expect(app:tree("#cursor-bots")).to_contain("Release helper")
end)

test("Cursor Cloud: a Cursor project's menu opens it in Cursor and starts a Cloud Agent, with no edit or remove", function()
	local app = with_bots()
	app:right_click(`{SIDE} >> role:button "Billing"`)
	settle(app)
	expect(app:has('role:menuitem "Open in Cursor"')).to_be(true)
	expect(app:has('role:menuitem "New Cloud Agent"')).to_be(true)
	expect(app:has('role:menuitem "Edit project…"')).to_be(false)
	app:click('role:menuitem "New Cloud Agent"')
	settle(app)
	app:fill('role:textbox "What should it do?"', "Fix the flaky test")
	app:click('role:button "Create"')
	settle(app)
	expect(calls(app)).to_contain("create_agent:Fix the flaky test:")
	expect(app:state("shell_route_path")).to_contain("/session/cursor-agent:")
end)

test("Cursor Cloud: Settings → Cloud lists with no hosted Cloud, and Billing doesn't", function()
	local app = settings()
	expect(app:state("shell_route_path")).to_be("/settings/cloud")
	expect(app:has(`{NAV} >> role:tab "Billing"`)).to_be(false)
	expect(app:tree(PAGE)).to_contain("Cursor Cloud")
	expect(app:has("#cursor-add-key")).to_be(true)
	-- (No account yet: nothing to sync or start on.)
	expect(app:has("#cursor-sync-all")).to_be(false)
	expect(app:has("#cursor-new-project")).to_be(false)
end)

test("Cursor Cloud: a key is added with its label, and the account lists with Sync and Remove", function()
	local app = settings()
	app:fill('role:textbox "API key"', "crsr_test_key")
	app:fill('role:textbox "Label"', "Work")
	settle(app)
	app:click("#cursor-add-confirm")
	settle(app)
	expect(calls(app)).to_contain("add:Work")
	expect(app:tree(PAGE)).to_contain("Work")
	-- (The key's cleared once it's taken, never shown.)
	expect(app:tree(PAGE)).never.to_contain("crsr_test_key")
	expect(app:has("#cursor-account-sync-k1")).to_be(true)
	app:click("#cursor-account-sync-k1")
	settle(app)
	expect(calls(app)).to_contain("sync:k1")
	-- (The sidebar's Bots section now stands on it.)
	expect(app:has("#cursor-bots")).to_be(true)
end)

test("Cursor Cloud: a key Cursor refuses is said under the form, the key kept to fix", function()
	local app = settings()
	app:command("cursor_stub.fail_next")
	app:fill('role:textbox "API key"', "crsr_bad")
	app:click("#cursor-add-confirm")
	settle(app)
	expect(app:tree("#cursor-add-error")).to_contain("Cursor said no.")
	expect(app:has("#cursor-account-sync-k1")).to_be(false)
end)

test("Cursor Cloud: removing an account asks first", function()
	local app = settings()
	app:command("cursor_stub.connect")
	settle(app)
	app:click("#cursor-account-remove-k1")
	settle(app)
	expect(calls(app)).never.to_contain("remove:k1")
	app:click('role:dialog >> role:button "Remove"')
	settle(app)
	expect(calls(app)).to_contain("remove:k1")
	expect(app:has("#cursor-account-sync-k1")).to_be(false)
end)

test("Cursor Cloud: an account whose last sync failed says why", function()
	local app = settings()
	app:command("cursor_stub.connect")
	app:command("cursor_stub.last_error")
	settle(app)
	expect(app:tree(PAGE)).to_contain("Needs attention")
	expect(app:tree(PAGE)).to_contain("Cursor rejected")
end)

test("Cursor Cloud: a Cursor chat has no panel toggle; a local one does", function()
	local app = with_bots()
	app:click(`{SIDE} >> role:button "Open Release helper"`)
	settle(app)
	expect(app:has('#titlebar >> role:button "Panel"')).to_be(false)
	app:click(`{SIDE} >> role:button ~"Fix the build"`)
	settle(app)
	expect(app:has('#titlebar >> role:button "Panel"')).to_be(true)
end)
