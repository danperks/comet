-- Forge (session-list-sync): the sidebar's view options follow the account
-- (screens/shell/forge_session_list over @account/forge_session_list). A
-- frame's written choices are set over this device's, the rest staying; an
-- account holding none is seeded with this device's; a change here is
-- written, and only after the first frame. The host's side is
-- src/forge_session_list.rs (its own tests); here ui/forge_sidebar_stub
-- answers as it would, on the shell in ui/shell_fixture.luau.

local SIDE = "#shell-sidebar"
local KEY = "screens/shell/sidebar.luau::"
local STUB = "forge_sidebar_stub.luau::"
local SETS = `{STUB}forge_sidebar_stub_sets`
local FRAME = `{STUB}forge_sidebar_stub_frame`

local function settle(app: any)
	app:frames(40)
end

local function open(): any
	local app = mount("shell_fixture.luau")
	app:resize(1402, 1000)
	settle(app)
	return app
end

local function says(app: any, display: { [string]: any })
	app:set_state(FRAME, display)
	app:command("forge_sidebar_stub.account_says")
	settle(app)
end

local function st(app: any, name: string): any
	return app:state(`{KEY}{name}`)
end

-- A record's fields, sorted: "a=1 b=true".
local function fields(t: { [string]: any }): string
	local out = {}
	for k, v in t do
		table.insert(out, `{k}={tostring(v)}`)
	end
	table.sort(out)
	return table.concat(out, " ")
end

-- What a default zgx sidebar holds, as the account names it.
local MINE = "compact=true organization=byProject showActivity=true showBranch=true showHarness=true showMachineLabel=true showProjectIcon=true showProjectLabel=true showPullRequest=true sort=lastUpdated statusDot=false"

