-- `computer_use` on the chat page (ui/agent_tools_fixture.luau, the host
-- stubbed): a chat asking to control this Mac shows the request with
-- Review… (the consent window, the host's) and Deny; approved, a line with
-- Revoke. Nothing on the page approves.

local function settle(app: any)
	app:frames(30)
end

local function open(id: string): any
	local app = mount("agent_tools_fixture.luau")
	app:resize(900, 700)
	app:command(`go_{id}`)
	settle(app)
	return app
end

local function publish(app: any, pending: { any }, approved: { string })
	app:set_state("fork.computer_use", { pending = pending, approved = approved })
	settle(app)
end

local function calls(app: any, prefix: string): { string }
	local out = {}
	for _, c in (app:state("agent_tools_stub_calls") :: any) or {} do
		if string.sub(c, 1, #prefix) == prefix then
			table.insert(out, c)
		end
	end
	return out
end

local REQUEST = { id = "r1", chat = "s2", reason = "Check the login page renders after the change.", at = 1 }
local CARD = "#tool-computer-use-r1"
local APPROVED = "#tool-computer-use-approved-s2"

test("computer use: a request shows in its chat, announced once, and Review opens the consent window", function()
	local app = open("s2")
	publish(app, { REQUEST }, {})
	expect(app:has(CARD)).to_be(true)
	local card = app:tree(CARD)
	expect(card).to_contain("Allow this chat to control your Mac?")
	expect(card).to_contain("Check the login page renders after the change.")
	-- The page has no way to say yes: Review… and Deny only.
	expect(app:has(`{CARD} >> role:button "Review…"`)).to_be(true)
	expect(app:has(`{CARD} >> role:button "Deny"`)).to_be(true)
	expect(card).never.to_contain("Approve")
	expect(calls(app, "fork.agent_tools.announce")[1]).to_be("fork.agent_tools.announce:Computer use requested|Check the login page renders after the change.|s2")
	publish(app, { REQUEST }, { "s1" })
	expect(#calls(app, "fork.agent_tools.announce")).to_be(1)
	app:click(`{CARD} >> role:button "Review…"`)
	settle(app)
	expect(calls(app, "fork.computer_use.review")[1]).to_be("fork.computer_use.review:r1")
	-- Asking for the window answers nothing.
	expect(#calls(app, "fork.computer_use.answer")).to_be(0)
	expect(app:has(CARD)).to_be(true)
	-- Another chat's page shows neither.
	app:command("go_s1")
	settle(app)
	expect(app:has(CARD)).to_be(false)
end)

test("computer use: Deny answers no for that request", function()
	local app = open("s2")
	publish(app, { REQUEST }, {})
	app:click(`{CARD} >> role:button "Deny"`)
	settle(app)
	expect(calls(app, "fork.computer_use.answer")[1]).to_be("fork.computer_use.answer:deny:s2:r1")
	expect(app:has(CARD)).to_be(false)
	expect(app:state("fork_tool_tray_height")).to_be(0)
end)

test("computer use: an approved chat says so, and Revoke takes it back", function()
	local app = open("s2")
	publish(app, {}, { "s2" })
	expect(app:has(APPROVED)).to_be(true)
	expect(app:tree(APPROVED)).to_contain("Computer use approved")
	app:click(`{APPROVED} >> role:button "Revoke"`)
	settle(app)
	expect(calls(app, "fork.computer_use.answer")[1]).to_be("fork.computer_use.answer:revoke:s2:")
	expect(app:has(APPROVED)).to_be(false)
end)

test("computer use: an answer the engine won't take from this window says so", function()
	local app = open("s2")
	publish(app, { REQUEST }, {})
	app:set_state("agent_tools_stub.answer", "gone")
	app:click(`{CARD} >> role:button "Deny"`)
	settle(app)
	expect(app:has(CARD)).to_be(true)
	-- (The tree shortens a long line.)
	expect(app:tree(CARD)).to_contain("This request is no longer waiting, or this window can't")
	publish(app, {}, { "s2" })
	app:click(`{APPROVED} >> role:button "Revoke"`)
	settle(app)
	expect(app:has(APPROVED)).to_be(true)
	expect(app:tree(APPROVED)).to_contain("Couldn't revoke it: this window can't reach its engine.")
end)
