-- Forge (transcript-import): Settings → Import, the GPUI app's page
-- (crates/ui settings/import.rs). A row for each store other tools keep on
-- this computer (Cursor's IDE, Glass and CLI, Claude Code, Codex), under
-- the provider that ships the tool. Each row picks how far back to read
-- (its window), then Scan counts the store's chats inside it, Import
-- brings them into Zeron, and Clear imported deletes the chats that
-- store's imports made (importing again brings them back).
--
-- Nothing is asked as the page opens: a row says "Not scanned" until its
-- Scan is pressed. A scan reads folders and SQLite stores, which takes
-- seconds, and an import longer: the row says what it's doing, the button
-- pressed spins, and the row's window and other buttons wait for the
-- answer. One request a row at a time; another row's goes on beside it. A
-- window chosen on a row already scanned scans it again, so its count is
-- never another window's.
--
-- The rows are built once and follow the store's state
-- (account/forge_transcript_import `card`): a count arriving changes its
-- row's line alone. This computer's stores only: the page has no device to
-- choose.

local ds = require("@ds")
local locale = require("@ds/locale")
local Status = require("@ds/status")
local import = require("@account/forge_transcript_import")
local Rules = require("@account/forge_transcript_import_rules")
local search = require("@app/screens/settings/search")

local M = {}

M.ID = "import"
M.TITLE = "Import"

local PROVIDER_KEY: { [string]: string } = {
	cursor = "settings.transcript_import.provider.cursor",
	anthropic = "settings.transcript_import.provider.anthropic",
	openai = "settings.transcript_import.provider.openai",
}
local SOURCE_KEY: { [string]: string } = {
	["cursor-ide"] = "settings.transcript_import.source.cursor_ide",
	["cursor-glass"] = "settings.transcript_import.source.cursor_glass",
	["cursor-cli"] = "settings.transcript_import.source.cursor_cli",
	["claude-code"] = "settings.transcript_import.source.claude_code",
	["codex"] = "settings.transcript_import.source.codex",
}
local WINDOW_KEY: { [string]: string } = {
	hours24 = "settings.transcript_import.window.hours24",
	days7 = "settings.transcript_import.window.days7",
	days30 = "settings.transcript_import.window.days30",
	days90 = "settings.transcript_import.window.days90",
	all = "settings.transcript_import.window.all",
}
local STATUS_KEY: { [string]: string } = {
	not_scanned = "settings.transcript_import.status.not_scanned",
	scanning = "settings.transcript_import.status.scanning",
	not_found = "settings.transcript_import.status.not_found",
	chats = "settings.transcript_import.status.chats",
	last = "settings.transcript_import.status.last",
	importing = "settings.transcript_import.status.importing",
	clearing = "settings.transcript_import.status.clearing",
	imported = "settings.transcript_import.status.imported",
	cleared = "settings.transcript_import.status.cleared",
}
-- A Cursor surface's glyph (the three share Cursor's mark, so each says
-- which it is); Claude Code and Codex wear their own marks.
local ICON: { [string]: string } = { ["cursor-ide"] = "monitor", ["cursor-glass"] = "widget", ["cursor-cli"] = "terminal" }
local MARK: { [string]: string } = { ["claude-code"] = "claude", ["codex"] = "openai" }

-- A row's key for the search and its anchor (`#setting-import-<store>`).
local function key_of(source: string): string
	return `import-{source}`
end

do
	local rows = {}
	for _, provider in Rules.PROVIDERS do
		for _, source in Rules.rows(provider) do
			table.insert(rows, {
				key = key_of(source),
				title = ui.t(SOURCE_KEY[source]),
				section = ui.t(PROVIDER_KEY[provider]),
				terms = ui.t("settings.transcript_import.row_terms"),
			})
		end
	end
	search.index(M.ID, ui.t("settings.transcript_import.title"), ui.t("settings.transcript_import.terms"), rows)
end

-- Why a request didn't go, in words: a word from the host said here, or
-- what the engine said of the store it couldn't read.
function M.why(word: string): string
	if word == "offline" then
		return ui.t("settings.engine.offline"):get()
	elseif word == "outdated" then
		return ui.t("settings.engine.outdated"):get()
	elseif word == "" or word == "failed" or word == "invalid" then
		return ui.t("settings.transcript_import.try_later"):get()
	end
	return word
end

