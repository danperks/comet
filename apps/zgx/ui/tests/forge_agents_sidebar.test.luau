-- Forge: Zeron Agents in the sidebar (screens/shell/forge_agents), from the
-- host's registry: a row an Agent over the sessions, its tile, its name and
-- what it's doing; its coordinator chat out of Sessions; its side chats at
-- work under it; a click opens its chat; renamed in place, by the Agents'
-- rule; refreshed from its menu and from the title bar. On the shell in
-- ui/shell_fixture.luau, the host's calls answered by ui/forge_agents_stub.luau.

local SIDE = "#shell-sidebar"
local CALLS = "forge_agents_stub.luau::forge_agents_stub_calls"
local ORDER = "screens/shell/forge_agents.luau::forge_agents_order"
local rules = require("@account/forge_agent_rules")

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

local function order(app: any): string
	return table.concat((app:state(ORDER) :: any) or {}, ",")
end

local function ids_of(list: { { id: string } }): string
	local out: { string } = {}
	for _, a in list do
		table.insert(out, a.id)
	end
	return table.concat(out, ",")
end

test("Forge Agents: pure ordering rules keep saved order, skip stale ids, append unseen agents, and move cleanly", function()
	local base = { { id = "ada" }, { id = "bo" }, { id = "cy" } }
	expect(ids_of(rules.ordered_agents(base, {}))).to_be("ada,bo,cy")
	expect(ids_of(rules.ordered_agents(base, nil))).to_be("ada,bo,cy")
	expect(ids_of(rules.ordered_agents(base, { "bo", "stale", "ada", "bo" }))).to_be("bo,ada,cy")
	expect(table.concat(rules.move_agent({ "ada", "bo", "cy" }, "cy", "ada"), ",")).to_be("cy,ada,bo")
	expect(table.concat(rules.move_agent({ "ada", "bo", "cy" }, "ada", "cy"), ",")).to_be("bo,cy,ada")
	expect(table.concat(rules.move_agent({ "ada", "bo" }, "bo", "ada"), ",")).to_be("bo,ada")
	expect(table.concat(rules.move_agent({ "bo", "ada" }, "bo", "ada"), ",")).to_be("ada,bo")
	expect(table.concat(rules.move_agent({ "ada", "bo" }, "missing", "ada"), ",")).to_be("ada,bo")
end)

test("Forge Agents: drag reorders up and down, syncs via reorder RPC, and keeps workers under their Agent", function()
	local app = open()
	expect(top(app, "#forge-agent-ada") < top(app, "#forge-agent-bo")).to_be(true)
	expect(top(app, "#forge-agent-ada") < top(app, "#forge-agent-worker-ada-w1")).to_be(true)
	expect(top(app, "#forge-agent-worker-ada-w2") < top(app, "#forge-agent-bo")).to_be(true)
	-- Drag Bo (bottom, single row) up onto Ada (top, with 2 workers).
	app:drag("#forge-agent-bo", "#forge-agent-ada")
	settle(app)
	expect(calls(app)).to_contain("reorder:bo,ada")
	expect(top(app, "#forge-agent-bo") < top(app, "#forge-agent-ada")).to_be(true)
	-- Ada's worker sub-rows stay beneath Ada.
	expect(top(app, "#forge-agent-ada") < top(app, "#forge-agent-worker-ada-w1")).to_be(true)
	expect(top(app, "#forge-agent-worker-ada-w1") < top(app, "#forge-agent-worker-ada-w2")).to_be(true)
	-- Drag Bo (now top) back down onto Ada's row restores Ada above Bo.
	app:drag("#forge-agent-bo", "#forge-agent-ada")
	settle(app)
	expect(calls(app)).to_contain("reorder:ada,bo")
	expect(top(app, "#forge-agent-ada") < top(app, "#forge-agent-bo")).to_be(true)
	expect(top(app, "#forge-agent-worker-ada-w2") < top(app, "#forge-agent-bo")).to_be(true)
	-- Drag Ada (tall block with workers) down onto Bo also swaps them.
	app:drag("#forge-agent-ada", "#forge-agent-bo")
	settle(app)
	expect(top(app, "#forge-agent-bo") < top(app, "#forge-agent-ada")).to_be(true)
	expect(top(app, "#forge-agent-ada") < top(app, "#forge-agent-worker-ada-w1")).to_be(true)
	-- Click still opens the coordinator chat after reordering.
	app:click("#forge-agent-bo")
	settle(app)
	expect(app:state("shell_route_path")).to_be("/session/bo-chat")
	expect(app:error()).to_be_nil()
end)

