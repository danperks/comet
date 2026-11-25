-- Forge: the New Agent sheet (screens/shell/forge_agent_sheet), from the
-- "+" of the sidebar's Agents section: its name and tile, the projects in
-- its scope (one host's), what its coordinator runs on (the would-be
-- host's harnesses, the first offered and its default model picked), its
-- autonomy and first directive; Create Agent makes it and opens its
-- coordinator chat. And the form's rules on their own
-- (@account/forge_agent_rules).
-- On the shell in ui/shell_fixture.luau, the host's calls answered by
-- ui/forge_agents_stub.luau.

local agents = require("@account/forge_agent_rules")

local CALLS = "forge_agents_stub.luau::forge_agents_stub_calls"
local FORM = "forge_agents_stub.luau::forge_agents_stub_form"
local NAME = 'role:dialog >> role:textbox "Name"'

local function settle(app: any)
	app:frames(30)
end

local function calls(app: any): string
	return table.concat((app:state(CALLS) :: any) or {}, ",")
end

-- The shell, the registry read (two Agents, or `how`), the sheet open.
local function open(how: string?, before: string?): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 900)
	settle(app)
	app:command(how or "forge_agents_stub.registry")
	if before then
		app:command(before)
	end
	settle(app)
	app:click("#forge-agents-new")
	settle(app)
	return app
end

-- Whether the sheet shows (closed, once it has left).
local function showing(app: any): boolean
	app:frames(30)
	if not app:has("#forge-agent-sheet") then
		return false
	end
	local first = string.match(app:tree("#forge-agent-sheet"), "[^\n]+") or ""
	return string.find(first, " hidden", 1, true) == nil
end

-- Whether a radio or checkbox found by `selector` is on.
local function on(app: any, selector: string): boolean
	local tree = app:tree(selector)
	return string.find(tree, " checked", 1, true) ~= nil and string.find(tree, "unchecked", 1, true) == nil
end

local PROJECTS = {
	{ id = "atlas", name = "Atlas", device = "mac" },
	{ id = "zeron", name = "Zeron", device = "mac" },
	{ id = "borealis", name = "Borealis", device = "box" },
} :: any

test("Forge Agents: an Agent runs on one host: once a project is picked, only its device's can join", function()
	expect(agents.project_selectable(PROJECTS, {}, PROJECTS[3])).to_be(true)
	expect(agents.project_selectable(PROJECTS, { "atlas" }, PROJECTS[2])).to_be(true)
	expect(agents.project_selectable(PROJECTS, { "atlas" }, PROJECTS[3])).to_be(false)
	-- A pick toggles; one on another device is refused; the last one off
	-- frees the choice again.
	expect(table.concat(agents.toggle_project(PROJECTS, {}, "atlas"), ",")).to_be("atlas")
	expect(table.concat(agents.toggle_project(PROJECTS, { "atlas" }, "zeron"), ",")).to_be("atlas,zeron")
	expect(table.concat(agents.toggle_project(PROJECTS, { "atlas" }, "borealis"), ",")).to_be("atlas")
	expect(table.concat(agents.toggle_project(PROJECTS, { "atlas", "zeron" }, "atlas"), ",")).to_be("zeron")
	expect(table.concat(agents.toggle_project(PROJECTS, {}, "borealis"), ",")).to_be("borealis")
	expect(table.concat(agents.toggle_project(PROJECTS, {}, "nowhere"), ",")).to_be("")
end)

test("Forge Agents: a new Agent lives on its projects' device, else this one", function()
	expect(agents.draft_host(PROJECTS, {}, "mac")).to_be("mac")
	expect(agents.draft_host(PROJECTS, { "borealis" }, "mac")).to_be("box")
	expect(agents.draft_host(PROJECTS, { "atlas", "zeron" }, "mac")).to_be("mac")
	expect(agents.draft_host(PROJECTS, {}, nil)).to_be(nil)
end)

test("Forge Agents: the form needs a name of at most sixty characters and a harness", function()
	expect(agents.draft_problem("", "claude")).to_be("empty")
	expect(agents.draft_problem("   ", "claude")).to_be("empty")
	expect(agents.draft_problem(string.rep("a", 61), "claude")).to_be("long")
	expect(agents.draft_problem(string.rep("é", 60), "claude")).to_be(nil)
	expect(agents.draft_problem("Ada", nil)).to_be("harness")
	expect(agents.draft_problem("Ada", "")).to_be("harness")
	expect(agents.draft_problem("  Ada  ", "claude")).to_be(nil)
end)

test("Forge Agents: a limit's stepper stays between one and its bound", function()
	expect(agents.step_limit(3, 1, 16)).to_be(4)
	expect(agents.step_limit(16, 1, 16)).to_be(16)
	expect(agents.step_limit(1, -1, 16)).to_be(1)
	expect(agents.step_limit(40, 0, 10)).to_be(10)
end)

