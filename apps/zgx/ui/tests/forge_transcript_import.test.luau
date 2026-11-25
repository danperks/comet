-- Forge (transcript-import): Settings → Import
-- (screens/settings/forge_transcript_import.luau, the GPUI app's crates/ui
-- settings/import.rs). The rules on their own
-- (account/forge_transcript_import_rules: the old page's unit tests), then
-- the page on the shell in ui/forge_transcript_import_fixture.luau, the
-- host's calls answered by ui/forge_transcript_import_stub.luau: five made-
-- up stores. No engine is asked and nothing on this computer is read,
-- imported or cleared.

local Rules = require("@account/forge_transcript_import_rules")

local PAGE = "#settings-page"
local NAV = "#settings-nav"
local CALLS = "forge_transcript_import_stub_calls"

-- The rules ───────────────────────────────────────────────────────────────

-- crates/ui's `every_source_lands_in_exactly_one_provider_section`.
test("Import rules: every source lands in exactly one provider section", function()
	local seen: { string } = {}
	for _, provider in Rules.PROVIDERS do
		for _, source in Rules.rows(provider) do
			expect(`{source}: {Rules.provider_of(source)}`).to_be(`{source}: {provider}`)
			expect(table.find(seen, source)).to_be(nil)
			table.insert(seen, source)
		end
	end
	expect(#seen).to_be(#Rules.SOURCES)
	expect(#seen).to_be(5)
	expect(Rules.provider_of("cursor-cloud")).to_be(nil)
end)

-- crates/ui's `sections_are_ordered_cursor_first_then_alphabetically`.
test("Import rules: sections are Cursor first, then the rest by name", function()
	expect(Rules.PROVIDERS).to_equal({ "cursor", "anthropic", "openai" })
	local rest = { table.unpack(Rules.PROVIDERS, 2) }
	local sorted = table.clone(rest)
	table.sort(sorted)
	expect(rest).to_equal(sorted)
	expect(Rules.rows("cursor")).to_equal({ "cursor-ide", "cursor-glass", "cursor-cli" })
	expect(Rules.rows("anthropic")).to_equal({ "claude-code" })
	expect(Rules.rows("openai")).to_equal({ "codex" })
end)

-- crates/ui's `window_options_cover_every_range`.
test("Import rules: there is a window for every range, seven days by default", function()
	expect(Rules.RANGES).to_equal({ "hours24", "days7", "days30", "days90", "all" })
	expect(table.find(Rules.RANGES, Rules.DEFAULT_RANGE)).to_be(2)
	expect(Rules.new().range).to_be("days7")
	expect(Rules.key_of("cursor-ide")).to_be("cursor_ide")
end)

-- crates/ui's `requests_use_the_engine_wire_shape` (the host's half is
-- src/forge_transcript_import.rs's test of the same name).
test("Import rules: requests use the engine wire shape", function()
	expect(Rules.request("cursor-glass", "days30")).to_equal({ source = "cursor-glass", range = "days30" })
	expect(Rules.clear_request("codex")).to_equal({ source = "codex" })
end)

test("Import rules: a row asks one thing at a time, and a new window scans a scanned row again", function()
	local card = Rules.new()
	local scanning = Rules.begin(card, "scan") :: Rules.Card
	expect(scanning.busy).to_be("scan")
	-- Waiting on one: nothing more is asked, and its window holds still.
	expect(Rules.begin(scanning, "import")).to_be(nil)
	local held, rescan = Rules.with_range(scanning, "all")
	expect(held.range).to_be("days7")
	expect(rescan).to_be(false)

	local scanned = Rules.settle(scanning, "scan", { found = true, chats = 12, last_at = 100 })
	expect(scanned.busy).to_be(nil)
	expect((scanned.preview :: any).chats).to_be(12)
	-- Never scanned: another window asks nothing. Scanned: it's scanned again.
	local moved, again = Rules.with_range(card, "days30")
	expect(moved.range).to_be("days30")
	expect(again).to_be(false)
	moved, again = Rules.with_range(scanned, "days30")
	expect(moved.range).to_be("days30")
	expect(again).to_be(true)
	-- (The same window, or one there isn't: nothing.)
	moved, again = Rules.with_range(scanned, "days7")
	expect(again).to_be(false)
	moved, again = Rules.with_range(scanned, "forever")
	expect(moved.range).to_be("days7")
	expect(again).to_be(false)

	-- An import forgets the last import's and clear's counts as it leaves;
	-- a scan keeps them, and either forgets what last went wrong.
	local imported = Rules.settle(Rules.begin(scanned, "import") :: Rules.Card, "import", { imported = 12, skipped = 0, failed = 0 })
	expect((imported.result :: any).imported).to_be(12)
	local failed = Rules.fail(Rules.begin(imported, "scan") :: Rules.Card, "offline")
	expect(failed.error).to_be("offline")
	expect((failed.result :: any).imported).to_be(12)
	expect((failed.preview :: any).chats).to_be(12)
	local clearing = Rules.begin(failed, "clear") :: Rules.Card
	expect(clearing.error).to_be(nil)
	expect(clearing.result).to_be(nil)
	local cleared = Rules.settle(clearing, "clear", { cleared = 12 })
	expect(cleared.cleared).to_be(12)
	expect(Rules.begin(cleared, "import") :: any).never.to_be(nil)
	expect((Rules.begin(cleared, "import") :: Rules.Card).cleared).to_be(nil)
end)

test("Import rules: a row's line says how the store stands, what it's doing and what was done", function()
	local function keys(card: Rules.Card): string
		local out = {}
		for _, part in Rules.status(card) do
			table.insert(out, part.key)
		end
		return table.concat(out, " ")
	end
	expect(keys(Rules.new())).to_be("not_scanned")
	expect(keys({ range = "days7", busy = "scan" })).to_be("scanning")
	expect(keys({ range = "days7", preview = { found = false, chats = 0, note = "looked here" } })).to_be("not_found")
	expect(keys({ range = "days7", preview = { found = true, chats = 0 } })).to_be("chats")
	expect(keys({ range = "days7", preview = { found = true, chats = 3, last_at = 100 } })).to_be("chats last")
	-- Scanned again: the count on show is another window's, so it isn't said.
	expect(keys({ range = "days30", busy = "scan", preview = { found = true, chats = 3, last_at = 100 } })).to_be("scanning")
	expect(keys({ range = "days7", busy = "import" })).to_be("not_scanned importing")
	expect(keys({ range = "days7", busy = "clear", preview = { found = true, chats = 3 } })).to_be("chats clearing")
	expect(keys({
		range = "days7",
		preview = { found = true, chats = 3, last_at = 100 },
		result = { imported = 3, skipped = 0, failed = 0 },
		cleared = 3,
	})).to_be("chats last imported cleared")
	-- Where the engine looked, only for a store that isn't there.
	expect(Rules.note({ range = "days7", preview = { found = false, chats = 0, note = "looked here" } })).to_be("looked here")
	expect(Rules.note({ range = "days7", preview = { found = true, chats = 3, note = "how the window counts" } })).to_be(nil)
	expect(Rules.note({ range = "days7", busy = "scan", preview = { found = false, chats = 0, note = "looked here" } })).to_be(nil)
	expect(Rules.note(Rules.new())).to_be(nil)
end)

-- The page ────────────────────────────────────────────────────────────────

local function open(set: { [string]: any }?): any
	local app = mount("forge_transcript_import_fixture.luau")
	app:resize(1200, 980)
	app:frames(30)
	app:command("settings_stub.sign_in")
	for name, value in set or {} do
		app:set_state(name, value)
	end
	app:command("shell.settings")
	app:frames(20)
	app:click(`{NAV} >> role:tab "Import"`)
	app:frames(30)
	return app
end

-- A store's row.
local function row(source: string): string
	return `#setting-import-{source}`
end

-- Whether some text under `scope` holds `text` (a tree cuts a long line
-- short; this reads it whole).
local function shows(app: any, scope: string, text: string): boolean
	return app:has(`{scope} >> ~"{text}"`)
end

local function calls(app: any): { string }
	return (app:state(CALLS) :: any) or {}
end

local function press(app: any, label: string)
	app:click(`{PAGE} >> role:button "{label}"`)
	app:frames(30)
end

local function button(app: any, label: string): string
	return app:tree(`{PAGE} >> role:button "{label}"`)
end

local function disabled(app: any, label: string): boolean
	return string.find(button(app, label), "disabled", 1, true) ~= nil
end

-- A row's window chosen from its select.
local function choose_window(app: any, name: string, window: string)
	local select = `Import window for {name}`
	app:click(`{PAGE} >> role:button "{select}"`)
	app:frames(20)
	app:click(`role:menu "{select}" >> role:menuitem "{window}"`)
	app:frames(30)
end

test("Import: five stores, each under its provider, and nothing asked as the page opens", function()
	local app = open()
	expect(app:has(`{PAGE} >> role:heading "Import chats"`)).to_be(true)
	expect(shows(app, PAGE, "Brings in the chats other tools keep on this computer.")).to_be(true)
	-- The sections in order, each store once and under its own.
	local tree = app:tree(PAGE)
	local at = 0
	for _, name in { "Cursor", "Cursor IDE", "Cursor Glass", "Cursor CLI", "Anthropic", "Claude Code", "OpenAI", "Codex" } do
		local found = string.find(tree, `"{name}"`, at + 1, true)
		expect(`{name}: {found ~= nil}`).to_be(`{name}: true`)
		at = found or at
	end
	for _, group in { { "Cursor", "cursor-ide", "cursor-glass", "cursor-cli" }, { "Anthropic", "claude-code" }, { "OpenAI", "codex" } } do
		for i = 2, #group do
			expect(app:has(`{PAGE} >> role:group "{group[1]}" >> {row(group[i])}`)).to_be(true)
		end
	end
	for _, source in Rules.SOURCES do
		expect(shows(app, row(source), "Not scanned")).to_be(true)
		expect(shows(app, row(source), "Last 7 days")).to_be(true)
	end
	-- Three actions a row, by the store's name.
	for _, name in { "Cursor IDE", "Cursor Glass", "Cursor CLI", "Claude Code", "Codex" } do
		expect(app:has(`{PAGE} >> role:button "Scan {name}"`)).to_be(true)
		expect(app:has(`{PAGE} >> role:button "Import {name}"`)).to_be(true)
		expect(app:has(`{PAGE} >> role:button "Clear imported {name} chats"`)).to_be(true)
	end
	-- Opening the page reads no store.
	expect(calls(app)).to_equal({})
	expect(app:error()).to_be_nil()
end)

test("Import: Scan counts a store's chats inside its window, and says so while it's looked at", function()
	local app = open({ ["forge_transcript_import_stub.mode"] = "wait" })
	press(app, "Scan Claude Code")
	expect(calls(app)).to_equal({ "scan:claude-code:days7" })
	-- Under way: the row says so, and its window and other buttons wait.
	expect(shows(app, row("claude-code"), "Scanning…")).to_be(true)
	expect(disabled(app, "Import Claude Code")).to_be(true)
	expect(disabled(app, "Clear imported Claude Code chats")).to_be(true)
	expect(disabled(app, "Import window for Claude Code")).to_be(true)
	-- Pressed again, nothing more is asked.
	press(app, "Scan Claude Code")
	press(app, "Import Claude Code")
	expect(calls(app)).to_equal({ "scan:claude-code:days7" })
	-- Another row's goes on beside it.
	expect(disabled(app, "Scan Codex")).to_be(false)
	press(app, "Scan Codex")
	expect(calls(app)).to_equal({ "scan:claude-code:days7", "scan:codex:days7" })
	expect(shows(app, row("codex"), "Scanning…")).to_be(true)
	expect(shows(app, row("cursor-cli"), "Not scanned")).to_be(true)

	app:command("forge_transcript_import_stub.answer")
	app:frames(30)
	expect(shows(app, row("claude-code"), "12 chats · last active 3 hours ago")).to_be(true)
	-- (One is "1 chat".)
	expect(shows(app, row("codex"), "1 chat · last active 3 hours ago")).to_be(true)
	expect(disabled(app, "Import Claude Code")).to_be(false)
	expect(disabled(app, "Import window for Claude Code")).to_be(false)
	expect(app:error()).to_be_nil()
end)

test("Import: a store that isn't there says so, and where it was looked for", function()
	local app = open()
	press(app, "Scan Cursor Glass")
	expect(shows(app, row("cursor-glass"), "Not found")).to_be(true)
	expect(shows(app, row("cursor-glass"), "Cursor Glass store not found. Looked in Application Support/Cursor")).to_be(true)
	-- A store with nothing inside the window: none, and no "last active".
	press(app, "Scan Cursor IDE")
	expect(shows(app, row("cursor-ide"), "0 chats")).to_be(true)
	expect(shows(app, row("cursor-ide"), "last active")).to_be(false)
	expect(shows(app, row("cursor-ide"), "Looked in")).to_be(false)
end)

test("Import: another window scans a scanned row again, and only that", function()
	local app = open()
	-- Not scanned yet: the window is only chosen.
	choose_window(app, "Claude Code", "Last 30 days")
	expect(calls(app)).to_equal({})
	expect(shows(app, row("claude-code"), "Last 30 days")).to_be(true)
	expect(shows(app, row("claude-code"), "Not scanned")).to_be(true)
	press(app, "Scan Claude Code")
	expect(calls(app)).to_equal({ "scan:claude-code:days30" })
	expect(shows(app, row("claude-code"), "40 chats")).to_be(true)
	-- Scanned: its count follows the window.
	choose_window(app, "Claude Code", "All time")
	expect(calls(app)).to_equal({ "scan:claude-code:days30", "scan:claude-code:all" })
	expect(shows(app, row("claude-code"), "131 chats")).to_be(true)
	-- Each row keeps its own window.
	expect(shows(app, row("codex"), "Last 7 days")).to_be(true)
	press(app, "Scan Codex")
	expect(calls(app)[3]).to_be("scan:codex:days7")
end)

test("Import: Import brings a window's chats in, and again skips what's there", function()
	local app = open({ ["forge_transcript_import_stub.mode"] = "wait" })
	press(app, "Import Claude Code")
	expect(calls(app)).to_equal({ "import:claude-code:days7" })
	expect(shows(app, row("claude-code"), "Not scanned · Importing…")).to_be(true)
	expect(disabled(app, "Scan Claude Code")).to_be(true)
	expect(disabled(app, "Clear imported Claude Code chats")).to_be(true)
	app:command("forge_transcript_import_stub.answer")
	app:frames(30)
	expect(shows(app, row("claude-code"), "Not scanned · imported 12 · skipped 0 · failed 0")).to_be(true)
	expect(disabled(app, "Scan Claude Code")).to_be(false)

	app:set_state("forge_transcript_import_stub.mode", "ok")
	-- A wider window: what's already here is skipped.
	choose_window(app, "Claude Code", "Last 30 days")
	press(app, "Import Claude Code")
	expect(calls(app)[2]).to_be("import:claude-code:days30")
	expect(shows(app, row("claude-code"), "imported 28 · skipped 12 · failed 0")).to_be(true)
	-- A scan after keeps the import's counts beside the store's.
	press(app, "Scan Claude Code")
	expect(shows(app, row("claude-code"), "40 chats · last active 3 hours ago · imported 28 · skipped 12 · failed 0")).to_be(true)
end)

test("Import: Clear imported deletes what that store's imports made", function()
	local app = open()
	press(app, "Import Cursor CLI")
	expect(shows(app, row("cursor-cli"), "imported 5 · skipped 0 · failed 0")).to_be(true)
	app:set_state("forge_transcript_import_stub.mode", "wait")
	press(app, "Clear imported Cursor CLI chats")
	-- (A clear names its store alone: no window.)
	expect(calls(app)).to_equal({ "import:cursor-cli:days7", "clear:cursor-cli" })
	-- The last import's counts are gone as it leaves.
	expect(shows(app, row("cursor-cli"), "Not scanned · Clearing…")).to_be(true)
	expect(shows(app, row("cursor-cli"), "imported 5")).to_be(false)
	expect(disabled(app, "Import Cursor CLI")).to_be(true)
	app:command("forge_transcript_import_stub.answer")
	app:frames(30)
	expect(shows(app, row("cursor-cli"), "Not scanned · cleared 5")).to_be(true)
	-- Importing again brings them back, and forgets the clear's count.
	app:set_state("forge_transcript_import_stub.mode", "ok")
	press(app, "Import Cursor CLI")
	expect(shows(app, row("cursor-cli"), "imported 5 · skipped 0 · failed 0")).to_be(true)
	expect(shows(app, row("cursor-cli"), "cleared")).to_be(false)
end)

test("Import: what goes wrong is said on its row, until the next thing asked", function()
	local app = open()
	-- No engine.
	app:set_state("forge_transcript_import_stub.fail", "offline")
	press(app, "Scan Codex")
	expect(shows(app, row("codex"), "Zeron isn't running on this computer.")).to_be(true)
	expect(shows(app, row("codex"), "Not scanned")).to_be(true)
	expect(shows(app, row("claude-code"), "Zeron isn't running")).to_be(false)
	expect(disabled(app, "Import Codex")).to_be(false)
	-- An engine without the importers.
	app:set_state("forge_transcript_import_stub.fail", "outdated")
	press(app, "Import Codex")
	expect(shows(app, row("codex"), "Update Zeron on this computer to change this.")).to_be(true)
	expect(shows(app, row("codex"), "Zeron isn't running")).to_be(false)
	-- A store it couldn't read: the engine's own words.
	app:set_state("forge_transcript_import_stub.fail", "read /Users/ada/.codex/sessions: Permission denied")
	press(app, "Scan Codex")
	expect(shows(app, row("codex"), "read /Users/ada/.codex/sessions: Permission denied")).to_be(true)
	-- A template in preview is refused an import, in the host's words.
	app:set_state("forge_transcript_import_stub.fail", "Sleek is a preview. Keep it first, or go back to Zeron v3.")
	press(app, "Clear imported Codex chats")
	expect(shows(app, row("codex"), "Sleek is a preview. Keep it first")).to_be(true)
	expect(shows(app, row("codex"), "cleared")).to_be(false)
	-- The next thing asked clears it.
	press(app, "Scan Codex")
	expect(shows(app, row("codex"), "is a preview")).to_be(false)
	expect(shows(app, row("codex"), "1 chat")).to_be(true)

	-- The engine gone while a row waits: the row comes back, saying so.
	app:set_state("forge_transcript_import_stub.mode", "wait")
	press(app, "Import Claude Code")
	expect(shows(app, row("claude-code"), "Importing…")).to_be(true)
	app:command("forge_transcript_import_stub.drop")
	app:frames(30)
	expect(shows(app, row("claude-code"), "Importing…")).to_be(false)
	expect(shows(app, row("claude-code"), "Zeron isn't running on this computer.")).to_be(true)
	expect(disabled(app, "Scan Claude Code")).to_be(false)
	expect(app:error()).to_be_nil()
end)

test("Import: a row keeps what it heard while another page is open", function()
	local app = open()
	press(app, "Scan Claude Code")
	choose_window(app, "Codex", "Last 90 days")
	app:click(`{NAV} >> role:tab "Archived"`)
	app:frames(30)
	app:click(`{NAV} >> role:tab "Import"`)
	app:frames(30)
	expect(shows(app, row("claude-code"), "12 chats")).to_be(true)
	expect(shows(app, row("codex"), "Last 90 days")).to_be(true)
	-- Coming back asks nothing.
	expect(calls(app)).to_equal({ "scan:claude-code:days7" })
end)

test("Import: the page is named, and its rows said, in the language shown", function()
	local app = open()
	press(app, "Scan Claude Code")
	app:set_state("settings_language", "zh-Hans")
	app:frames(30)
	expect(app:has(`{NAV} >> role:tab "导入"`)).to_be(true)
	expect(app:has(`{PAGE} >> role:heading "导入对话"`)).to_be(true)
	expect(shows(app, row("claude-code"), "12 个对话")).to_be(true)
	expect(shows(app, row("codex"), "未扫描")).to_be(true)
	expect(shows(app, row("codex"), "过去 7 天")).to_be(true)
	expect(app:has(`{PAGE} >> role:button "扫描 Codex"`)).to_be(true)
end)
