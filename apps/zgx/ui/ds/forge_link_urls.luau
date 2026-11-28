-- Forge (link-previews): which parts of a draft are bare addresses that show
-- as chips (ds/forge_link_chips), and the editor's atoms for them. The GPUI
-- app's composer/link_chips.rs (`url_spans` and what it's built from), with
-- no `ui` in it, so tests read it (tests/forge_link_urls.test.luau).
--
--   urls.spans(raw, a?, b?)        each finished bare `http(s)://` address
--                                  outside code and Markdown link syntax:
--                                  `{ from, to }` in bytes from 0, half
--                                  open. `a` to `b` is the selection (bytes
--                                  from 0): on a line it touches, an address
--                                  at the line's end is left alone, so one
--                                  being typed isn't a chip under the caret
--   urls.chips(raw, a?, b?, taken?) those with their address, less any
--                                  over a range of `taken`
--   urls.atoms(raw, chips, look)   the editor's atoms for them (below)
--   urls.same(a, b)                whether two lists of atoms are one
--   urls.orphans(change)           after an edit took half a chip: the
--                                  other half's characters and what they
--                                  say, to take too
--   urls.settle(chips, was, now)   a caret between a chip's halves: where
--                                  it goes instead
--
-- A chip is two atoms. zgx at the pinned revision draws an atom's picture
-- again for every character of its text after the first, over what follows
-- (zgx-asks/atom-picture-over-text), so the picture is on an atom over the
-- address's first character (its head), and the rest of the address is an
-- atom with a picture of nothing, next to no width (its tail; none at all
-- reads as its line's end to a click past the line). `orphans` and `settle`
-- keep the two one thing to the keys.

local M = {}

export type Span = { from: number, to: number }
export type Chip = { from: number, to: number, url: string }
export type Picture = { code: string, w: number, h: number, descent: number }

-- A draft longer than this shows no chips (it isn't read whole at every
-- key).
M.MOST_BYTES = 32 * 1024

-- A picture of nothing, for a chip's tail, and how wide it is (EM).
M.TAIL_WIDTH = 0.02
local NOTHING = [[<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1" width="1" height="1"></svg>]]

-- Whether the character ending just before byte `at` (from 1) of `text` is
-- a letter or a digit. (One outside ASCII counts: a scheme glued to a word.)
local function after_word(text: string, at: number): boolean
	if at <= 1 then
		return false
	end
	local b = string.byte(text, at - 1)
	return b >= 0x80 or (b >= 48 and b <= 57) or (b >= 65 and b <= 90) or (b >= 97 and b <= 122)
end

-- Where the next address's scheme starts in `text` from byte `from` (1),
-- and how long the scheme is.
local function scheme_from(text: string, from: number): (number?, number?)
	local at = from
	while true do
		local found = string.find(text, "http", at, true)
		if not found then
			return nil, nil
		end
		local scheme = if string.sub(text, found, found + 7) == "https://"
			then 8
			elseif string.sub(text, found, found + 6) == "http://" then 7
			else nil
		if scheme and not after_word(text, found) then
			return found, scheme
		end
		at = found + 4
	end
end

-- Whether `code` is white space, as Unicode has it.
local function space(code: number): boolean
	return code == 0x20
		or (code >= 0x09 and code <= 0x0D)
		or code == 0x85
		or code == 0xA0
		or code == 0x1680
		or (code >= 0x2000 and code <= 0x200A)
		or code == 0x2028
		or code == 0x2029
		or code == 0x202F
		or code == 0x205F
		or code == 0x3000
end

local ENDS = { [string.byte("<")] = true, [string.byte(">")] = true, [string.byte('"')] = true, [string.byte("'")] = true, [string.byte("`")] = true }
local TRIMMED = {}
for _, c in { ".", ",", ";", ":", "!", "?", "*", "_", "~", "]" } do
	TRIMMED[string.byte(c)] = true
end

local function count(text: string, byte: number): number
	local n = 0
	for i = 1, #text do
		if string.byte(text, i) == byte then
			n += 1
		end
	end
	return n
end

-- How many bytes of `text` (an address's start) are the address: to white
-- space or a quote, less the punctuation after it that reads as prose (a
-- closing bracket only when it closes nothing).
local function url_len(text: string): number
	local stop = #text
	local at = 1
	while at <= #text do
		local b = string.byte(text, at)
		if b < 0x80 then
			if space(b) or ENDS[b] then
				stop = at - 1
				break
			end
			at += 1
		else
			local ok, code = pcall(utf8.codepoint, text, at)
			if not ok then
				stop = at - 1
				break
			end
			if space(code) then
				stop = at - 1
				break
			end
			at = (utf8.offset(text, 2, at) or #text + 1)
		end
	end
	local url = string.sub(text, 1, stop)
	while #url > 0 do
		local last = string.byte(url, #url)
		local trim = TRIMMED[last] == true
		if last == 41 then
			trim = count(url, 40) < count(url, 41)
		end
		if not trim then
			break
		end
		url = string.sub(url, 1, #url - 1)
	end
	return #url
end

-- The bare addresses of one line: `{ from, to }` in its bytes from 0.
local function bare(line: string): { Span }
	local out: { Span } = {}
	local from = 1
	while true do
		local start, scheme = scheme_from(line, from)
		if not start or not scheme then
			break
		end
		local len = url_len(string.sub(line, start))
		if len <= scheme then
			from = start + scheme
		else
			table.insert(out, { from = start - 1, to = start - 1 + len })
			from = start + len
		end
	end
	return out
end

function M.spans(raw: string, a: number?, b: number?): { Span }
	local spans: { Span } = {}
	if not string.find(raw, "http", 1, true) then
		return spans
	end
	local lo: number?, hi: number? = nil, nil
	if a then
		local other = b or a
		lo, hi = math.min(a, other), math.max(a, other)
	end
	local fenced = false
	-- (Bytes from 0: where this line starts.)
	local line_start = 0
	local n = #raw
	while line_start < n do
		local nl = string.find(raw, "\n", line_start + 1, true)
		local next_start = if nl then nl else n
		local line = string.sub(raw, line_start + 1, if nl then nl - 1 else n)
		line = (string.gsub(line, "\r+$", ""))
		local line_end = line_start + #line
		if string.match(line, "^%s*```") then
			fenced = not fenced
		elseif not fenced then
			local editing = lo ~= nil and hi ~= nil and lo <= line_end and line_start <= hi
			for _, range in bare(line) do
				local before = string.sub(line, 1, range.from)
				local in_code = count(before, 96) % 2 == 1
				local link_syntax = string.sub(before, -2) == "](" or string.sub(before, -1) == "<"
				local finished = not editing or line_start + range.to < line_end
				if not in_code and not link_syntax and finished then
					table.insert(spans, { from = line_start + range.from, to = line_start + range.to })
				end
			end
		end
		line_start = next_start
	end
	return spans
end

function M.chips(raw: string, a: number?, b: number?, taken: { Span }?): { Chip }
	local out: { Chip } = {}
	for _, span in M.spans(raw, a, b) do
		local free = true
		for _, t in taken or {} do
			if t.from < span.to and span.from < t.to then
				free = false
				break
			end
		end
		if free then
			table.insert(out, { from = span.from, to = span.to, url = string.sub(raw, span.from + 1, span.to) })
		end
	end
	return out
end

-- The atoms for `chips` of `raw`: for each whose picture `look` has, its
-- head (`<n>:h`) and its tail (`<n>:t`), in characters; and the chips they
-- are. One with no picture yet stays the address it is.
function M.atoms(raw: string, chips: { Chip }, look: (url: string) -> Picture?): ({ any }, { Chip })
	local atoms: { any } = {}
	local shown: { Chip } = {}
	-- Characters before byte `seen` (from 0) are `chars`.
	local seen, chars = 0, 0
	for i, chip in chips do
		local picture = look(chip.url)
		if picture then
			local between = utf8.len(raw, seen + 1, chip.from)
			local inside = utf8.len(raw, chip.from + 1, chip.to)
			if not between or not inside then
				-- (Not UTF-8: nothing can be counted.)
				return {}, {}
			end
			table.insert(shown, chip)
			local from = chars + between
			local to = from + inside
			seen, chars = chip.to, to
			table.insert(atoms, {
				id = `{i}:h`,
				from = from,
				to = from + 1,
				data = { url = chip.url, part = "head" },
				style = { svg = { code = picture.code, width = picture.w, height = picture.h, descent = picture.descent } },
			})
			table.insert(atoms, {
				id = `{i}:t`,
				from = from + 1,
				to = to,
				data = { url = chip.url, part = "tail" },
				style = { svg = { code = NOTHING, width = M.TAIL_WIDTH, height = picture.h, descent = picture.descent } },
			})
		end
	end
	return atoms, shown
end

local function picture_of(atom: any): string?
	local style = atom.style
	return if style and style.svg then style.svg.code else nil
end

function M.same(a: { any }?, b: { any }?): boolean
	local x, y = a or {}, b or {}
	if #x ~= #y then
		return false
	end
	for i, p in x do
		local q = y[i]
		if p.id ~= q.id or p.from ~= q.from or p.to ~= q.to or picture_of(p) ~= picture_of(q) then
			return false
		end
		local pd, qd = p.data or {}, q.data or {}
		if pd.url ~= qd.url then
			return false
		end
	end
	return true
end

local function partner(id: string): string?
	local n, part = string.match(id, "^(%d+):([ht])$")
	if not n then
		return nil
	end
	return `{n}:{if part == "h" then "t" else "h"}`
end

export type Orphan = { from: number, to: number, text: string }

-- An edit that removed one half of a chip and left the other (Backspace
-- after a chip takes its tail; Delete before one, its head): the half left,
-- as `{ from, to }` in characters with the text it stands on, last first,
-- so each can be taken in turn.
function M.orphans(change: any): { Orphan }
	local out: { Orphan } = {}
	if change.reason ~= "edit" then
		return out
	end
	local here: { [string]: any } = {}
	for _, atom in change.atoms or {} do
		if atom.id then
			here[atom.id] = atom
		end
	end
	local gone: { [string]: boolean } = {}
	for _, atom in change.removed or {} do
		if atom.id then
			gone[atom.id] = true
		end
	end
	for id in gone do
		local other = partner(id)
		local left = if other and not gone[other] then here[other] else nil
		local url = if left and left.data then left.data.url else nil
		if left and type(url) == "string" then
			local head = left.data.part == "head"
			table.insert(out, { from = left.from, to = left.to, text = if head then string.sub(url, 1, 1) else string.sub(url, 2) })
		end
	end
	table.sort(out, function(p: Orphan, q: Orphan): boolean
		return p.from > q.from
	end)
	return out
end

-- A caret at byte `now` (from 0), come from `was`: if it's between a chip's
-- halves, the chip's end it was heading for (its start coming from after
-- it, else its end); nil where it may stay.
function M.settle(chips: { Chip }, was: number?, now: number): number?
	for _, chip in chips do
		if now == chip.from + 1 and chip.to > chip.from + 1 then
			return if was and was > now then chip.from else chip.to
		end
		if chip.from >= now then
			break
		end
	end
	return nil
end

return M
