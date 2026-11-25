-- `secure_input` on the chat page (ui/agent_tools_fixture.luau, the host
-- stubbed): a secret an agent asks for shows as a card over its chat's
-- composer, is announced once, and Provide sends what was typed to the
-- host that listed the request and nowhere else: the field forgets it as
-- it goes, sent or not.

local SECRET = "hunter2-token"

local function request(id: string, chat: string, host: string?): any
	return {
		id = id,
		chat = chat,
		label = "API token",
		prompt = "For the deploy script.",
		env = "API_TOKEN",
		actions = "write API_TOKEN to .env.local",
		at = 1,
		host = host or "",
	}
end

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

local function list(app: any, requests: { any })
	app:set_state("fork.secure_input", requests)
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

local function chimes(app: any): number
	local n = 0
	for _, c in (app:state("settings_stub_calls") :: any) or {} do
		if c == "sound.play:request" then
			n += 1
		end
	end
	return n
end

local CARD = "#tool-secure-input-r1"
local FIELD = `{CARD} >> role:textbox`

test("secure input: a request shows in its own chat, with what the host will do", function()
	local app = open("s2")
	expect(app:has(CARD)).to_be(false)
	expect(app:state("fork_tool_tray_height")).to_be(0)
	list(app, { request("r1", "s2") })
	expect(app:has(CARD)).to_be(true)
	local card = app:tree(CARD)
	expect(card).to_contain("API token")
	expect(card).to_contain("For the deploy script.")
	-- (The tree shortens a long line.)
	expect(card).to_contain("Zeron will write API_TOKEN to .env.local.")
	expect(app:has(`{CARD} >> role:button "Provide"`)).to_be(true)
	expect(app:has(`{CARD} >> role:button "Decline"`)).to_be(true)
	-- The transcript keeps its room clear, as it does the composer's.
	expect((app:state("fork_tool_tray_height") :: number) > 0).to_be(true)
	-- Another chat's page doesn't show it; back, it's there again.
	app:command("go_s1")
	settle(app)
	expect(app:has(CARD)).to_be(false)
	app:command("go_s2")
	settle(app)
	expect(app:has(CARD)).to_be(true)
end)