test("Forge Agents: a tile not made yet shows the icon picked, else the name's initial", function()
	expect(agents.glyph_of("rocket", "Ada").kind).to_be("icon")
	expect(agents.glyph_of("rocket", "Ada").value).to_be("rocket")
	expect(agents.glyph_of(nil, "  ada").kind).to_be("initial")
	expect(agents.glyph_of(nil, "  ada").value).to_be("A")
	expect(agents.glyph_of(nil, "émile").value).to_be("é")
	expect(agents.glyph_of(nil, "").value).to_be("")
end)

test("Forge Agents: the registry read, the section offers a new Agent, even with none", function()
	local app = mount("shell_fixture.luau")
	app:resize(1200, 900)
	settle(app)
	expect(app:has("#forge-agents-new")).to_be(false)
	app:command("forge_agents_stub.empty")
	settle(app)
	expect(app:has("#forge-agents")).to_be(true)
	expect(app:has("#forge-agents-new")).to_be(true)
	expect(app:count(".forge-agent-tile")).to_be(0)
end)

test("Forge Agents: the sheet opens on this device's harnesses, the first and its default model picked", function()
	local app = open()
	expect(app:has('role:dialog "New Agent"')).to_be(true)
	-- The keyboard starts in its name.
	expect(app:tree(NAME)).to_contain("focused")
	expect(showing(app)).to_be(true)
	expect(calls(app)).to_contain("harnesses:mac")
	expect(app:count(".forge-agent-sheet-harness")).to_be(2)
	expect(on(app, "#forge-agent-sheet-harness-claude")).to_be(true)
	expect(on(app, "#forge-agent-sheet-harness-codex")).to_be(false)
	expect(calls(app)).to_contain("models:mac:claude")
	-- Sonnet is the one Claude Code marks as its default.
	expect(app:tree("#forge-agent-sheet")).to_contain("Sonnet")
	-- Pragmatic to start, and what that means.
	expect(app:tree("#forge-agent-sheet-autonomy-hint")).to_contain("asks before merging or posting")
	-- Both of the fixture's projects, with the device each is on.
	expect(app:count(".forge-agent-sheet-project")).to_be(2)
	expect(app:tree("#forge-agent-sheet-project-borealis")).to_contain("devbox")
end)

test("Forge Agents: an Agent needs a name: Create says so, and the form stays", function()
	local app = open()
	app:click('role:dialog >> role:button "Create Agent"')
	settle(app)
	expect(app:tree("#forge-agent-sheet-error")).to_contain("Name the Agent.")
	expect(string.find(calls(app), "create:", 1, true)).to_be(nil)
	expect(showing(app)).to_be(true)
end)

test("Forge Agents: Create Agent sends the form and opens the new Agent's coordinator chat", function()
	local app = open()
	app:fill(NAME, "Grace")
	app:click("#forge-agent-sheet-project-atlas >> role:checkbox")
	app:click("#forge-agent-sheet-harness-codex")
	settle(app)
	expect(calls(app)).to_contain("models:mac:codex")
	app:click('#forge-agent-sheet-autonomy >> "Autonomous"')
	settle(app)
	expect(app:tree("#forge-agent-sheet-autonomy-hint")).to_contain("still asks to merge")
	app:fill('role:dialog >> role:textbox "First directive"', "Port the Agents")
	app:click('role:dialog >> role:button "Create Agent"')
	settle(app)
	local form = app:state(FORM) :: any
	expect(form.name).to_be("Grace")
	expect(table.concat(form.projects, ",")).to_be("atlas")
	expect(form.device).to_be("mac")
	expect(form.harness).to_be("codex")
	expect(form.model).to_be("gpt-5")
	expect(form.reasoning).to_be("high")
	expect(form.autonomy).to_be("autonomous")
	expect(form.directive).to_be("Port the Agents")
	expect(form.icon).to_be(nil)
	expect(form.tint).to_be(nil)
	-- The sheet is gone, its chat open, its row in the sidebar.
	expect(showing(app)).to_be(false)
	expect(app:state("shell_route_path")).to_be("/session/grace-chat")
	expect(app:has("#forge-agent-grace")).to_be(true)
end)

test("Forge Agents: the tile beside the name opens the icon and colour picker, and shows what's picked", function()
	local app = open()
	expect(app:has("#forge-agent-sheet-picker")).to_be(false)
	app:fill(NAME, "Grace")
	app:click("#forge-agent-sheet-look")
	settle(app)
	expect(app:has("#forge-agent-sheet-picker")).to_be(true)
	-- No colour, then each tint; no icon (the initial), then each icon.
	expect(app:count("#forge-agent-sheet-picker >> .forge-agent-tint")).to_be(4)
	expect(app:count("#forge-agent-sheet-picker >> .forge-agent-icon")).to_be(6)
	expect(on(app, "#forge-agent-sheet-picker-tint-none")).to_be(true)
	expect(on(app, "#forge-agent-sheet-picker-icon-none")).to_be(true)
	app:click("#forge-agent-sheet-picker-tint-green")
	app:click("#forge-agent-sheet-picker-icon-bug")
	settle(app)
	expect(on(app, "#forge-agent-sheet-picker-tint-green")).to_be(true)
	expect(on(app, "#forge-agent-sheet-picker-tint-none")).to_be(false)
	expect(on(app, "#forge-agent-sheet-picker-icon-bug")).to_be(true)
	app:click('role:dialog >> role:button "Create Agent"')
	settle(app)
	local form = app:state(FORM) :: any
	expect(form.icon).to_be("bug")
	expect(form.tint).to_be("green")
end)

