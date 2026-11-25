-- Forge: Zeron Agents in the sidebar (screens/shell/forge_agents), from the
-- host's registry: a row an Agent over the sessions, its tile, its name and
-- what it's doing; its coordinator chat out of Sessions; its side chats at
-- work under it; a click opens its chat; renamed in place, by the Agents'
-- rule; refreshed from its menu and from the title bar. On the shell in
-- ui/shell_fixture.luau, the host's calls answered by ui/forge_agents_stub.luau.

local SIDE = "#shell-sidebar"
local CALLS = "forge_agents_stub.luau::forge_agents_stub_calls"

local function settle(app: any)
	app:frames(30)
end

local function open(): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 900)
	settle(app)
	app:command("forge_agents_stub.registry")
	settle(app)
	return app
end

local function calls(app: any): string
	return table.concat((app:state(CALLS) :: any) or {}, ",")
end

-- Where a node stands (its top), by its id.
local function top(app: any, id: string): number
	for line in app:tree(id):gmatch("[^\n]+") do
		local y = line:match(" %-?%d+,(%-?%d+) ")
		if y then
			return tonumber(y) :: number
		end
	end
	error(`no {id}`)
end

test("Forge Agents: no registry, no section", function()
	local app = mount("shell_fixture.luau")
	app:resize(1200, 900)
	settle(app)
	expect(app:has("#forge-agents")).to_be(false)
end)

test("Forge Agents: the registry's Agents are listed oldest first, each with its tile and what it's doing", function()
	local app = open()
	expect(app:has("#forge-agents")).to_be(true)
	local tree = app:tree("#forge-agents")
	expect(tree).to_contain("Agents")
	expect(tree).to_contain("Ada")
	expect(tree).to_contain("Bo")
	expect(top(app, "#forge-agent-ada") < top(app, "#forge-agent-bo")).to_be(true)
	-- Ada has two side chats working (the finished one and a voice call's
	-- orchestrator aren't workers); Bo is paused.
	expect(app:tree("#forge-agent-ada")).to_contain("Working · 2 workers")
	expect(app:tree("#forge-agent-bo")).to_contain("Paused")
	expect(app:count(".forge-agent-tile")).to_be(2)
	-- Bo's tile is its emoji.
	expect(app:tree("#forge-agent-bo")).to_contain("🦊")
end)

test("Forge Agents: a coordinator chat is its Agent's row, not a session", function()
	local app = open()
	-- (The fixture's chats are titled as their Agents: once, in Agents.)
	expect(app:count(`{SIDE} >> role:button ~"Ada"`)).to_be(1)
	expect(app:has(`{SIDE} >> role:button ~"Fix the build"`)).to_be(true)
end)

test("Forge Agents: an Agent at work lists its side chats working, the one running longest first", function()
	local app = open()
	expect(app:count(".forge-agent-worker")).to_be(2)
	expect(top(app, "#forge-agent-worker-ada-w1") < top(app, "#forge-agent-worker-ada-w2")).to_be(true)
	expect(app:has("#forge-agent-worker-ada-w3")).to_be(false)
	expect(app:has("#forge-agent-worker-voice-orchestrator-1")).to_be(false)
	app:click("#forge-agent-worker-ada-w1")
	settle(app)
	expect(app:state("shell_route_path")).to_be("/session/ada-w1")
end)

test("Forge Agents: a prompt open outranks everything: Needs you", function()
	local app = open()
	app:command("forge_agents_stub.asks")
	settle(app)
	expect(app:tree("#forge-agent-ada")).to_contain("Needs you")
end)

test("Forge Agents: a click opens its coordinator chat, where the title bar offers Refresh", function()
	local app = open()
	expect(app:has("#forge-agent-refresh")).to_be(false)
	app:click("#forge-agent-ada")
	settle(app)
	expect(app:state("shell_route_path")).to_be("/session/ada-chat")
	expect(app:has("#forge-agent-refresh")).to_be(true)
	-- A session that coordinates none has no Refresh.
	app:click(`{SIDE} >> role:button ~"Fix the build"`)
	settle(app)
	expect(app:has("#forge-agent-refresh")).to_be(false)
end)

test("Forge Agents: the title bar's Refresh replaces the coordinator chat and opens the new one", function()
	local app = open()
	app:click("#forge-agent-ada")
	settle(app)
	app:click("#forge-agent-refresh")
	settle(app)
	expect(calls(app)).to_contain("refresh:ada")
	expect(app:state("shell_route_path")).to_be("/session/ada-chat-2")
	-- Still the Agent's chat: its row, and Refresh again.
	expect(app:count(`{SIDE} >> role:button ~"Ada"`)).to_be(1)
	expect(app:has("#forge-agent-refresh")).to_be(true)
end)

test("Forge Agents: a refresh refused says so, and the chat stays", function()
	local app = open()
	app:click("#forge-agent-ada")
	settle(app)
	app:command("forge_agents_stub.refuse_next")
	app:click("#forge-agent-refresh")
	settle(app)
	expect(app:state("shell_route_path")).to_be("/session/ada-chat")
	expect(app:has('~"Couldn\'t refresh the Agent"')).to_be(true)
end)

test("Forge Agents: its menu is Rename, Refresh and the copies: not a session's", function()
	local app = open()
	app:right_click("#forge-agent-bo")
	settle(app)
	expect(app:has('role:menuitem "Rename…"')).to_be(true)
	expect(app:has('role:menuitem "Refresh"')).to_be(true)
	expect(app:has('role:menuitem ~"Archive"')).to_be(false)
	expect(app:has('role:menuitem ~"Delete"')).to_be(false)
	expect(app:has('role:menuitem ~"Pin"')).to_be(false)
	app:click('role:menuitem "Refresh"')
	settle(app)
	expect(calls(app)).to_contain("refresh:bo")
	expect(app:state("shell_route_path")).to_be("/session/bo-chat-2")
end)

test("Forge Agents: renamed in its row: the Agent and its chat take the name", function()
	local app = open()
	app:right_click("#forge-agent-ada")
	settle(app)
	app:click('role:menuitem "Rename…"')
	settle(app)
	expect(app:has("#forge-agent-name-ada")).to_be(true)
	app:fill("#forge-agent-name-ada", "Grace")
	app:key("Enter")
	settle(app)
	expect(calls(app)).to_contain("rename:ada:Grace")
	expect(app:has("#forge-agent-name-ada")).to_be(false)
	expect(app:tree("#forge-agent-ada")).to_contain("Grace")
end)

test("Forge Agents: a name past the Agents' sixty characters is refused, and the field stays", function()
	local app = open()
	app:right_click("#forge-agent-ada")
	settle(app)
	app:click('role:menuitem "Rename…"')
	settle(app)
	app:fill("#forge-agent-name-ada", string.rep("a", 61))
	app:key("Enter")
	settle(app)
	expect(string.find(calls(app), "rename:", 1, true)).to_be(nil)
	expect(app:has("#forge-agent-name-ada")).to_be(true)
	expect(app:has('~"at most 60 characters"')).to_be(true)
	-- Esc keeps the old name.
	app:key("Escape")
	settle(app)
	expect(app:has("#forge-agent-name-ada")).to_be(false)
	expect(app:tree("#forge-agent-ada")).to_contain("Ada")
end)
