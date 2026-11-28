-- Forge (transcript-import): the chats this machine's other tools kept
-- (Cursor's IDE, Glass and CLI, Claude Code, Codex), counted and brought
-- into Zeron by this device's engine (src/forge_transcript_import.rs).
-- Settings → Import shows a row a store
-- (screens/settings/forge_transcript_import.luau); the rules are
-- account/forge_transcript_import_rules. The host's calls go through
-- `M.call`, so a fixture can answer as the host would
-- (ui/forge_transcript_import_stub.luau).
--
--   import.card(source)        the store's row, followed: { range, preview?,
--                              result?, cleared?, busy?, error? } (the
--                              rules' `Card`)
--   import.scan(source)        counts the store's chats inside its window
--   import.import(source)      brings them into this workspace
--   import.clear(source)       deletes the chats that store's imports made
--   import.set_range(source, range)   another window; a row already scanned
--                              is scanned again
--
-- One request a row at a time: `scan`, `import` and `clear` answer false,
-- asking nothing, while that row waits on one (another row's goes on
-- beside it). A failure is the row's `error`: a word of the host's
-- (offline, outdated, invalid, failed) or the engine's own words.
--
-- This machine's stores only: no call names a device.

local Rules = require("@account/forge_transcript_import_rules")

local M = {}

M.Rules = Rules

function M.call(name: string, arg: any?): any
	return ui.call(name, arg)
end

-- The rows that have been touched, by store. (Kept while the app runs: a
-- count scanned before another page was opened is there on the way back.)
local cards = ui.state("forge_transcript_import_cards", {} :: { [string]: Rules.Card })

local function now(source: string): Rules.Card
	return cards:peek()[source] or Rules.new()
end

local function put(source: string, card: Rules.Card)
	cards:set_key({ source }, card)
end

function M.card(source: string): Rules.Card
	return cards:get()[source] or Rules.new()
end

-- Why a call failed, as the host's word or the engine's own.
local function word(err: any): string
	local said = if type(err) == "table" or type(err) == "userdata" then err.message else err
	return if type(said) == "string" and said ~= "" then said else "failed"
end

-- The row marked as waiting and `name` asked; its answer, or why not,
-- folded back into the row as it is by then.
local function run(source: string, busy: Rules.Busy, name: string, arg: any): boolean
	local started = Rules.begin(now(source), busy)
	if not started then
		return false
	end
	put(source, started)
	M.call(name, arg):after(function(reply: any)
		put(source, Rules.settle(now(source), busy, reply))
	end, function(err: any)
		put(source, Rules.fail(now(source), word(err)))
	end)
	return true
end

function M.scan(source: string): boolean
	return run(source, "scan", "forge.transcript_import.scan", Rules.request(source, now(source).range))
end

function M.import(source: string): boolean
	return run(source, "import", "forge.transcript_import.import", Rules.request(source, now(source).range))
end

function M.clear(source: string): boolean
	return run(source, "clear", "forge.transcript_import.clear", Rules.clear_request(source))
end

function M.set_range(source: string, range: string)
	local next, rescan = Rules.with_range(now(source), range)
	put(source, next)
	if rescan then
		M.scan(source)
	end
end

return M
