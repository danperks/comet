-- Forge (link-previews): a bare address in the composer's draft shown as a
-- chip (a globe, then the page's title, or the address made short), the
-- full address under the pointer. The GPUI app's composer/link_chips.rs.
-- The draft's text is the address still: the chip is the editor's atoms
-- over it (ds/forge_link_urls says which parts and why each chip is two),
-- drawn by the host (a picture: zgx's text has no inline chips of its own).
--
-- The app says whether chips show and what each looks like, once (`bind`,
-- from screens/settings/forge_link_previews); unbound (a plugin's VM, a
-- bare fixture) or off, a composer is as upstream's: no atoms, nothing
-- read at a key.
--
--   local links = LinkChips.use { field = field, value = draft }
--   ui.textarea { atoms = links.atoms, on_atoms = links.on_atoms,
--       on_atom_hover = links.on_atom_hover, on_atom_press = links.on_atom_press,
--       on_caret = links.on_caret, … }
--   links.cover()    -- beside the textarea, in a box they share an origin with

local Urls = require("@self/forge_link_urls")
local DraftText = require("@self/draft_text")
local Tooltip = require("@self/tooltip")

local M = {}

export type Binding = {
	-- Whether chips show (followed).
	enabled: () -> boolean,
	-- An address's chip drawn, nil until it is (followed).
	picture: (url: string) -> Urls.Picture?,
}

local bound: Binding? = nil

function M.bind(binding: Binding)
	bound = binding
end

local function on(): boolean
	local b = bound
	return b ~= nil and b.enabled()
end

export type Use = { field: any, value: State<string> }

function M.use(opts: Use)
	local field, value = opts.field, opts.value
	local atoms = ui.use_state({} :: { any })
	-- The selection as last told (bytes from 0), nil until the caret
	-- first moves.
	local caret = ui.use_state(nil :: { number }?)
	-- The chips showing, as last worked out.
	local shown: { Urls.Chip } = {}
	-- Where the caret last was.
	local last: number? = nil
	-- The chip under the pointer: its address and its box in the draft's.
	local hover = ui.use_state(nil :: { url: string, x: number, y: number, w: number, h: number, to: number }?)
	local over_cover = false

	-- Nothing under the pointer any more (its cover goes, unheard from).
	local function unhover()
		over_cover = false
		if hover:peek() then
			hover:set(nil)
		end
	end

	local function clear()
		shown = {}
		if #atoms:peek() > 0 then
			atoms:set({})
		end
		unhover()
	end

	ui.effect(function()
		local binding = bound
		if not binding or not binding.enabled() then
			clear()
			return
		end
		DraftText.track(value)
		if DraftText.size(value) > Urls.MOST_BYTES or not DraftText.holds(value, "http") then
			clear()
			return
		end
		local raw = value:get()
		-- (Followed, for a caret that moves with no edit; read from the
		-- field, which has moved it by now where an edit did.)
		caret:get()
		local el = field:peek()
		local anchor: number?, focus: number? = nil, nil
		if el then
			anchor, focus = el:selection_bytes()
		end
		local chips = Urls.chips(raw, anchor, focus)
		local next, showing = Urls.atoms(raw, chips, binding.picture)
		shown = showing
		if not Urls.same(atoms:peek(), next) then
			atoms:set(next)
		end
		-- (What was under the pointer may have moved: told again where it
		-- is, if it's there still.)
		unhover()
	end)

	-- The chip still where `shown` has it (the draft may have moved on
	-- since).
	local function stands(chip: Urls.Chip): boolean
		return DraftText.sub(value, chip.from + 1, chip.to) == chip.url
	end

	local function on_caret(_line: number, _column: number, anchor: number, focus: number)
		if not on() then
			return
		end
		local was = last
		last = focus
		local to = Urls.settle(shown, was, focus)
		if to then
			for _, chip in shown do
				if chip.from + 1 == focus and stands(chip) then
					local el = field:peek()
					if el then
						last = to
						el:set_selection_bytes(if anchor == focus then to else anchor, to)
						return
					end
				end
			end
		end
		local sel = caret:peek()
		if not sel or sel[1] ~= anchor or sel[2] ~= focus then
			caret:set({ anchor, focus })
		end
	end

	-- Half a chip taken by a key: the other half goes with it.
	local function on_atoms(change: any)
		if not on() then
			return
		end
		local orphans = Urls.orphans(change)
		if #orphans == 0 then
			return
		end
		local el = field:peek()
		if not el then
			return
		end
		for _, orphan in orphans do
			local raw = value:peek()
			local from = utf8.offset(raw, orphan.from + 1)
			local to = utf8.offset(raw, orphan.to + 1)
			if from and to and string.sub(raw, from, to - 1) == orphan.text then
				el:set_selection_bytes(from - 1, to - 1)
				el:replace_selection("")
			end
		end
	end

	local function on_atom_hover(atom: any?, box: any?)
		if not atom or not box then
			-- (The pointer going onto the cover leaves the text too.)
			ui.after(60, function()
				if not over_cover then
					unhover()
				end
			end)
			return
		end
		local url = if atom.data then atom.data.url else nil
		local el = field:peek()
		local frame = if el then ui.window_rect(el) else nil
		if type(url) ~= "string" or not frame or box.width <= 0 then
			return
		end
		local tail = atom.to
		for _, other in atoms:peek() do
			if other.from == atom.to and other.data and other.data.url == url then
				tail = other.to
			end
		end
		hover:set({ url = url, x = box.x - frame.x, y = box.y - frame.y, w = box.width, h = box.height, to = tail })
	end

	-- A press on a chip: the caret after it.
	local function after(to: number)
		local el = field:peek()
		if el then
			el:focus()
			el:set_selection(to, to)
		end
	end
	local function on_atom_press(atom: any, _at: any): boolean?
		local url = if atom.data then atom.data.url else nil
		if type(url) ~= "string" or not on() then
			return nil
		end
		local to = atom.to
		for _, other in atoms:peek() do
			if other.from == atom.to and other.data and other.data.url == url then
				to = other.to
			end
		end
		after(to)
		-- (Not taken: a press taken puts the caret back where it was.)
		return false
	end

	-- Over the chip the pointer is on: what says its address (a tooltip is
	-- a node's, and the text's chips are none).
	local function cover(): Node
		local function at(read: (h: any) -> number): () -> number
			return function(): number
				local h = hover:get()
				return if h then read(h) else 0
			end
		end
		return ui.show(function(): boolean
			return hover:get() ~= nil
		end, ui.div {
			class = "forge-link-chip-cover",
			absolute = true,
			left = at(function(h) return h.x end),
			top = at(function(h) return h.y end),
			w = at(function(h) return h.w end),
			h = at(function(h) return h.h end),
			hook = false,
			tooltip = Tooltip {
				function(): string
					local h = hover:get()
					return if h then h.url else ""
				end,
			},
			on_hover = function(inside: boolean)
				over_cover = inside
				if not inside then
					unhover()
				end
			end,
			on_press = function()
				local h = hover:peek()
				if h then
					after(h.to)
				end
			end,
		})
	end

	return {
		atoms = atoms,
		on_atoms = on_atoms,
		on_atom_hover = on_atom_hover,
		on_atom_press = on_atom_press,
		on_caret = on_caret,
		cover = cover,
	}
end

return M