-- A row's line, in the locale shown: the rules' parts, a dot between.
-- (Read in a binding: "last active 5 minutes ago" moves on with the clock.)
function M.line(card: Rules.Card): string
	local words = {}
	for _, part in Rules.status(card) do
		local key = STATUS_KEY[part.key]
		local said: string
		if part.key == "last" then
			said = ui.t(key, { ago = locale.ago(Status.since(part.at or 0)) }):get()
		elseif part.result then
			said = ui.t(key, { imported = part.result.imported, skipped = part.result.skipped, failed = part.result.failed }):get()
		else
			said = ui.t(key, { n = part.n or 0 }):get()
		end
		table.insert(words, said)
	end
	return table.concat(words, " · ")
end

-- (In the locale shown: read where they're drawn.)
local function WINDOWS(): { any }
	local out = {}
	for _, range in Rules.RANGES do
		table.insert(out, { value = range, label = ui.t(WINDOW_KEY[range]):get() })
	end
	return out
end

local function source_row(source: string): Node
	local function card(): Rules.Card
		return import.card(source)
	end
	local function name(): string
		return ui.t(SOURCE_KEY[source]):get()
	end
	local function busy(): boolean
		return card().busy ~= nil
	end
	-- A button waits while one of the row's others is being answered (its
	-- own spins instead).
	local function waits(mine: Rules.Busy): () -> boolean
		return function(): boolean
			local b = card().busy
			return b ~= nil and b ~= mine
		end
	end
	local function doing(mine: Rules.Busy): () -> boolean
		return function(): boolean
			return card().busy == mine
		end
	end
	-- The window: the row's own, shown by the select.
	local window = ui.state(`forge_transcript_import_window.{source}`, Rules.DEFAULT_RANGE)
	ui.effect(function()
		local range = card().range
		if window:peek() ~= range then
			window:set(range)
		end
	end)
	local mark = MARK[source]
	return search.anchor(
		key_of(source),
		ds.Settings.Row {
			label = ui.t(SOURCE_KEY[source]),
			description = function(): string
				return M.line(card())
			end,
			-- Where the engine looked for a store that isn't there.
			detail = function(): string?
				return Rules.note(card())
			end,
			icon = ICON[source] :: any,
			lead = if mark then ds.Mark { name = mark, size = 28 } else nil,
			stacked = true,
			control = ui.column {
				w_full = true,
				gap = "$space.2",
				-- What went wrong last time, until the next thing asked.
				ui.show(
					function(): boolean
						return card().error ~= nil
					end,
					ui.text {
						function(): string
							return M.why(card().error or "")
						end,
						class = "forge-import-error",
						live = "polite",
						text_size = "$font.size.sm",
						line_height = "$font.line.sm",
						color = "$zeron.tone.danger.ink",
						wrap = true,
					}
				),
				ui.row {
					w_full = true,
					items = "center",
					gap = "$space.2",
					flex_wrap = true,
					ds.Select {
						value = window,
						name = ui.t("settings.transcript_import.window.name", { source = name }),
						size = "sm",
						w = 156,
						options = WINDOWS,
						disabled = busy,
						on_change = function(range: string)
							import.set_range(source, range)
						end,
					},
					ui.div { grow = 1 },
					ds.Button {
						ui.t("settings.transcript_import.scan"),
						label = ui.t("settings.transcript_import.scan_for", { source = name }),
						tone = "ghost",
						size = "sm",
						busy = doing("scan"),
						disabled = waits("scan"),
						on_click = function()
							import.scan(source)
						end,
					},
					ds.Button {
						ui.t("settings.transcript_import.import"),
						label = ui.t("settings.transcript_import.import_for", { source = name }),
						tone = "secondary",
						size = "sm",
						busy = doing("import"),
						disabled = waits("import"),
						on_click = function()
							import.import(source)
						end,
					},
					ds.Button {
						ui.t("settings.transcript_import.clear"),
						label = ui.t("settings.transcript_import.clear_for", { source = name }),
						tone = "ghost",
						size = "sm",
						busy = doing("clear"),
						disabled = waits("clear"),
						on_click = function()
							import.clear(source)
						end,
					},
				},
			},
		}
	)
end

function M.view(): Node
	local page: { [any]: any } = {
		title = ui.t("settings.transcript_import.page_title"),
		description = ui.t("settings.transcript_import.description"),
	}
	for _, provider in Rules.PROVIDERS do
		local rows = {}
		for _, source in Rules.rows(provider) do
			table.insert(rows, source_row(source))
		end
		table.insert(page, ds.Settings.Section { title = ui.t(PROVIDER_KEY[provider]), ds.Settings.Group(rows :: any) })
	end
	return ds.Settings.Page(page :: any)
end

return M
