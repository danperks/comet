-- Forge: what an Agent's coordinator shows in its reply (screens/chat/
-- forge_agent_blocks): `ask_human` as a card whose buttons answer the
-- Agent's prompt, following the prompt as its host has it; the chats a call
-- started as lines naming them. On the chat page in ui/chat_fixture.luau,
-- the host's calls answered by ui/forge_agents_stub.luau.

local CALLS = "forge_agents_stub.luau::forge_agents_stub_calls"
local CARD = "#forge-ask-ask1"

local function settle(app: any)
	app:frames(30)
end

local function open(command: string): any
	local app = mount("chat_fixture.luau")
	app:resize(1000, 800)
	settle(app)
	app:command(command)
	settle(app)
	return app
end

local function calls(app: any): string
	return table.concat((app:state(CALLS) :: any) or {}, ",")
end

-- A button of the card, as the tree has it (its line).
local function button(app: any, label: string): string
	for line in app:tree(CARD):gmatch("[^\n]+") do
		if line:find(` button "{label}"`, 1, true) then
			return line
		end
	end
	error(`no "{label}" on the card`)
end

test("Forge Agents: while its call runs, the card waits: the question, its options not yet to press", function()
	local app = open("forge_agents_stub.ask_in_chat")
	local tree = app:tree(CARD)
	expect(tree).to_contain("Which branch?")
	expect(tree).to_contain("main")
	expect(tree).to_contain("release")
	expect(button(app, "main")).to_contain("disabled")
	expect(app:has(`{CARD} >> "Other…"`)).to_be(false)
	-- Its Agent's prompts are followed while it shows.
	expect(calls(app)).to_contain("follow:ada")
end)

test("Forge Agents: once the call returns, a button answers the prompt and is marked", function()
	local app = open("forge_agents_stub.ask_in_chat")
	app:command("forge_agents_stub.ask_returns")
	settle(app)
	expect(string.find(button(app, "main"), "disabled", 1, true)).to_be(nil)
	app:click(`{CARD} >> role:button "release"`)
	settle(app)
	expect(calls(app)).to_contain("answer:ada:q1:release")
	-- Answered: nothing more to press, the one picked checked.
	expect(button(app, "release")).to_contain(" checked")
	expect(button(app, "main")).to_contain(" unchecked")
	expect(button(app, "main")).to_contain("disabled")
	expect(app:has(`{CARD} >> "Other…"`)).to_be(false)
end)

test("Forge Agents: Other… takes a typed answer, said under the card", function()
	local app = open("forge_agents_stub.ask_in_chat")
	app:command("forge_agents_stub.ask_returns")
	settle(app)
	app:click(`{CARD} >> role:button "Other…"`)
	settle(app)
	app:type("#forge-ask-ask1-answer", "a new branch")
	app:key("Enter")
	settle(app)
	expect(calls(app)).to_contain("answer:ada:q1:a new branch")
	expect(app:tree(CARD)).to_contain("You answered: a new branch")
	expect(app:has("#forge-ask-ask1-answer")).to_be(false)
end)

test("Forge Agents: an answer refused says why, and the card stays open", function()
	local app = open("forge_agents_stub.ask_in_chat")
	app:command("forge_agents_stub.ask_returns")
	app:command("forge_agents_stub.refuse_next")
	settle(app)
	app:click(`{CARD} >> role:button "main"`)
	settle(app)
	expect(app:tree(CARD)).to_contain("refused")
	expect(string.find(button(app, "main"), "disabled", 1, true)).to_be(nil)
end)

test("Forge Agents: closed says why: replaced by a newer question, or answered in the chat", function()
	local app = open("forge_agents_stub.ask_in_chat")
	app:command("forge_agents_stub.ask_returns")
	app:command("forge_agents_stub.asked_again")
	settle(app)
	expect(app:tree(CARD)).to_contain("Closed: replaced by a newer question.")
	expect(button(app, "main")).to_contain("disabled")

	local other = open("forge_agents_stub.ask_in_chat")
	other:command("forge_agents_stub.ask_returns")
	other:command("forge_agents_stub.replied")
	settle(other)
	expect(other:tree(CARD)).to_contain("Closed: you replied in the chat instead.")
end)

test("Forge Agents: a host that can't be asked is said, nothing to press", function()
	local app = open("forge_agents_stub.ask_in_chat")
	app:command("forge_agents_stub.ask_returns")
	app:command("forge_agents_stub.unreachable")
	settle(app)
	expect(app:tree(CARD)).to_contain("Can't reach the Agent's device to check this question.")
	expect(button(app, "main")).to_contain("disabled")
end)

test("Forge Agents: in a chat no Agent has, the card is closed", function()
	local app = open("forge_agents_stub.ask_orphan")
	expect(app:tree(CARD)).to_contain("No longer open.")
	expect(button(app, "main")).to_contain("disabled")
	expect(string.find(calls(app), "follow:", 1, true)).to_be(nil)
end)

test("Forge Agents: a started chat is a line naming it as it's listed now, and opens it", function()
	local app = open("forge_agents_stub.ask_in_chat")
	local tree = app:tree("#transcript")
	-- A worker that's listed reads its title now; a chat that isn't, its
	-- label; one that didn't start says so.
	expect(tree).to_contain("Started worker")
	expect(tree).to_contain("Short chat")
	expect(string.find(tree, "Old label", 1, true)).to_be(nil)
	expect(tree).to_contain("Started chat")
	expect(tree).to_contain("Draft the notes")
	expect(tree).to_contain("Couldn't start worker")
	expect(tree).to_contain("Run the benchmarks")
	app:click('role:button "Started worker Short chat"')
	settle(app)
	local tabs = 0
	for _, s in (app:state("panel_sessions") :: any) or {} do
		for _, tab in s.tabs do
			if tab.kind == "side_chat" and tab.title == "Short chat" then
				tabs += 1
			end
		end
	end
	expect(tabs).to_be(1)
end)
