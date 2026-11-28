-- Forge: a Zeron Agent's pane (screens/panel/forge_agent_pane): a tab of
-- its coordinator chat's panel, opened from the title bar, the Agent's row
-- menu and the panel's home. Its head (tile, name, how it decides and
-- where it lives); the Board from the ledger, a task cancelled, a worker
-- opened; its memory files, read; its Settings (look, autonomy, limits,
-- Pause, Archive). On the shell in ui/shell_fixture.luau, the host's calls
-- answered by ui/forge_agents_stub.luau.

local CALLS = "forge_agents_stub.luau::forge_agents_stub_calls"
local PANE = "#forge-agent-pane"

local function settle(app: any)
	app:frames(30)
end

local function calls(app: any): string
	return table.concat((app:state(CALLS) :: any) or {}, ",")
end

-- How many times `what` was asked.
local function asked(app: any, what: string): number
	local n = 0
	for _, c in (app:state(CALLS) :: any) or {} do
		if c == what then
			n += 1
		end
	end
	return n
end

-- Whether a node is there and shows.
local function showing(app: any, sel: string): boolean
	if not app:has(sel) then
		return false
	end
	local first = string.match(app:tree(sel), "[^\n]+") or ""
	return string.find(first, " hidden", 1, true) == nil
end

-- Whether a radio found by `selector` is on.
local function on(app: any, selector: string): boolean
	local tree = app:tree(selector)
	return string.find(tree, " checked", 1, true) ~= nil and string.find(tree, "unchecked", 1, true) == nil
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