test("Forge Agents: Option+Up and Option+Down reorder the focused Agent and sync via reorder RPC", function()
	local app = open()
	expect(top(app, "#forge-agent-ada") < top(app, "#forge-agent-bo")).to_be(true)
	-- First click opens Bo's chat (moving focus to composer); second click
	-- on the already-open row focuses the row itself.
	app:click("#forge-agent-bo")
	settle(app)
	app:click("#forge-agent-bo")
	settle(app)
	app:key("alt+ArrowUp")
	settle(app)
	expect(calls(app)).to_contain("reorder:bo,ada")
	expect(top(app, "#forge-agent-bo") < top(app, "#forge-agent-ada")).to_be(true)
	-- Option+Down moves Bo back below Ada.
	app:key("alt+ArrowDown")
	settle(app)
	expect(calls(app)).to_contain("reorder:ada,bo")
	expect(top(app, "#forge-agent-ada") < top(app, "#forge-agent-bo")).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("Forge Agents: remote registry order is authoritative even after local moves, and appends new Agents after synced order", function()
	local app = open()
	-- Local move first: Bo above Ada.
	app:drag("#forge-agent-bo", "#forge-agent-ada")
	settle(app)
	expect(top(app, "#forge-agent-bo") < top(app, "#forge-agent-ada")).to_be(true)
	-- Remote device (e.g. iOS) reverses the order back to Ada above Bo.
	app:command("forge_agents_stub.remote_reorder")
	settle(app)
	expect(top(app, "#forge-agent-ada") < top(app, "#forge-agent-bo")).to_be(true)
	-- Another remote reorder puts Bo above Ada again.
	app:command("forge_agents_stub.remote_reorder")
	settle(app)
	expect(top(app, "#forge-agent-bo") < top(app, "#forge-agent-ada")).to_be(true)
	-- Registry update (Ada asks a question) keeps the synced order.
	app:command("forge_agents_stub.asks")
	settle(app)
	expect(app:tree("#forge-agent-ada")).to_contain("Needs you")
	expect(top(app, "#forge-agent-bo") < top(app, "#forge-agent-ada")).to_be(true)
	-- Create a third Agent ("Cy"): appended after the synced Bo, Ada order.
	app:click("#forge-agents-new")
	settle(app)
	app:fill('role:textbox "Name"', "Cy")
	settle(app)
	app:click('role:button "Create Agent"')
	settle(app)
	expect(app:has("#forge-agent-cy")).to_be(true)
	expect(top(app, "#forge-agent-bo") < top(app, "#forge-agent-ada")).to_be(true)
	expect(top(app, "#forge-agent-ada") < top(app, "#forge-agent-cy")).to_be(true)
	-- Inline rename still works after reordering and keeps order intact.
	app:right_click("#forge-agent-bo")
	settle(app)
	app:click('role:menuitem "Rename…"')
	settle(app)
	app:fill("#forge-agent-name-bo", "Bea")
	app:key("Enter")
	settle(app)
	expect(app:tree("#forge-agent-bo")).to_contain("Bea")
	expect(top(app, "#forge-agent-bo") < top(app, "#forge-agent-ada")).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("Forge Agents: dragging while inline renaming does not reorder", function()
	local app = open()
	app:right_click("#forge-agent-bo")
	settle(app)
	app:click('role:menuitem "Rename…"')
	settle(app)
	expect(app:has("#forge-agent-name-bo")).to_be(true)
	app:drag("#forge-agent-bo", "#forge-agent-ada")
	settle(app)
	expect(string.find(calls(app), "reorder:", 1, true)).to_be(nil)
	expect(order(app)).to_be("")
	expect(top(app, "#forge-agent-ada") < top(app, "#forge-agent-bo")).to_be(true)
	expect(app:error()).to_be_nil()
end)
