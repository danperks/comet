-- A message another chat sent: `Message from [mark] Chat ⌄`, a line that
-- folds its words under it (Forge: ds/forge_agent_line, tests/forge_agent_line),
-- the chat's title as it's listed now, its name opening it in the panel; one no
-- longer listed reads as it did when sent, and opens nothing. On
-- ui/chat_fixture.luau.

local CHATS = "account/sessions.luau::sessions"

local function open(): any
	local app = mount("chat_fixture.luau")
	app:resize(1000, 800)
	app:frames(30)
	app:command("messages_from_chats")
	app:frames(30)
	return app
end

test("a message from a chat that isn't listed names it as it was sent, and opens nothing", function()
	local app = open()
	local tree = app:tree("#transcript")
	expect(tree).to_contain("Message from")
	expect(tree).to_contain("Gone chat")
	expect(app:has('role:link ~"Gone chat"')).to_be(false)
	-- Its words are under its line, once that's pressed (the second's).
	expect(string.find(tree, "Waiting on you.", 1, true)).to_be(nil)
	app:click('#transcript >> "Message from"[2]')
	app:frames(30)
	expect(app:tree("#transcript")).to_contain("Waiting on you.")
end)

test("no routing header in what shows", function()
	local app = open()
	local tree = app:tree("#transcript")
	expect(string.find(tree, "Reply to it with", 1, true)).to_be(nil)
end)

test("a message from a listed chat reads its title now and opens it", function()
	local app = open()
	local tree = app:tree("#transcript")
	expect(tree).to_contain("Short chat")
	expect(string.find(tree, "Old title", 1, true)).to_be(nil)
	app:click('role:link "Message from Short chat"')
	app:frames(40)
	-- A tab of the panel, beside this chat, which stays.
	local tabs = 0
	for _, s in (app:state("panel_sessions") :: any) or {} do
		for _, tab in s.tabs do
			if tab.kind == "side_chat" and tab.title == "Short chat" then
				tabs += 1
			end
		end
	end
	expect(tabs).to_be(1)
	expect(app:has('role:link "Message from Short chat"')).to_be(true)
end)

-- Forge: a listed chat that is an Agent's coordinator (account/forge_agents;
-- the registry from ui/forge_agents_stub.luau).
test("a message from an Agent's coordinator names the Agent, by its tile", function()
	local app = open()
	expect(app:has('role:link "Message from Short chat"')).to_be(true)
	app:command("forge_agents_stub.coordinates")
	app:frames(30)
	-- The Agent's name where its chat's title was, its tile where the mark.
	expect(app:has('role:link "Message from Agent Ada"')).to_be(true)
	expect(app:has('role:link "Message from Short chat"')).to_be(false)
	expect(app:has('role:link "Message from Agent Ada" >> .forge-agent-tile')).to_be(true)
	-- One that no Agent has reads as it did.
	expect(app:tree("#transcript")).to_contain("Gone chat")
	expect(app:error()).to_be_nil()
end)
