-- Forge (`running-subagents-card`): under a chat's latest message, a card
-- of its side chats at work, while the chat itself is at rest: how many, and
-- for each its task's tag, its title, its device when it's another one, how
-- long its turn has run, and what it is doing. A row opens its chat beside
-- this one. The rules alone (screens/chat/forge_running_rules, the GPUI
-- app's `running_children.rs` tests), then the card on ui/chat_fixture.luau.

local Rules = require("../screens/chat/forge_running_rules")

-- Sessions' value: a coordinator with children, as `sessions` publishes them.
local function world(children: { any }, parent_status: string?): any
	return {
		here = "dev",
		devices = { { id = "dev", name = "This Mac" }, { id = "other", name = "Build box" } },
		chats = { { id = "coord", title = "Coordinator", device = "dev", status = parent_status } },
		children = { coord = children, ["t-2"] = { { id = "grand", parent = "t-2", title = "grand", device = "dev", status = "working" } } },
	}
end

local function child(id: string, status: string?, started: number?, more: any?): any
	local c: any = {
		id = id,
		parent = "coord",
		title = id,
		device = "dev",
		status = status,
		forge_running = if status == "working" then { started = started, activity = `doing {id}`, title = id } else nil,
	}
	for k, v in more or {} do
		c[k] = v
	end
	return c
end

local function ids(rows: { Rules.Row }): string
	local out = {}
	for _, r in rows do
		table.insert(out, r.id)
	end
	return table.concat(out, ",")
end

test("running children are working, direct, newest first", function()
	local now = world({
		child("t-1", "working", 70),
		child("t-2", "working", 95, { forge_running = { started = 95, activity = "doing t-2", tag = "t-2", title = "later" } }),
		child("idle-child", nil),
		child("waiting-child", "waiting"),
		child("asking-child", "input"),
		child("failed-child", "failed"),
		child("done-child", "done"),
	})
	local rows = Rules.rows(now, "coord", false)
	-- (Not its children's children, nor one at rest, waiting, asking, failed or done.)
	expect(ids(rows)).to_be("t-2,t-1")
	expect(rows[1].tag).to_be("t-2")
	expect(rows[1].title).to_be("later")
	expect(rows[1].name).to_be("t-2")
	expect(rows[1].device).to_be(nil)
	expect(rows[1].activity).to_be("doing t-2")
	-- One whose start isn't known comes last; ties go by id.
	local more = world({ child("b", "working", 5), child("z", "working", nil), child("a", "working", 5) })
	expect(ids(Rules.rows(more, "coord", false))).to_be("a,b,z")
end)

test("a quiet child reads Starting… only while it is young", function()
	expect(Rules.subline("", 3)).to_be("Starting…")
	expect(Rules.subline("", nil)).to_be("Starting…")
	expect(Rules.subline("", Rules.STARTING_SECS)).to_be(nil)
	expect(Rules.subline("cargo test", 900)).to_be("cargo test")
end)

test("elapsed is coarse", function()
	expect(Rules.elapsed(0)).to_be("<1m")
	expect(Rules.elapsed(59)).to_be("<1m")
	expect(Rules.elapsed(60)).to_be("1m")
	expect(Rules.elapsed(45 * 60)).to_be("45m")
	expect(Rules.elapsed(3 * 3600 + 5)).to_be("3h")
	expect(Rules.elapsed(47 * 3600)).to_be("47h")
	expect(Rules.elapsed(3 * 86400)).to_be("3d")
	expect(Rules.heading(1)).to_be("1 running")
	expect(Rules.heading(4)).to_be("4 running")
end)

test("hidden for side chats, and when none is running", function()
	local now = world({ child("side", nil), child("t-9", "failed") })
	-- A side chat's own page: the card never nests.
	now.children.side = { child("deep", "working", 1) }
	expect(#Rules.rows(now, "side", false)).to_be(0)
	expect(#Rules.rows(now, "coord", false)).to_be(0)
	-- A chat that isn't listed (archived, or gone), and no chat at all.
	expect(#Rules.rows(now, "nobody", false)).to_be(0)
	expect(#Rules.rows(now, nil, false)).to_be(0)
end)

test("hidden while the parent itself works", function()
	local kids = { child("t-4", "working", 2) }
	-- At rest with a working child: the card shows.
	expect(#Rules.rows(world(kids, nil), "coord", false)).to_be(1)
	expect(#Rules.rows(world(kids, "done"), "coord", false)).to_be(1)
	-- Its own turn runs: its working line has the place.
	expect(#Rules.rows(world(kids, "working"), "coord", false)).to_be(0)
	-- So does a send its host hasn't picked up yet.
	expect(#Rules.rows(world(kids, nil), "coord", true)).to_be(0)
end)

test("a remote device is named", function()
	local now = world({ child("t-3", "working", 2, { device = "other" }), child("t-5", "working", 1, { device = "unknown" }) })
	local rows = Rules.rows(now, "coord", false)
	expect(rows[1].device).to_be("Build box")
	-- (One whose device isn't known has no name to show.)
	expect(rows[2].device).to_be(nil)
end)

local CARD = "#forge-running-children"

local function chat(): any
	local app = mount("chat_fixture.luau")
	app:resize(1000, 800)
	app:frames(30)
	return app
end

test("a chat at rest shows its side chats at work under its latest message", function()
	local app = chat()
	expect(app:has(CARD)).to_be(false)
	app:command("forge_children_run")
	app:frames(30)
	expect(app:has(`{CARD} >> "3 running"`)).to_be(true)
	local tree = app:tree(CARD)
	-- Newest turn first: its tag apart from its title, "Starting…" while
	-- it has nothing to show.
	local port, fix, logs = string.find(tree, "Port the settings page", 1, true), string.find(tree, "Fix the flaky test", 1, true), string.find(tree, "Look into the logs", 1, true)
	expect(port ~= nil and fix ~= nil and logs ~= nil).to_be(true)
	expect((port :: number) < (fix :: number) and (fix :: number) < (logs :: number)).to_be(true)
	expect(app:has(`{CARD} >> "t-12"`)).to_be(true)
	expect(app:has(`{CARD} >> "Starting…"`)).to_be(true)
	expect(app:has(`{CARD} >> "<1m"`)).to_be(true)
	-- One on another device names it, with how long and what it is doing.
	expect(app:has(`{CARD} >> "Build box"`)).to_be(true)
	expect(app:has(`{CARD} >> "3m"`)).to_be(true)
	expect(app:has(`{CARD} >> "cargo test · 412 of 900"`)).to_be(true)
	-- One at rest isn't there.
	expect(string.find(tree, "Read the changelog", 1, true)).to_be(nil)
	expect(app:error()).to_be(nil)
end)

test("the card follows its chats: what one does next, and gone when all rest", function()
	local app = chat()
	app:command("forge_children_run")
	app:frames(30)
	app:command("forge_child_moves")
	app:frames(20)
	expect(app:has(`{CARD} >> "All 900 pass. Writing it up."`)).to_be(true)
	expect(app:has(`{CARD} >> "cargo test · 412 of 900"`)).to_be(false)
	app:command("forge_children_rest")
	app:frames(30)
	expect(app:has(CARD)).to_be(false)
	expect(app:error()).to_be(nil)
end)

test("the card gives way while the chat's own turn is on", function()
	local app = chat()
	app:command("forge_children_run")
	app:frames(30)
	expect(app:has(CARD)).to_be(true)
	-- Its row says working.
	app:command("forge_parent_works")
	app:frames(30)
	expect(app:has(CARD)).to_be(false)
	app:command("forge_parent_rests")
	app:frames(30)
	expect(app:has(CARD)).to_be(true)
	-- A reply being written here, before its row says so.
	app:command("start_reply")
	app:frames(30)
	expect(app:has(CARD)).to_be(false)
	app:command("end_reply")
	app:frames(40)
	expect(app:has(CARD)).to_be(true)
	expect(app:error()).to_be(nil)
end)

test("a running row opens its chat beside this one", function()
	local app = chat()
	app:command("forge_children_run")
	app:frames(30)
	app:click('role:button "Open running chat t-11: Fix the flaky test"')
	app:frames(40)
	local tabs = 0
	for _, s in (app:state("panel_sessions") :: any) or {} do
		for _, tab in s.tabs do
			if tab.kind == "side_chat" and tab.title == "t-11: Fix the flaky test" then
				tabs += 1
			end
		end
	end
	expect(tabs).to_be(1)
	-- (The chat stays, its card with it.)
	expect(app:has(CARD)).to_be(true)
end)

test("a side chat's page has no card of its own", function()
	local app = chat()
	app:command("forge_children_run")
	app:frames(20)
	app:command("go_s2")
	app:frames(40)
	expect(app:has(CARD)).to_be(false)
end)
