-- Forge (transcript-density): the transcript's four levels of tool calls
-- and thinking (ds/forge_density: Summary, In progress, Full, Expanded),
-- what a turn with groups of tools shows at each, the level following the
-- account (screens/settings/forge_density over @account/forge_density),
-- and its row in Settings → Appearance. The host's side is
-- src/chat/density.rs (its own tests); here ui/forge_density_stub answers
-- as it would, on the chat in ui/chat_fixture.luau (its "Fix the failing
-- test", s8: a settled turn of words, a group of two calls, words) and the
-- shell in ui/shell_fixture.luau.

local Density = require("@ds/forge_density")
local Rules = require("../screens/settings/forge_density_rules")

local STUB = "forge_density_stub.luau::"
local SETS = `{STUB}forge_density_stub_sets`
local FRAME = `{STUB}forge_density_stub_frame`
local REST = "screens/settings/forge_density.luau::forge_transcript_density"
local COMPACT = "settings_compact_transcript"

-- The settled turn's group, and the working reply's as it goes.
local EARLIER = 'role:button "Ran 1 command · read 1 file"'
local AT_WORK = 'role:button "Ran 2 commands"'
local MOVED_ON = 'role:button "Ran 2 commands · read 1 file"'

local function settle(app: any)
	app:frames(40)
end

local function chat(): any
	local app = mount("chat_fixture.luau")
	app:resize(960, 900)
	app:command("go_s8")
	settle(app)
	return app
end

-- A frame from the account: it holds `key`.
local function says(app: any, key: string)
	app:set_state(FRAME, key)
	app:command("forge_density_stub.account_says")
	settle(app)
end

local function step(app: any, name: string)
	app:command(`forge_density_stub.{name}`)
	settle(app)
end

local function sets(app: any): { string }
	return app:state(SETS) or {}
end

-- The rules, as the GPUI app's tests stated them (crates/ui density.rs).

test("Forge density: each level is a pair of the old switch and the rest, and any pair is a level", function()
	for _, level in Density.LEVELS do
		local compact, rest = Rules.pair(level)
		expect(Rules.of(compact, rest)).to_be(level)
		expect(Density.known(level)).to_be(true)
	end
	expect(Density.known("verbose")).to_be(false)
	-- The old switch alone: on is Summary, off is Full.
	expect(Rules.of(true, nil)).to_be("compact")
	expect(Rules.of(false, nil)).to_be("default")
	-- Summary leaves the rest as it was, to come back to.
	local compact, rest = Rules.pair("compact")
	expect(compact).to_be(true)
	expect(rest).to_be_nil()
	expect(Rules.of(true, "detailed")).to_be("compact")
	expect(Rules.of(false, "detailed")).to_be("detailed")
	expect(Rules.of(false, "in-progress")).to_be("in-progress")
	-- A rest that isn't one reads as Full.
	expect(Rules.of(false, "compact")).to_be("default")
	expect(Rules.of(false, "verbose")).to_be("default")
end)

test("Forge density: a synced frame applies unless it echoes this device's own", function()
	local what, key = Rules.sync({ density = "detailed", seed = false }, "default")
	expect(`{what} {key}`).to_be("apply detailed")
	what, key = Rules.sync({ density = "detailed" }, "compact")
	expect(`{what} {key}`).to_be("apply detailed")
	what, key = Rules.sync({ density = "compact", seed = false }, "compact")
	expect(what).to_be_nil()
	expect(key).to_be_nil()
end)

test("Forge density: an empty account that may be seeded takes this device's level, unless that's the default", function()
	local what, key = Rules.sync({ seed = true }, "detailed")
	expect(`{what} {key}`).to_be("seed detailed")
	what, key = Rules.sync({ seed = true }, "compact")
	expect(`{what} {key}`).to_be("seed compact")
	-- A replica that hasn't heard from the server (or was seeded already)
	-- must not be.
	expect((Rules.sync({ seed = false }, "compact"))).to_be_nil()
	-- Nothing chosen here either.
	expect((Rules.sync({ seed = true }, "default"))).to_be_nil()
	-- A level this build can't read is no level.
	what, key = Rules.sync({ density = "verbose", seed = true }, "in-progress")
	expect(`{what} {key}`).to_be("seed in-progress")
	expect((Rules.sync({ density = "verbose", seed = false }, "in-progress"))).to_be_nil()
end)

test("Forge density: which groups open, what a closed one shows, and a reply's last group", function()
	-- (level, working, the one singled out) → open
	local cases = {
		{ "compact", true, false, true },
		{ "compact", false, false, false },
		{ "in-progress", true, true, false },
		{ "in-progress", false, false, false },
		{ "default", true, false, true },
		{ "default", false, true, true },
		{ "default", false, false, false },
		{ "detailed", false, false, true },
	}
	for _, c in cases do
		expect(`{c[1]} {c[2]} {c[3]} {Density.opens(c[1], c[2], c[3])}`).to_be(`{c[1]} {c[2]} {c[3]} {c[4]}`)
	end
	-- Only In progress's closed, trailing group shows a row.
	expect(Density.peeks("in-progress", false, true)).to_be(true)
	expect(Density.peeks("in-progress", true, true)).to_be(false)
	expect(Density.peeks("in-progress", false, false)).to_be(false)
	expect(Density.peeks("default", false, true)).to_be(false)
	-- The call the host named, else the last.
	local tools = { { id = "a" }, { id = "b" }, { id = "c" } }
	expect((Density.shown(tools, nil) :: any).id).to_be("c")
	expect((Density.shown(tools, "a") :: any).id).to_be("a")
	expect((Density.shown(tools, "gone") :: any).id).to_be("c")
	expect(Density.shown({}, nil)).to_be_nil()
	-- A reply's last group, and whether it ends the reply.
	local blocks = { { id = "p1", kind = "text" }, { id = "g:a", kind = "tools" }, { id = "p2", kind = "text" } }
	local id, trailing = Density.last_group(blocks)
	expect(`{id} {trailing}`).to_be("g:a false")
	id, trailing = Density.last_group({ blocks[1], blocks[2] })
	expect(`{id} {trailing}`).to_be("g:a true")
	-- (A compact reply's folded work is no group of its own.)
	id = Density.last_group({ blocks[1], { id = "work", kind = "work" } })
	expect(id).to_be_nil()
end)

-- What a turn with groups of tools shows, level by level.

test("Forge density: Full folds groups and keeps the conversation's latest one open", function()
	local app = chat()
	-- Nothing chosen: Full. The settled turn's group is the latest, so it
	-- stands open, its calls showing, with the words round it.
	expect(app:has(EARLIER)).to_be(true)
	expect(app:has('~"cargo test"')).to_be(true)
	expect(app:has('~"First I\'ll look around the tests."')).to_be(true)
	-- A reply at work: its group is the latest now, and the earlier one folds.
	step(app, "works")
	expect(app:has(AT_WORK)).to_be(true)
	expect(app:has('~"git status"')).to_be(true)
	expect(app:wait('~"cargo test"', { gone = true, timeout_ms = 3000 })).to_be(true)
	expect(app:has(EARLIER)).to_be(true)
	-- Done, it stays open: still the latest.
	step(app, "next")
	step(app, "settles")
	expect(app:has(MOVED_ON)).to_be(true)
	expect(app:has('~"main.rs"')).to_be(true)
	step(app, "says")
	expect(app:has('~"main.rs"')).to_be(true)
	-- Folded by its reader, it stays folded.
	app:click(MOVED_ON)
	expect(app:wait('~"main.rs"', { gone = true, timeout_ms = 3000 })).to_be(true)
end)

test("Forge density: In progress keeps groups closed, the trailing one showing the call it's at", function()
	local app = chat()
	says(app, "in-progress")
	expect(app:state(REST)).to_be("in-progress")
	-- Every group closed; one that doesn't end the conversation shows nothing
	-- under its line.
	expect(app:has(EARLIER)).to_be(true)
	expect(app:wait('~"cargo test"', { gone = true, timeout_ms = 3000 })).to_be(true)
	-- A reply at work stays closed too: under its line, the call still
	-- running (the first of two made together, as the host names it).
	step(app, "works")
	expect(app:has(AT_WORK)).to_be(true)
	expect(app:has('~"cargo build"')).to_be(true)
	expect(app:has('~"git status"')).to_be(false)
	-- It moves on: the call it's at now.
	step(app, "next")
	expect(app:has('~"main.rs"')).to_be(true)
	expect(app:has('~"cargo build"')).to_be(false)
	-- Thinking: the thought being written.
	step(app, "thinks")
	expect(app:has('~"the failure is in the tests"')).to_be(true)
	expect(app:has('~"main.rs"')).to_be(false)
	-- Done, on its group: the last call that ran.
	step(app, "settles")
	expect(app:has('~"main.rs"')).to_be(true)
	expect(app:has('~"the failure is in the tests"')).to_be(false)
	-- Words after it: the agent moved on, and the line goes.
	step(app, "says")
	expect(app:wait('~"main.rs"', { gone = true, timeout_ms = 3000 })).to_be(true)
	expect(app:has('~"The build is clean."')).to_be(true)
	-- Opened by its reader, it shows all its calls.
	app:click(MOVED_ON)
	settle(app)
	expect(app:has('~"cargo build"')).to_be(true)
	expect(app:has('~"git status"')).to_be(true)
	expect(app:has('~"main.rs"')).to_be(true)
end)

test("Forge density: Expanded opens every group, and each call in it", function()
	local app = chat()
	says(app, "detailed")
	expect(app:state(REST)).to_be("detailed")
	step(app, "works")
	step(app, "next")
	step(app, "settles")
	step(app, "says")
	-- Both groups open, settled, neither the conversation's last row.
	expect(app:has('~"cargo test"')).to_be(true)
	expect(app:has('~"git status"')).to_be(true)
	expect(app:has('~"main.rs"')).to_be(true)
	-- A call that says more than its line starts opened to it.
	expect(app:has('~"--features beta"')).to_be(true)
	-- Folded by its reader, a call and a group stay folded.
	app:click('role:button "Ran cargo build"')
	expect(app:wait('~"--features beta"', { gone = true, timeout_ms = 3000 })).to_be(true)
	-- (The transcript holds its end as the call folds: still, then clicked.)
	settle(app)
	app:click(EARLIER)
	expect(app:wait('~"cargo test"', { gone = true, timeout_ms = 3000 })).to_be(true)
	expect(app:has('~"git status"')).to_be(true)
	-- Back at Full, calls start closed again.
	says(app, "default")
	app:click('role:button "Ran cargo build"')
	settle(app)
	expect(app:has('~"--features beta"')).to_be(true)
end)

test("Forge density: Summary folds a turn's work into one line, as Compact mode did", function()
	local app = chat()
	says(app, "compact")
	-- Summary is the old switch's own state: what laid a transcript out
	-- compact still does.
	expect(app:state(COMPACT)).to_be(true)
	expect(app:has('role:button "Worked for 12s"')).to_be(true)
	expect(app:has('~"First I\'ll look around the tests."')).to_be(false)
	expect(app:has(EARLIER)).to_be(false)
	expect(app:has('~"It passes now"')).to_be(true)
	-- Opened, the turn's work: what it said, and its group, folded.
	app:click('role:button "Worked for 12s"')
	settle(app)
	expect(app:wait('~"First I\'ll look around the tests."', { timeout_ms = 3000 })).to_be(true)
	expect(app:has(EARLIER)).to_be(true)
	expect(app:has('~"cargo test"')).to_be(false)
	-- And back: the level it was at before Summary is not lost.
	says(app, "default")
	expect(app:state(COMPACT)).to_be(false)
	expect(app:has('role:button "Worked for 12s"')).to_be(false)
end)

-- The account.

test("Forge density: a level heard from the account applies here, and is not written back", function()
	local app = chat()
	for _, key in { "detailed", "in-progress", "compact", "default" } do
		says(app, key)
		expect(app:state(COMPACT)).to_be(key == "compact")
		if key ~= "compact" then
			expect(app:state(REST)).to_be(key)
		end
	end
	-- One this build doesn't know: left as it is.
	says(app, "verbose")
	expect(app:state(COMPACT)).to_be(false)
	expect(app:state(REST)).to_be("default")
	expect(#sets(app)).to_be(0)
end)

test("Forge density: a device whose Compact mode was on gives an account holding none Summary, once", function()
	local app = chat()
	app:set_state(COMPACT, true)
	settle(app)
	-- Nothing before the account has been heard, nor before its replica has.
	expect(#sets(app)).to_be(0)
	step(app, "account_unheard")
	expect(#sets(app)).to_be(0)
	step(app, "account_empty")
	expect(table.concat(sets(app), ",")).to_be("compact")
	-- Heard back as the account's: nothing more is written, nothing moves.
	settle(app)
	expect(table.concat(sets(app), ",")).to_be("compact")
	expect(app:state(COMPACT)).to_be(true)
	-- The state behind the old switch still writes: off is Full.
	app:set_state(COMPACT, false)
	settle(app)
	expect(table.concat(sets(app), ",")).to_be("compact,default")
end)

test("Forge density: a device at the default leaves an account holding none alone", function()
	local app = chat()
	step(app, "account_empty")
	expect(#sets(app)).to_be(0)
end)

-- Settings → Appearance → Transcript.

local PAGE = "#settings-page"
local SELECT = `{PAGE} >> role:button "Tool calls and thinking"`

local function shows(app: any, text: string): boolean
	return app:has(`{PAGE} >> ~"{text}"`)
end

local function appearance(): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 900)
	app:frames(30)
	app:command("settings_stub.sign_in")
	app:command("shell.settings")
	app:frames(20)
	app:click('#settings-nav >> role:tab "Appearance"')
	app:frames(30)
	-- (Below the page's fold: scrolled to first.)
	app:scroll(PAGE, 700)
	app:frames(10)
	return app
end

local function pick(app: any, label: string)
	app:click(SELECT)
	app:frames(10)
	app:click(`role:menuitem "{label}"`)
	settle(app)
end

test("Forge density: Appearance offers the four levels, and a choice is written to the account", function()
	local app = appearance()
	expect(shows(app, "Tool calls and thinking")).to_be(true)
	expect(shows(app, "Tools fold into groups, and the latest one stays open.")).to_be(true)
	app:click(SELECT)
	app:frames(10)
	for _, label in { "Summary", "In progress", "Full", "Expanded" } do
		expect(app:has(`role:menuitem "{label}"`)).to_be(true)
	end
	app:key("Escape")
	app:frames(10)
	-- The account heard (it holds none, and this device's is the default).
	step(app, "account_empty")
	expect(#sets(app)).to_be(0)
	pick(app, "In progress")
	expect(table.concat(sets(app), ",")).to_be("in-progress")
	expect(app:state(REST)).to_be("in-progress")
	expect(shows(app, "Groups stay closed, and a trailing group shows its live or last tool.")).to_be(true)
	pick(app, "Summary")
	expect(table.concat(sets(app), ",")).to_be("in-progress,compact")
	expect(app:state(COMPACT)).to_be(true)
	expect(shows(app, "Each turn's work folds into one summary line.")).to_be(true)
	-- Another device chooses: the row follows, and nothing is written back.
	says(app, "detailed")
	expect(shows(app, "Every group opens, with thinking and tool output expanded.")).to_be(true)
	expect(app:text(SELECT):find("Expanded", 1, true) ~= nil).to_be(true)
	expect(#sets(app)).to_be(2)
end)

test("Forge density: General has no Compact mode switch", function()
	local app = mount("shell_fixture.luau")
	app:resize(1200, 900)
	app:frames(30)
	app:command("settings_stub.sign_in")
	app:command("shell.settings")
	app:frames(20)
	expect(shows(app, "Send messages with")).to_be(true)
	expect(shows(app, "Compact mode")).to_be(false)
end)
