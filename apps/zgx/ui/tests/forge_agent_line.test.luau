-- Forge (`agent-message-lines`): a message another chat sent, or its turn's
-- reply Zeron delivered, is one quiet line in the transcript, `Reply from
-- [mark] Chat ⌄`, that folds its words under it (folded until asked for);
-- the sender's name opens that chat. The line alone on
-- ui/forge_agent_line_fixture.luau, in a chat on ui/chat_fixture.luau
-- (tests/chat_sender has the rest: titles as listed now, nothing opened for
-- a chat that isn't).

local function lines(): any
	local app = mount("forge_agent_line_fixture.luau")
	app:resize(720, 420)
	app:frames(20)
	return app
end

test("a reply and a message read apart, and an Agent's is a message from the Agent", function()
	local app = lines()
	local tree = app:tree()
	-- A listed chat's message, by its title now.
	expect(app:has('role:link "Message from Layout pass"')).to_be(true)
	expect(string.find(tree, "Old title", 1, true)).to_be(nil)
	-- Its turn's reply.
	expect(app:has('role:link "Reply from t-3: Fix the flake"')).to_be(true)
	-- A chat that isn't listed: as it was sent, and nothing to open.
	expect(tree).to_contain("Gone chat")
	expect(app:has('role:link ~"Gone chat"')).to_be(false)
	-- An Agent's coordinator: the Agent's name, not its chat's title.
	expect(app:has('role:link "Message from Agent Zeron"')).to_be(true)
	expect(string.find(tree, "Lead's session", 1, true)).to_be(nil)
end)

test("the line folds its message: shut until pressed, and shut again", function()
	local app = lines()
	expect(app:has('"Done."')).to_be(false)
	expect(app:has('role:button "Hide the message"')).to_be(false)
	-- (Its lead: the name is its own press.)
	app:click('"Reply from"[1]')
	app:frames(20)
	expect(app:has('"Done."')).to_be(true)
	-- Its own alone.
	expect(app:has('"Go."')).to_be(false)
	expect(app:has('"Nobody home."')).to_be(false)
	expect((app:state("forge_agent_lines_open") :: any).m2).to_be(true)
	expect(app:has('role:button "Hide the message"')).to_be(true)
	app:click('"Reply from"[1]')
	app:frames(20)
	expect(app:has('"Done."')).to_be(false)
	expect((app:state("forge_agent_lines_open") :: any).m2).to_be(nil)
	expect(app:error()).to_be(nil)
end)

test("the sender's name opens its chat and leaves the line as it was", function()
	local app = lines()
	app:click('role:link "Reply from t-3: Fix the flake"')
	app:frames(20)
	expect(app:state("fixture_opened")).to_be("flake: t-3: Fix the flake")
	-- (Not the line's press: nothing unfolded.)
	expect(app:has('"Done."')).to_be(false)
	-- An Agent's opens its coordinator chat.
	app:click('role:link "Message from Agent Zeron"')
	app:frames(20)
	expect(app:state("fixture_opened")).to_be("lead: Zeron")
end)

test("a webhook's line names its channel, with no chat to open: the whole line folds", function()
	local app = lines()
	expect(app:has('role:button "Show the message" >> "Webhook from"')).to_be(true)
	expect(app:has('"GitHub Deploys"')).to_be(true)
	-- (A channel is no chat: nothing of it is a link.)
	expect(app:has('role:link ~"GitHub Deploys"')).to_be(false)
	expect(app:has('~"deploy"')).to_be(false)
	-- Its name's press is the line's.
	app:click('"GitHub Deploys"')
	app:frames(20)
	expect(app:has('~"deploy"')).to_be(true)
	expect((app:state("forge_agent_lines_open") :: any).m5).to_be(true)
	expect(app:state("fixture_opened")).to_be("")
	app:click('"Webhook from"')
	app:frames(20)
	expect(app:has('~"deploy"')).to_be(false)
	expect((app:state("forge_agent_lines_open") :: any).m5).to_be(nil)
	expect(app:error()).to_be(nil)
end)

local function chat(command: string?): any
	local app = mount("chat_fixture.luau")
	app:resize(1000, 800)
	app:frames(30)
	app:command(command or "forge_reply_from_chat")
	app:frames(30)
	return app
end

test("in a chat, a webhook's trigger is a line, its payload under it once opened", function()
	local app = chat("forge_webhook_message")
	expect(app:has('#transcript >> "Webhook from"')).to_be(true)
	expect(app:has('#transcript >> "GitHub Deploys"')).to_be(true)
	expect(app:has('#transcript >> role:link ~"GitHub Deploys"')).to_be(false)
	expect(app:has('#transcript >> ~"deploy"')).to_be(false)
	app:click('#transcript >> "GitHub Deploys"')
	app:frames(30)
	expect(app:has('#transcript >> ~"deploy"')).to_be(true)
	expect(app:has('#transcript >> role:button "Hide the message"')).to_be(true)
	-- (Nothing opened beside it.)
	for _, s in (app:state("panel_sessions") :: any) or {} do
		for _, tab in s.tabs do
			expect(tab.kind == "side_chat").to_be(false)
		end
	end
	expect(app:error()).to_be(nil)
end)

test("in a chat, another chat's reply is a line, its words under it once opened", function()
	local app = chat()
	expect(app:has('#transcript >> role:link "Reply from Short chat"')).to_be(true)
	expect(app:has('#transcript >> ~"the flake is fixed"')).to_be(false)
	app:click('#transcript >> "Reply from"')
	app:frames(30)
	expect(app:has('#transcript >> ~"the flake is fixed"')).to_be(true)
	expect(app:has('#transcript >> role:button "Hide the message"')).to_be(true)
	expect(app:error()).to_be(nil)
end)

test("in a chat, a reply's sender opens beside it", function()
	local app = chat()
	app:click('#transcript >> role:link "Reply from Short chat"')
	app:frames(40)
	local tabs = 0
	for _, s in (app:state("panel_sessions") :: any) or {} do
		for _, tab in s.tabs do
			if tab.kind == "side_chat" and tab.title == "Short chat" then
				tabs += 1
			end
		end
	end
	expect(tabs).to_be(1)
	-- (And its message stayed folded.)
	expect(app:has('#transcript >> ~"the flake is fixed"')).to_be(false)
end)