test("secure input: a request is announced once, with a banner and the request chime", function()
	local app = open("s1")
	list(app, { request("r1", "s2") })
	expect(#calls(app, "fork.agent_tools.announce")).to_be(1)
	expect(calls(app, "fork.agent_tools.announce")[1]).to_be("fork.agent_tools.announce:API token requested|For the deploy script.|s2")
	expect(chimes(app)).to_be(1)
	-- Listed again (its host's stream came back, another request beside it):
	-- only the new one is said.
	list(app, { request("r1", "s2"), request("r2", "s1") })
	expect(#calls(app, "fork.agent_tools.announce")).to_be(2)
	expect(chimes(app)).to_be(2)
	list(app, {})
	list(app, { request("r1", "s2") })
	expect(#calls(app, "fork.agent_tools.announce")).to_be(2)
end)

test("secure input: Provide sends what was typed to the host that listed it, and the card goes", function()
	local app = open("s2")
	list(app, { request("r1", "s2", "box") })
	app:type(FIELD, SECRET)
	settle(app)
	app:click(`{CARD} >> role:button "Provide"`)
	settle(app)
	expect(calls(app, "fork.secure_input.answer")[1]).to_be(`fork.secure_input.answer:r1:secret:{#SECRET}:box`)
	expect(app:state("agent_tools_stub_last_secret")).to_be(SECRET)
	expect(app:has(CARD)).to_be(false)
	expect(app:state("fork_tool_tray_height")).to_be(0)
	-- Nothing the app keeps or logs names the value.
	for _, c in (app:state("agent_tools_stub_calls") :: any) or {} do
		expect(c).never.to_contain(SECRET)
	end
end)

test("secure input: Enter provides, an empty field doesn't", function()
	local app = open("s2")
	list(app, { request("r1", "s2") })
	app:click(`{CARD} >> role:button "Provide"`)
	settle(app)
	expect(#calls(app, "fork.secure_input.answer")).to_be(0)
	app:type(FIELD, SECRET)
	app:key("Enter")
	settle(app)
	expect(calls(app, "fork.secure_input.answer")[1]).to_be(`fork.secure_input.answer:r1:secret:{#SECRET}:`)
end)

-- (Leaving the field with something typed sends nothing either: Decline's
-- click takes the keyboard from it first.)
test("secure input: Decline sends no value, whatever was typed", function()
	local app = open("s2")
	list(app, { request("r1", "s2") })
	app:type(FIELD, SECRET)
	settle(app)
	app:click(`{CARD} >> role:button "Decline"`)
	settle(app)
	expect(calls(app, "fork.secure_input.answer")[1]).to_be("fork.secure_input.answer:r1:declined:")
	expect(app:state("agent_tools_stub_last_secret")).to_be("")
	expect(app:has(CARD)).to_be(false)
end)

test("secure input: a send that fails says so and keeps nothing", function()
	local app = open("s2")
	list(app, { request("r1", "s2", "box") })
	app:set_state("agent_tools_stub.answer", "offline")
	app:type(FIELD, SECRET)
	settle(app)
	app:click(`{CARD} >> role:button "Provide"`)
	settle(app)
	expect(app:has(CARD)).to_be(true)
	expect(app:tree(CARD)).to_contain("Couldn't reach the chat's device. Try again.")
	expect(app:tree(CARD)).never.to_contain(SECRET)
	-- The field was emptied as it went: pressing Provide again sends nothing.
	app:click(`{CARD} >> role:button "Provide"`)
	settle(app)
	expect(#calls(app, "fork.secure_input.answer")).to_be(1)
	-- A request answered meanwhile (another window, withdrawn) says that.
	app:set_state("agent_tools_stub.answer", "gone")
	app:type(FIELD, SECRET)
	settle(app)
	app:click(`{CARD} >> role:button "Provide"`)
	settle(app)
	expect(app:tree(CARD)).to_contain("This request is no longer waiting.")
end)

local function sessions_with(app: any, chats: { any })
	local now = table.clone(app:state("sessions") :: any)
	now.chats = chats
	app:set_state("sessions", now)
	settle(app)
end

-- The tray's foot, in the window: the y under its last card.
local function foot(app: any): number
	local x, y, w, h = string.match(app:tree("#chat-tool-tray"), "#chat%-tool%-tray (%-?[%d%.]+),(%-?[%d%.]+) ([%d%.]+)x([%d%.]+)")
	assert(x and w, "the tray is in the tree")
	return (tonumber(y) :: number) + (tonumber(h) :: number)
end

test("secure input: the card stands on the composer's floating pill, not under it", function()
	local app = open("s1")
	list(app, { request("r1", "s1") })
	local bare = foot(app)
	-- The composer says a pill floats over its top (a folded tray's "Todo
	-- 2/2"): the card clears it, by the pill and its gap.
	app:set_state("chat.pills.waiting|window", 120)
	settle(app)
	expect(bare - foot(app)).to_be(36)
	app:set_state("chat.pills.waiting|window", nil)
	settle(app)
	expect(foot(app)).to_be(bare)
end)

test("agent tools: the hosts listened to are the open chat's and those running a turn", function()
	local app = open("s2")
	local base = {
		{ id = "s1", title = "Long chat", device = "mac", updated = 0, created = 0 },
		{ id = "s2", title = "Short chat", device = "mac", updated = 0, created = 0 },
	}
	-- This device's own engine is always heard: no one is named for it.
	expect(#calls(app, "fork.agent_tools.follow")).to_be(0)
	-- A turn running on another device that's up names it; one on a device
	-- that's offline doesn't, nor does a chat there that's idle.
	local chats = table.clone(base)
	table.insert(chats, { id = "b1", title = "On the box", device = "box", status = "working", updated = 0, created = 0 })
	table.insert(chats, { id = "o1", title = "On the old laptop", device = "old", status = "working", updated = 0, created = 0 })
	sessions_with(app, chats)
	local told = calls(app, "fork.agent_tools.follow")
	expect(told[#told]).to_be("fork.agent_tools.follow:box")
	-- Its turn over, it's let go.
	chats = table.clone(base)
	table.insert(chats, { id = "b1", title = "On the box", device = "box", updated = 0, created = 0 })
	sessions_with(app, chats)
	told = calls(app, "fork.agent_tools.follow")
	expect(told[#told]).to_be("fork.agent_tools.follow:")
	-- Nothing new to say: nothing said.
	local n = #told
	sessions_with(app, chats)
	expect(#calls(app, "fork.agent_tools.follow")).to_be(n)
end)