test("Forge Agents: a pick taken back in the picker leaves the Agent its initial on the neutral tile", function()
	local app = open()
	app:fill(NAME, "Grace")
	app:click("#forge-agent-sheet-look")
	settle(app)
	app:click("#forge-agent-sheet-picker-tint-red")
	app:click("#forge-agent-sheet-picker-icon-bolt")
	settle(app)
	app:click("#forge-agent-sheet-picker-tint-none")
	app:click("#forge-agent-sheet-picker-icon-none")
	settle(app)
	app:click('role:dialog >> role:button "Create Agent"')
	settle(app)
	local form = app:state(FORM) :: any
	expect(form.icon).to_be(nil)
	expect(form.tint).to_be(nil)
end)

test("Forge Agents: a project on another device can't join the first pick's", function()
	local app = open()
	app:click("#forge-agent-sheet-project-atlas >> role:checkbox")
	settle(app)
	app:click("#forge-agent-sheet-project-borealis >> role:checkbox")
	settle(app)
	expect(on(app, "#forge-agent-sheet-project-atlas >> role:checkbox")).to_be(true)
	expect(on(app, "#forge-agent-sheet-project-borealis >> role:checkbox")).to_be(false)
	-- Taken back, the other device's is free to pick.
	app:click("#forge-agent-sheet-project-atlas >> role:checkbox")
	settle(app)
	app:click("#forge-agent-sheet-project-borealis >> role:checkbox")
	settle(app)
	expect(on(app, "#forge-agent-sheet-project-borealis >> role:checkbox")).to_be(true)
end)

test("Forge Agents: a project on another device lists that device's harnesses, and the Agent is made there", function()
	local app = open()
	app:click("#forge-agent-sheet-project-borealis >> role:checkbox")
	settle(app)
	expect(calls(app)).to_contain("harnesses:box")
	expect(app:count(".forge-agent-sheet-harness")).to_be(1)
	expect(on(app, "#forge-agent-sheet-harness-opencode")).to_be(true)
	-- OpenCode lists no models: its default.
	expect(app:tree("#forge-agent-sheet")).to_contain("Default model")
	app:fill(NAME, "Remote")
	app:click('role:dialog >> role:button "Create Agent"')
	settle(app)
	local form = app:state(FORM) :: any
	expect(form.device).to_be("box")
	expect(form.harness).to_be("opencode")
	expect(form.model).to_be(nil)
end)

test("Forge Agents: with no harness on the device the sheet says so, and nothing is sent", function()
	local app = open(nil, "forge_agents_stub.no_harness")
	expect(app:tree("#forge-agent-sheet-no-harness")).to_contain("No harness is set up on this device.")
	app:fill(NAME, "Grace")
	app:click('role:dialog >> role:button "Create Agent"')
	settle(app)
	expect(app:tree("#forge-agent-sheet-error")).to_contain("Pick a harness for the coordinator.")
	expect(string.find(calls(app), "create:", 1, true)).to_be(nil)
end)

test("Forge Agents: harnesses that can't be listed say why", function()
	local app = open(nil, "forge_agents_stub.harness_error")
	expect(app:tree("#forge-agent-sheet-harness-error")).to_contain("Couldn't list harnesses: Not connected.")
end)

test("Forge Agents: a new Agent refused says why in the host's words, and the form stays as it was", function()
	local app = open()
	app:fill(NAME, "Grace")
	app:command("forge_agents_stub.refuse_next")
	app:click('role:dialog >> role:button "Create Agent"')
	settle(app)
	expect(calls(app)).to_contain("create:Grace")
	expect(app:tree("#forge-agent-sheet-error")).to_contain("refused")
	expect(showing(app)).to_be(true)
	expect(app:has("#forge-agent-grace")).to_be(false)
	-- Sent again, it goes through.
	app:click('role:dialog >> role:button "Create Agent"')
	settle(app)
	expect(showing(app)).to_be(false)
	expect(app:has("#forge-agent-grace")).to_be(true)
end)

test("Forge Agents: the sheet opens clean each time", function()
	local app = open()
	app:fill(NAME, "Grace")
	app:click("#forge-agent-sheet-project-atlas >> role:checkbox")
	app:key("Escape")
	settle(app)
	expect(showing(app)).to_be(false)
	app:click("#forge-agents-new")
	settle(app)
	expect(app:tree(NAME)).never.to_contain("Grace")
	expect(on(app, "#forge-agent-sheet-project-atlas >> role:checkbox")).to_be(false)
end)
