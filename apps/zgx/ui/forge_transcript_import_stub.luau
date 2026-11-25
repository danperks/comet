-- Forge (transcript-import): Settings → Import's host calls
-- (account/forge_transcript_import, src/forge_transcript_import.rs),
-- answered here as the host and its engine would with no engine and no
-- store read: five made-up stores, counted, imported and cleared in this
-- table alone. ui/forge_transcript_import_fixture.luau requires it; the
-- tests drive it (tests/forge_transcript_import.test.luau).
--
-- What was asked, in order, is `forge_transcript_import_stub_calls`
-- ("scan:<source>:<range>", "import:<source>:<range>", "clear:<source>").
--
-- The stores: Claude Code holds 2, 12, 40, 57 and 131 chats inside the
-- five windows, the newest active three hours ago; Codex one chat in every
-- window; Cursor IDE a store with nothing inside any window; Cursor Glass
-- no store at all (its note says where it was looked for); Cursor CLI five
-- in every window. An import brings in what its window holds and skips
-- what an earlier one already brought; a clear deletes what was imported.
--
--   forge_transcript_import_stub.mode   "ok", or "wait": each call held
--                                       until `…_stub.answer` (or
--                                       `…_stub.drop`: the engine gone)
--   forge_transcript_import_stub.fail   the word, or the engine's words, the
--                                       next call fails with ("" for none)

local import = require("@account/forge_transcript_import")

local M = {}

local calls = ui.state("forge_transcript_import_stub_calls", {} :: { string })
local mode = ui.state("forge_transcript_import_stub.mode", "ok")
local fail = ui.state("forge_transcript_import_stub.fail", "")

local RANGE_AT: { [string]: number } = { hours24 = 1, days7 = 2, days30 = 3, days90 = 4, all = 5 }
-- Each store's chats inside each window (none: no store).
local CHATS: { [string]: { number }? } = {
	["claude-code"] = { 2, 12, 40, 57, 131 },
	["codex"] = { 1, 1, 1, 1, 1 },
	["cursor-ide"] = { 0, 0, 0, 0, 0 },
	["cursor-cli"] = { 5, 5, 5, 5, 5 },
}
M.GLASS_NOTE = "Cursor Glass store not found. Looked in Application Support/Cursor and Cursor Nightly."
-- How many of a store's chats are in Zeron now.
local imported: { [string]: number } = {}

local function count(source: string, range: string): number?
	local held = CHATS[source]
	return if held then held[RANGE_AT[range] or 2] else nil
end

-- A promise already settled, as the host's settle: `:after` at once.
local function settled(value: any, word: string?): any
	local p = {}
	function p.after(_self: any, ok: ((any) -> ())?, bad: ((any) -> ())?)
		if word then
			if bad then
				bad({ message = word })
			end
		elseif ok then
			ok(value)
		end
	end
	return p
end

-- One held until `…_stub.answer`: what it will say, worked out then.
type Held = { answer: () -> any, ok: ((any) -> ())?, bad: ((any) -> ())? }
local held: { Held } = {}
local function waiting(answer: () -> any): any
	local p = {}
	function p.after(_self: any, ok: ((any) -> ())?, bad: ((any) -> ())?)
		table.insert(held, { answer = answer, ok = ok, bad = bad })
	end
	return p
end

local answers: { [string]: (a: any) -> any } = {
	["forge.transcript_import.scan"] = function(a: any): any
		local n = count(a.source, a.range)
		if not n then
			return { found = false, chats = 0, note = M.GLASS_NOTE }
		end
		return { found = true, chats = n, last_at = if n > 0 then os.time() - 3 * 3600 else nil }
	end,
	["forge.transcript_import.import"] = function(a: any): any
		local n = count(a.source, a.range) or 0
		local had = imported[a.source] or 0
		local new = math.max(0, n - had)
		imported[a.source] = had + new
		return { imported = new, skipped = n - new, failed = 0 }
	end,
	["forge.transcript_import.clear"] = function(a: any): any
		local had = imported[a.source] or 0
		imported[a.source] = 0
		return { cleared = had }
	end,
}

local stub = import :: any
stub.call = function(name: string, arg: any?): any
	local a = (arg or {}) :: any
	local short = string.match(name, "([%a_]+)$") or name
	calls:push(if a.range then `{short}:{a.source}:{a.range}` else `{short}:{a.source}`)
	local answer = answers[name]
	if not answer then
		error(`forge_transcript_import_stub: no answer for {name}`)
	end
	local word = fail:peek()
	if word ~= "" then
		fail:set("")
		return settled(nil, word)
	end
	if mode:peek() == "wait" then
		return waiting(function(): any
			return answer(a)
		end)
	end
	return settled(answer(a))
end

ui.command {
	id = "forge_transcript_import_stub.answer",
	title = "Import stub: the calls under way answer",
	run = function()
		local was = held
		held = {}
		for _, h in was do
			if h.ok then
				h.ok(h.answer())
			end
		end
	end,
}
ui.command {
	id = "forge_transcript_import_stub.drop",
	title = "Import stub: the engine goes away under the calls under way",
	run = function()
		local was = held
		held = {}
		for _, h in was do
			if h.bad then
				h.bad({ message = "offline" })
			end
		end
	end,
}

return M