-- The shell, two Agents in the registry (then `more`, the stub's commands),
-- Ada's coordinator chat open and her pane beside it, on `view`.
local function open(view: string?, ...: string): any
	local app = mount("shell_fixture.luau")
	app:resize(1400, 900)
	settle(app)
	app:command("forge_agents_stub.registry")
	for _, more in { ... } do
		app:command(more)
	end
	settle(app)
	app:click("#forge-agent-ada")
	settle(app)
	app:click("#forge-agent-pane-open")
	settle(app)
	if view then
		app:click(`{PANE} >> role:tab "{view}"`)
		settle(app)
	end
	return app
end

test("Forge Agents: the title bar opens the Agent's pane: a tab beside its coordinator chat, named as the Agent", function()
	local app = mount("shell_fixture.luau")
	app:resize(1400, 900)
	settle(app)
	app:command("forge_agents_stub.registry")
	settle(app)
	-- Only an Agent's coordinator chat offers it.
	app:click('#shell-sidebar >> role:button ~"Fix the build"')
	settle(app)
	expect(app:has("#forge-agent-pane-open")).to_be(false)
	app:click("#forge-agent-ada")
	settle(app)
	expect(app:has(PANE)).to_be(false)
	app:click("#forge-agent-pane-open")
	settle(app)
	expect(showing(app, PANE)).to_be(true)
	expect(app:state("shell_route_path")).to_be("/session/ada-chat")
	expect(app:has('role:tablist "Panel tabs" >> role:tab ~"Ada"')).to_be(true)
	expect(app:tree("#forge-agent-pane-name")).to_contain("Ada")
	expect(app:tree("#forge-agent-pane-subtitle")).to_contain("Pragmatic · on MacBook Pro")
	-- Its host is read while the pane shows; with no task yet, the Board says so.
	expect(asked(app, "follow:ada")).to_be(1)
	expect(app:tree("#forge-agent-board-empty")).to_contain("No tasks yet. The coordinator adds them as it plans.")
	-- Asked for again, it's the same tab.
	app:click("#forge-agent-pane-open")
	settle(app)
	expect(app:count('role:tablist "Panel tabs" >> role:tab ~"Ada"')).to_be(1)
	expect(asked(app, "follow:ada")).to_be(1)
end)

test("Forge Agents: an Agent's row menu opens its Board or its Settings, its chat showing", function()
	local app = mount("shell_fixture.luau")
	app:resize(1400, 900)
	settle(app)
	app:command("forge_agents_stub.registry")
	settle(app)
	app:right_click("#forge-agent-bo")
	settle(app)
	app:click('role:menuitem "Agent Settings"')
	settle(app)
	expect(app:state("shell_route_path")).to_be("/session/bo-chat")
	expect(showing(app, "#forge-agent-settings")).to_be(true)
	expect(app:tree("#forge-agent-pane-subtitle")).to_contain("Cautious · on MacBook Pro · Paused")
	app:right_click("#forge-agent-bo")
	settle(app)
	app:click('role:menuitem "Open Board"')
	settle(app)
	expect(app:has("#forge-agent-settings")).to_be(false)
	expect(app:has("#forge-agent-board-empty")).to_be(true)
	expect(app:count('role:tablist "Panel tabs" >> role:tab ~"Bo"')).to_be(1)
end)

test("Forge Agents: the panel's home offers the Agent's pane in its coordinator chat, by A too", function()
	local app = mount("shell_fixture.luau")
	app:resize(1400, 900)
	settle(app)
	app:command("forge_agents_stub.registry")
	settle(app)
	-- A chat that coordinates none: no such row, and A opens nothing.
	app:click('#shell-sidebar >> role:button ~"Fix the build"')
	settle(app)
	app:click('#titlebar >> role:button "Panel"')
	expect(app:wait("#panel-empty", { timeout_ms = 15000 })).to_be(true)
	settle(app)
	expect(app:has("#panel-open-agent")).to_be(false)
	app:key("a")
	settle(app)
	expect(app:has(PANE)).to_be(false)
	-- Ada's: the row, and its letter.
	app:click("#forge-agent-ada")
	settle(app)
	if not app:has("#panel-empty") then
		app:click('#titlebar >> role:button "Panel"')
	end
	expect(app:wait("#panel-open-agent", { timeout_ms = 15000 })).to_be(true)
	settle(app)
	expect(app:has('#panel-open-agent >> "A"')).to_be(true)
	app:click("#panel-open-agent")
	settle(app)
	expect(showing(app, PANE)).to_be(true)
	expect(app:has('role:tablist "Panel tabs" >> role:tab ~"Ada"')).to_be(true)
	-- Bo's, by the letter.
	app:click("#forge-agent-bo")
	settle(app)
	if not app:has("#panel-empty") then
		app:click('#titlebar >> role:button "Panel"')
	end
	expect(app:wait("#panel-open-agent", { timeout_ms = 15000 })).to_be(true)
	settle(app)
	app:key("a")
	settle(app)
	expect(app:has('role:tablist "Panel tabs" >> role:tab ~"Bo"')).to_be(true)
end)

test("Forge Agents: the Board lists the ledger's tasks in columns, in order, only those with a task", function()
	local app = open(nil, "forge_agents_stub.ledger")
	expect(app:count(".forge-agent-column")).to_be(5)
	expect(app:has("#forge-agent-column-cancelled")).to_be(false)
	local order = { "running", "checking", "pending", "blocked", "done" }
	for i = 2, #order do
		expect(top(app, `#forge-agent-column-{order[i - 1]}`) < top(app, `#forge-agent-column-{order[i]}`)).to_be(true)
	end
	-- Verifying and in review share a column, each card saying which.
	expect(app:tree("#forge-agent-column-checking")).to_contain("Verifying / Review")
	expect(app:tree("#forge-agent-column-checking >> .forge-agent-column-count")).to_contain('"2"')
	expect(app:tree("#forge-agent-task-t-4")).to_contain("Attempt 1 of 3 · Review")
	expect(app:tree("#forge-agent-task-t-6")).to_contain("Attempt 1 of 3 · Verifying")
	-- Which attempt of how many its limit allows; none run yet, nothing said.
	expect(app:tree("#forge-agent-task-t-2")).to_contain("Attempt 2 of 3")
	expect(app:tree("#forge-agent-task-t-3")).never.to_contain("Attempt")
	-- Its newest check.
	expect(app:tree("#forge-agent-task-t-4")).to_contain("Check passed")
	expect(app:tree("#forge-agent-task-t-5")).to_contain("Check failed")
	expect(app:tree("#forge-agent-task-t-2")).never.to_contain("Check")
end)

test("Forge Agents: a task's card links to its worker chat, named as it's listed now, and opens it beside the coordinator", function()
	local app = open(nil, "forge_agents_stub.ledger")
	-- The one still running says so.
	expect(app:tree("#forge-agent-task-worker-t-2")).to_contain("Port the tests")
	expect(app:tree("#forge-agent-task-worker-t-2")).to_contain("live")
	expect(app:tree("#forge-agent-task-worker-t-4")).never.to_contain("live")
	-- One no longer listed is a Worker; a task with no attempt links nothing.
	expect(app:tree("#forge-agent-task-worker-t-5")).to_contain("Worker")
	expect(app:has("#forge-agent-task-worker-t-3")).to_be(false)
	app:click("#forge-agent-task-worker-t-2")
	settle(app)
	-- A tab of the coordinator's panel: the coordinator chat stays.
	expect(app:state("shell_route_path")).to_be("/session/ada-chat")
	expect(app:has('role:tablist "Panel tabs" >> role:tab ~"Port the tests"')).to_be(true)
end)

test("Forge Agents: a task still open can be cancelled from its card; one closed can't", function()
	local app = open(nil, "forge_agents_stub.ledger")
	expect(app:has("#forge-agent-task-cancel-t-1")).to_be(false)
	-- (Seen under the pointer.)
	expect(showing(app, "#forge-agent-task-cancel-t-3")).to_be(false)
	app:hover("#forge-agent-task-t-3")
	settle(app)
	expect(showing(app, "#forge-agent-task-cancel-t-3")).to_be(true)
	app:click("#forge-agent-task-cancel-t-3")
	settle(app)
	expect(calls(app)).to_contain("cancel_task:ada:t-3")
	expect(app:has("#forge-agent-column-pending")).to_be(false)
	expect(app:tree("#forge-agent-column-cancelled")).to_contain("Write the docs")
	expect(app:has("#forge-agent-task-cancel-t-3")).to_be(false)
end)

test("Forge Agents: a cancel refused says so, and the task stays", function()
	local app = open(nil, "forge_agents_stub.ledger")
	app:command("forge_agents_stub.refuse_next")
	app:hover("#forge-agent-task-t-3")
	settle(app)
	app:click("#forge-agent-task-cancel-t-3")
	settle(app)
	expect(app:has('~"Couldn\'t cancel the task"')).to_be(true)
	expect(app:tree("#forge-agent-column-pending")).to_contain("Write the docs")
end)

test("Forge Agents: a host that can't be asked is said; one lost since keeps what was read", function()
	local app = open(nil, "forge_agents_stub.unreachable")
	expect(app:tree("#forge-agent-pane-away")).to_contain("Couldn't reach MacBook Pro.")
	expect(app:has("#forge-agent-board")).to_be(false)
	expect(app:has("#forge-agent-board-empty")).to_be(false)
	app = open(nil, "forge_agents_stub.ledger")
	app:command("forge_agents_stub.host_lost")
	settle(app)
	expect(app:tree("#forge-agent-pane-away")).to_contain("Couldn't reach MacBook Pro.")
	expect(app:count(".forge-agent-column")).to_be(5)
end)

test("Forge Agents: Memory lists its home folder's files; one opens to its text", function()
	local app = open("Memory", "forge_agents_stub.ledger")
	expect(app:count(".forge-agent-memory-file")).to_be(4)
	expect(app:tree("#forge-agent-memory")).to_contain("topics/ports.md")
	expect(string.find(calls(app), "memory:", 1, true)).to_be(nil)
	app:click('#forge-agent-memory >> role:button "MEMORY.md"')
	settle(app)
	expect(calls(app)).to_contain("memory:ada:MEMORY.md")
	expect(app:tree("#forge-agent-memory-text")).to_contain("Ada's memory")
	expect(app:tree("#forge-agent-memory-text")).to_contain("The port goes group by group.")
	expect(app:has("#forge-agent-memory")).to_be(false)
	-- Back to the list.
	app:click("#forge-agent-memory-back")
	settle(app)
	expect(app:count(".forge-agent-memory-file")).to_be(4)
	-- An empty file says so; one that can't be read says why.
	app:click('#forge-agent-memory >> role:button "blank.md"')
	settle(app)
	expect(app:tree("#forge-agent-memory-file")).to_contain("Empty.")
	app:click("#forge-agent-memory-back")
	settle(app)
	app:click('#forge-agent-memory >> role:button "gone.md"')
	settle(app)
	expect(app:tree("#forge-agent-memory-error")).to_contain("Couldn't read it: refused")
end)

test("Forge Agents: with no memory file yet, Memory says so", function()
	local app = open("Memory")
	expect(app:tree("#forge-agent-memory-empty")).to_contain("No memory files yet.")
end)

test("Forge Agents: Settings marks the Agent's icon and colour, and a pick changes it", function()
	local app = open("Settings")
	expect(on(app, "#forge-agent-settings-picker-icon-rocket")).to_be(true)
	expect(on(app, "#forge-agent-settings-picker-tint-blue")).to_be(true)
	app:click("#forge-agent-settings-picker-tint-green")
	settle(app)
	expect(calls(app)).to_contain("update:ada:tint=green")
	expect(on(app, "#forge-agent-settings-picker-tint-green")).to_be(true)
	app:click("#forge-agent-settings-picker-icon-bug")
	settle(app)
	expect(calls(app)).to_contain("update:ada:icon=bug")
	expect(on(app, "#forge-agent-settings-picker-icon-bug")).to_be(true)
	-- None of either: its initial on the neutral tile.
	app:click("#forge-agent-settings-picker-tint-none")
	app:click("#forge-agent-settings-picker-icon-none")
	settle(app)
	expect(calls(app)).to_contain("update:ada:clear_tint=true")
	expect(calls(app)).to_contain("update:ada:clear_icon=true")
	expect(on(app, "#forge-agent-settings-picker-icon-none")).to_be(true)
	expect(on(app, "#forge-agent-settings-picker-tint-none")).to_be(true)
end)

test("Forge Agents: Settings changes how it decides, said in its head; refused, it goes back", function()
	local app = open("Settings")
	expect(app:tree("#forge-agent-settings-autonomy-hint")).to_contain("asks before merging or posting")
	app:click('#forge-agent-settings-autonomy >> "Cautious"')
	settle(app)
	expect(asked(app, "update:ada:autonomy=cautious")).to_be(1)
	expect(app:tree("#forge-agent-pane-subtitle")).to_contain("Cautious · on MacBook Pro")
	expect(app:tree("#forge-agent-settings-autonomy-hint")).to_contain("Asks before starting each task")
	app:command("forge_agents_stub.refuse_next")
	app:click('#forge-agent-settings-autonomy >> "Autonomous"')
	settle(app)
	expect(asked(app, "update:ada:autonomy=autonomous")).to_be(1)
	expect(app:has('~"Couldn\'t change the Agent"')).to_be(true)
	expect(app:tree("#forge-agent-pane-subtitle")).to_contain("Cautious · on MacBook Pro")
	expect(app:tree("#forge-agent-settings-autonomy-hint")).to_contain("Asks before starting each task")
	-- (Going back asked nothing more.)
	expect(asked(app, "update:ada:autonomy=cautious")).to_be(1)
end)

test("Forge Agents: Settings steps its limits: workers at once, attempts per task", function()
	local app = open("Settings", "forge_agents_stub.ledger")
	app:click('#forge-agent-settings-width >> role:button ~"Increase"')
	settle(app)
	expect(calls(app)).to_contain("update:ada:width=4")
	app:click('#forge-agent-settings-attempts >> role:button ~"Decrease"')
	settle(app)
	expect(calls(app)).to_contain("update:ada:attempts=2")
	-- The Board counts attempts against the new limit.
	app:click(`{PANE} >> role:tab "Board"`)
	settle(app)
	expect(app:tree("#forge-agent-task-t-2")).to_contain("Attempt 2 of 2")
end)

test("Forge Agents: Pause and Resume, said in its head and its row", function()
	local app = open("Settings")
	expect(app:tree("#forge-agent-settings-pause")).to_contain("Pause")
	app:click("#forge-agent-settings-pause")
	settle(app)
	expect(calls(app)).to_contain("update:ada:state=paused")
	expect(app:tree("#forge-agent-settings-pause")).to_contain("Resume")
	expect(app:tree("#forge-agent-pane-subtitle")).to_contain("Pragmatic · on MacBook Pro · Paused")
	app:click("#forge-agent-settings-pause")
	settle(app)
	expect(calls(app)).to_contain("update:ada:state=active")
	expect(app:tree("#forge-agent-pane-subtitle")).never.to_contain("Paused")
	-- Where its home folder is, on its host.
	expect(app:tree("#forge-agent-settings-home")).to_contain("Home: /Users/ada/.zeron/agents/ada")
end)

test("Forge Agents: Archive asks first; archived, the Agent leaves the sidebar", function()
	local app = open("Settings")
	app:click("#forge-agent-settings-archive")
	settle(app)
	expect(app:has('role:dialog "Archive this Agent?"')).to_be(true)
	expect(app:tree("role:dialog")).to_contain("Its coordinator chat is archived too")
	expect(string.find(calls(app), "state=archived", 1, true)).to_be(nil)
	-- Cancel leaves it.
	app:click('role:dialog >> role:button "Cancel"')
	settle(app)
	expect(string.find(calls(app), "state=archived", 1, true)).to_be(nil)
	expect(app:has("#forge-agent-ada")).to_be(true)
	app:click("#forge-agent-settings-archive")
	settle(app)
	app:click('role:dialog >> role:button "Archive"')
	settle(app)
	expect(calls(app)).to_contain("update:ada:state=archived")
	expect(app:has("#forge-agent-ada")).to_be(false)
end)

test("Forge Agents: renamed from its pane: the Agent, its chat and the tab take the name", function()
	local app = open("Settings")
	app:click("#forge-agent-settings-rename")
	settle(app)
	expect(app:has("#forge-agent-pane-name-editor")).to_be(true)
	app:fill("#forge-agent-pane-name-editor", "Grace")
	app:key("Enter")
	settle(app)
	expect(calls(app)).to_contain("rename:ada:Grace")
	expect(app:has("#forge-agent-pane-name-editor")).to_be(false)
	expect(app:tree("#forge-agent-pane-name")).to_contain("Grace")
	expect(app:has('role:tablist "Panel tabs" >> role:tab ~"Grace"')).to_be(true)
	expect(app:tree("#forge-agent-ada")).to_contain("Grace")
	-- Esc keeps the name.
	app:click("#forge-agent-settings-rename")
	settle(app)
	app:fill("#forge-agent-pane-name-editor", "Hopper")
	app:key("Escape")
	settle(app)
	expect(string.find(calls(app), "rename:ada:Hopper", 1, true)).to_be(nil)
	expect(app:tree("#forge-agent-pane-name")).to_contain("Grace")
end)

test("Forge Agents: its host is read only while the pane shows", function()
	local app = open()
	expect(asked(app, "follow:ada")).to_be(1)
	expect(asked(app, "unfollow:ada")).to_be(0)
	-- Another chat: the pane's panel is no longer the one showing.
	app:click('#shell-sidebar >> role:button ~"Fix the build"')
	settle(app)
	expect(asked(app, "unfollow:ada")).to_be(1)
end)
