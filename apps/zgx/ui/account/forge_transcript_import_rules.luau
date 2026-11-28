-- Forge (transcript-import): the rules of Settings → Import, as the old
-- desktop held them (crates/ui settings/import.rs): which stores there are
-- and which provider's section each is listed under, the windows a store
-- can be read back through, what a row sends, how a row moves from one
-- request to its answer, and what its line says. Rules only: no host and
-- no state behind them (account/forge_transcript_import gives them out,
-- the tests read them directly).

local M = {}

-- What a scan found: whether the tool keeps a store on this machine, how
-- many chats are inside the window, when the newest was last active
-- (`os.time()` seconds), and where the engine looked.
export type Preview = { found: boolean, chats: number, last_at: number?, note: string? }
export type Result = { imported: number, skipped: number, failed: number }
export type Busy = "scan" | "import" | "clear"
-- One store's row: its window, what it last heard, and what it's waiting on.
export type Card = {
	range: string,
	preview: Preview?,
	result: Result?,
	cleared: number?,
	busy: Busy?,
	error: string?,
}
-- A piece of a row's line: its message's key (under
-- `settings.transcript_import.status.`), and what it counts.
export type Part = { key: string, n: number?, at: number?, result: Result? }

-- The stores, as the engine names them and in its order (`ImportSource::ALL`:
-- larger stores first). src/forge_transcript_import.rs sends these words,
-- and a test of its own holds the two lists together.
M.SOURCES = { "claude-code", "codex", "cursor-ide", "cursor-glass", "cursor-cli" }

-- The windows, shortest first (`ImportRange::ALL`), and the one a row
-- starts on (`ImportRange::DEFAULT`).
M.RANGES = { "hours24", "days7", "days30", "days90", "all" }
M.DEFAULT_RANGE = "days7"

-- The sections, in the page's order: Cursor first (it has three of the five
-- rows), then the rest by name. Grouping is how the page reads and nothing
-- more: every row keeps its own window and its own three actions.
M.PROVIDERS = { "cursor", "anthropic", "openai" }

local PROVIDER_OF: { [string]: string } = {
	["cursor-ide"] = "cursor",
	["cursor-glass"] = "cursor",
	["cursor-cli"] = "cursor",
	["claude-code"] = "anthropic",
	["codex"] = "openai",
}

-- The provider that ships a store's tool (none: not a store there is).
function M.provider_of(source: string): string?
	return PROVIDER_OF[source]
end

-- A provider's rows, in the stores' own order.
function M.rows(provider: string): { string }
	local out = {}
	for _, source in M.SOURCES do
		if PROVIDER_OF[source] == provider then
			table.insert(out, source)
		end
	end
	return out
end

-- A store's or a window's word as a message key's last part ("cursor-ide"
-- is `cursor_ide`).
function M.key_of(word: string): string
	return (string.gsub(word, "-", "_"))
end

-- What a scan and an import send (the engine's `{ source, range }`), and
-- what a clear does.
function M.request(source: string, range: string): { source: string, range: string }
	return { source = source, range = range }
end
function M.clear_request(source: string): { source: string }
	return { source = source }
end

-- A row nothing has been asked of yet.
function M.new(): Card
	return { range = M.DEFAULT_RANGE }
end

-- The row as a request leaves, or nil while one is already out (one at a
-- time a row: a second press asks nothing). What went wrong last time is
-- forgotten; an import or a clear also forgets the last one's counts, a
-- scan keeps them beside the new count.
function M.begin(card: Card, busy: Busy): Card?
	if card.busy then
		return nil
	end
	local next = table.clone(card)
	next.busy = busy
	next.error = nil
	if busy ~= "scan" then
		next.result = nil
		next.cleared = nil
	end
	return next
end

-- The row as its answer lands.
function M.settle(card: Card, busy: Busy, reply: any): Card
	local next = table.clone(card)
	next.busy = nil
	if busy == "scan" then
		next.preview = reply
	elseif busy == "import" then
		next.result = reply
	else
		next.cleared = reply.cleared
	end
	return next
end

-- The row as its request fails: what it showed stays, with why.
function M.fail(card: Card, word: string): Card
	local next = table.clone(card)
	next.busy = nil
	next.error = word
	return next
end

-- The row on another window, and whether to scan it again: a row already
-- scanned is, so its count never describes a window that was moved away
-- from. (Not while it's waiting on something: the page holds the window
-- still until it answers.)
function M.with_range(card: Card, range: string): (Card, boolean)
	if card.busy or not table.find(M.RANGES, range) or card.range == range then
		return card, false
	end
	local next = table.clone(card)
	next.range = range
	return next, card.preview ~= nil
end

-- What a row's line says, left to right: how the store stands (not looked
-- at yet, being looked at, not there, or how many chats and when the last
-- was), what it's doing, then the last import's and the last clear's
-- counts.
function M.status(card: Card): { Part }
	local parts: { Part } = {}
	local preview = card.preview
	if card.busy == "scan" then
		table.insert(parts, { key = "scanning" })
	elseif not preview then
		table.insert(parts, { key = "not_scanned" })
	elseif not preview.found then
		table.insert(parts, { key = "not_found" })
	else
		table.insert(parts, { key = "chats", n = preview.chats })
		if preview.last_at then
			table.insert(parts, { key = "last", at = preview.last_at })
		end
	end
	if card.busy == "import" then
		table.insert(parts, { key = "importing" })
	elseif card.busy == "clear" then
		table.insert(parts, { key = "clearing" })
	end
	if card.result then
		table.insert(parts, { key = "imported", result = card.result })
	end
	if card.cleared then
		table.insert(parts, { key = "cleared", n = card.cleared })
	end
	return parts
end

-- Where the engine looked, said under a row whose store isn't there (and
-- not while it's being looked for again).
function M.note(card: Card): string?
	local preview = card.preview
	if preview and not preview.found and card.busy ~= "scan" then
		return preview.note
	end
	return nil
end

return M