test("Forge session list: nothing is written before the account has been heard", function()
	local app = open()
	app:set_state(`{KEY}shell_sidebar_compact`, false)
	app:set_state(`{KEY}forge_sidebar_status_dot`, true)
	settle(app)
	expect(#app:state(SETS)).to_be(0)
end)

test("Forge session list: an account holding none is seeded with this device's choices, once its replica has heard", function()
	local app = open()
	-- Not heard from the server yet: nothing to seed.
	app:command("forge_sidebar_stub.account_unheard")
	settle(app)
	expect(#app:state(SETS)).to_be(0)
	app:command("forge_sidebar_stub.account_empty")
	settle(app)
	local sets = app:state(SETS)
	expect(#sets).to_be(1)
	expect(fields(sets[1])).to_be(MINE)
	-- Nothing here changed by it.
	expect(st(app, "shell_sidebar_compact")).to_be(true)
	expect(table.concat(st(app, "shell_sidebar_organize"), ">")).to_be("project")
end)

test("Forge session list: a frame's written choices are set over this device's; the rest stay", function()
	local app = open()
	app:set_state(`{KEY}shell_sidebar_show_branch`, false)
	settle(app)
	says(app, { organization = "byStatus", sort = "created", statusDot = true, showActivity = false, compact = false, showMachineLabel = false, titleFirst = true, showSideChats = false })
	expect(table.concat(st(app, "shell_sidebar_organize"), ">")).to_be("status")
	expect(st(app, "shell_sidebar_sort")).to_be("created")
	expect(st(app, "forge_sidebar_status_dot")).to_be(true)
	expect(st(app, "forge_sidebar_show_activity")).to_be(false)
	expect(st(app, "shell_sidebar_compact")).to_be(false)
	expect(st(app, "forge_sidebar_show_machine")).to_be(false)
	-- Never written by the account: as this device has them.
	expect(st(app, "forge_sidebar_show_workspace")).to_be(true)
	expect(st(app, "shell_sidebar_show_branch")).to_be(false)
	expect(st(app, "shell_sidebar_show_harness")).to_be(true)
	-- The sidebar shows it: Status's buckets, a mark by a time gone.
	expect(app:has(`{SIDE} >> role:button "Needs attention"`) or app:tree(SIDE):find("Needs attention", 1, true) ~= nil).to_be(true)
	-- And applying it writes nothing back.
	expect(#app:state(SETS)).to_be(0)
	-- A later frame changes only what it names otherwise.
	says(app, { organization = "byStatus", sort = "lastUpdated", statusDot = true })
	expect(st(app, "shell_sidebar_sort")).to_be("updated")
	expect(st(app, "shell_sidebar_compact")).to_be(false)
	expect(#app:state(SETS)).to_be(0)
end)

test("Forge session list: a choice changed here is written, it alone", function()
	local app = open()
	says(app, { organization = "byProject", sort = "lastUpdated", showProjectLabel = true, showMachineLabel = true, showActivity = true, statusDot = false, compact = true, showProjectIcon = true, showHarness = true, showBranch = true, showPullRequest = true })
	expect(#app:state(SETS)).to_be(0)
	app:set_state(`{KEY}forge_sidebar_status_dot`, true)
	settle(app)
	local sets = app:state(SETS)
	expect(#sets).to_be(1)
	expect(fields(sets[1])).to_be("statusDot=true")
	-- From the menu, as a person would: Sort by Created.
	app:click(`{SIDE} >> role:button "Sidebar view options"`)
	settle(app)
	app:click('role:checkbox "Created"[2]')
	settle(app)
	sets = app:state(SETS)
	expect(fields(sets[#sets])).to_be("sort=created")
	app:key("Escape")
	-- Organize: one list, then Status.
	app:set_state(`{KEY}shell_sidebar_organize`, {})
	settle(app)
	sets = app:state(SETS)
	expect(fields(sets[#sets])).to_be("organization=inOneList")
	app:set_state(`{KEY}shell_sidebar_organize`, { "status" })
	settle(app)
	sets = app:state(SETS)
	expect(fields(sets[#sets])).to_be("organization=byStatus")
end)

test("Forge session list: a choice the account never wrote goes with the next change here", function()
	local app = open()
	-- The account holds only its Organize; this device's Compact is off.
	app:set_state(`{KEY}shell_sidebar_compact`, false)
	settle(app)
	says(app, { organization = "byDevice" })
	expect(table.concat(st(app, "shell_sidebar_organize"), ">")).to_be("device")
	expect(#app:state(SETS)).to_be(0)
	app:set_state(`{KEY}shell_sidebar_show_harness`, false)
	settle(app)
	local sets = app:state(SETS)
	expect(#sets).to_be(1)
	-- Everything it lacked, this device's: Organize alone it had.
	expect(fields(sets[1])).to_be("compact=false showActivity=true showBranch=true showHarness=false showMachineLabel=true showProjectIcon=true showProjectLabel=true showPullRequest=true sort=lastUpdated statusDot=false")
end)

test("Forge session list: Organize's levels map to the account's one choice", function()
	local app = open()
	-- By project then device is the account's "by project": heard, the
	-- second level stays.
	app:set_state(`{KEY}shell_sidebar_organize`, { "project", "device" })
	settle(app)
	says(app, { organization = "byProject" })
	expect(table.concat(st(app, "shell_sidebar_organize"), ">")).to_be("project>device")
	expect(#app:state(SETS)).to_be(0)
	for _, case in { { "byDevice", "device" }, { "byLastUpdated", "updated" }, { "byCreated", "created" }, { "byStatus", "status" }, { "inOneList", "" }, { "byProject", "project" } } do
		says(app, { organization = case[1] })
		expect(table.concat(st(app, "shell_sidebar_organize"), ">")).to_be(case[2])
	end
	-- One this build doesn't know: left as it is.
	says(app, { organization = "byMoonPhase" })
	expect(table.concat(st(app, "shell_sidebar_organize"), ">")).to_be("project")
	expect(#app:state(SETS)).to_be(0)
	-- Device then project here is the account's "by device".
	app:set_state(`{KEY}shell_sidebar_organize`, { "device", "project" })
	settle(app)
	local sets = app:state(SETS)
	expect(sets[#sets].organization).to_be("byDevice")
end)

test("Forge session list: Workspace and Machine off, heard, turn Location off with them", function()
	local app = open()
	says(app, { showProjectLabel = false, showMachineLabel = false })
	expect(st(app, "shell_sidebar_show_location")).to_be(false)
	says(app, { showProjectLabel = true, showMachineLabel = false })
	expect(st(app, "shell_sidebar_show_location")).to_be(true)
	expect(st(app, "forge_sidebar_show_machine")).to_be(false)
end)
