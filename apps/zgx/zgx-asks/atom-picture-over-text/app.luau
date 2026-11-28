-- An atom's picture over text of several characters (ASK.md).
local CHIP = [[<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 140 20" width="140" height="20"><rect x="0" y="1" width="140" height="18" rx="5" fill="#8884"/><circle cx="10" cy="10" r="5" fill="none" stroke="#d0d0d8" stroke-width="1.5"/></svg>]]
local NOTHING = [[<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1" width="1" height="1"></svg>]]
local WORDS = "see https://example.com/docs/intro now and then"

local function picture(code: string, width: number)
	return { svg = { code = code, width = width, height = 20 / 14, descent = 5 / 14 } }
end

local function area(id: string, atoms: { any }): Node
	return ui.textarea {
		id = id,
		label = id,
		value = ui.state("text:" .. id, WORDS),
		atoms = ui.state("atoms:" .. id, atoms),
		w = 560,
		h = 44,
		text_size = 14,
		line_height = 22,
		wrap = true,
	}
end

return ui.column {
	p = 20,
	gap = 10,
	w_full = true,
	h_full = true,
	-- One atom over the address: its picture is drawn twice.
	area("one", { { id = "chip", from = 4, to = 34, style = picture(CHIP, 10) } }),
	-- Two: the picture over its first character, next to nothing over the rest.
	area("two", {
		{ id = "head", from = 4, to = 5, style = picture(CHIP, 10) },
		{ id = "tail", from = 5, to = 34, style = picture(NOTHING, 0.02) },
	}),
	-- The rest's picture of no width: a click past the line's end lands in the address.
	area("none", {
		{ id = "head", from = 4, to = 5, style = picture(CHIP, 10) },
		{ id = "tail", from = 5, to = 34, style = picture(NOTHING, 0) },
	}),
}
