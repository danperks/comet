-- Forge: the icon and colour picker for a Zeron Agent's tile (ds/agent_tile;
-- docs/agents.md), as the old desktop's (crates/ui shell/agent_look.rs).
--
--   AgentPicker { id, icons, tints, icon, tint, initial, on_icon, on_tint }
--
-- A row of colours: none (the neutral tile) first, then each tint, the one
-- chosen ringed. Under it the icons, in the registry's order: the first cell
-- is no icon (the name's initial, what the tile shows then), the one chosen
-- washed in the colour chosen. Up to three rows show; the rest scroll
-- (`rows`).
--
-- `icons` (names in assets/agent-icons) and `tints` ({ key, label, color })
-- are what the host offers, read as they come; `icon` and `tint` what's
-- chosen now (nil: none); a click says the choice (`on_icon(nil)`,
-- `on_tint(nil)`: none again). It keeps nothing itself.

local locale = require("@self/locale")

export type Tint = { key: string, label: string, color: string }
export type Props = {
	id: string,
	icons: () -> { string },
	tints: () -> { Tint },
	icon: () -> string?,
	tint: () -> string?,
	-- What the "no icon" cell shows: the name's initial.
	initial: () -> string,
	on_icon: (icon: string?) -> (),
	on_tint: (tint: string?) -> (),
	-- How many rows of icons show before they scroll.
	rows: number?,
}

-- A colour's swatch, and the ring round the one chosen.
local SWATCH, RING = 16, 24
-- An icon's cell, its glyph, and the room between cells.
local CELL, GLYPH, GAP = 30, 16, 2
-- The chosen cell's wash of its colour, as the tile's (ds/agent_tile).
local WASH = 0.18
local OWN = "an Agent's own colour, the host's"
-- (No colour's key in the lists: a tint's key is never empty.)
local NONE = ""

return ui.component(function(props: Props): Node
	local id = props.id
	local function colour(): string?
		local key = props.tint()
		for _, t in props.tints() do
			if t.key == key then
				return t.color
			end
		end
		return nil
	end

	local function swatch(key: string, color: string?, label: any, said: string): Node
		local function chosen(): boolean
			return (props.tint() or NONE) == key
		end
		return ui.button {
			id = `{id}-tint-{if key == NONE then "none" else key}`,
			class = "forge-agent-tint",
			label = label,
			tooltip = said,
			role = "radio",
			checked = chosen,
			w = RING,
			h = RING,
			px = 0,
			py = 0,
			shrink = 0,
			rounded = "$radius.full",
			items = "center",
			justify = "center",
			bg = "#00000000",
			border = 2,
			border_color = function(): string
				return if chosen() then "$text.primary" else "#00000000"
			end,
			cursor = "pointer",
			hover = { border_color = "$border" },
			focus = { outline = 1, outline_offset = 1, outline_color = "$focus.ring" },
			on_click = function()
				props.on_tint(if key == NONE then nil else key)
			end,
			ui.div {
				w = SWATCH,
				h = SWATCH,
				rounded = "$radius.full",
				bg = if color then ui.raw(color, OWN) else "$zeron.secondary.bg",
				border = if color then 0 else 1,
				border_color = "$border",
			},
		}
	end

	-- The tints with "none" at their head.
	local swatches = ui.computed(function(): { Tint }
		local out: { Tint } = { { key = NONE, label = "", color = "" } }
		for _, t in props.tints() do
			table.insert(out, t)
		end
		return out
	end)

	local function cell(name: string): Node
		local none = name == NONE
		local function chosen(): boolean
			return (props.icon() or NONE) == name
		end
		return ui.button {
			id = `{id}-icon-{if none then "none" else name}`,
			class = "forge-agent-icon",
			label = if none then locale.t("forge.agents.look.no_icon") else locale.t("forge.agents.look.icon", { name = name }),
			role = "radio",
			checked = chosen,
			w = CELL,
			h = CELL,
			px = 0,
			py = 0,
			shrink = 0,
			relative = true,
			overflow = "hidden",
			rounded = "$radius.sm",
			items = "center",
			justify = "center",
			bg = function(): string
				return if chosen() then "$zeron.secondary.bg" else "#00000000"
			end,
			color = function(): any
				local c = colour()
				if chosen() then
					return if c then ui.raw(c, OWN) else "$text.primary"
				end
				return "$text.secondary"
			end,
			cursor = "pointer",
			hover = { bg = "$hover" },
			focus = { outline = 1, outline_offset = -1, outline_color = "$focus.ring" },
			on_click = function()
				props.on_icon(if none then nil else name)
			end,
			-- (The colour's wash over the neutral fill, as the tile's.)
			ui.div {
				absolute = true,
				left = 0,
				top = 0,
				w = CELL,
				h = CELL,
				aria_hidden = true,
				bg = function(): any
					local c = colour()
					return if c then ui.raw(c, OWN) else "#00000000"
				end,
				opacity = function(): number
					return if chosen() then WASH else 0
				end,
			},
			if none
				then ui.text {
					props.initial,
					literal = true,
					aria_hidden = true,
					text_size = "$font.size.sm",
					weight = "$font.weight.semibold",
				}
				else ui.svg {
					src = `assets/agent-icons/{name}.svg`,
					w = GLYPH,
					h = GLYPH,
					shrink = 0,
					tint = "currentColor",
					aria_hidden = true,
				},
		}
	end

	-- The icons with "none" at their head.
	local cells = ui.computed(function(): { string }
		local out: { string } = { NONE }
		for _, name in props.icons() do
			table.insert(out, name)
		end
		return out
	end)

	-- The grid is as tall as its rows, up to `rows` of them (a scroll takes
	-- all the height it may, so it's told how much: by how many cells its
	-- width holds across).
	local rows = props.rows or 3
	local width = ui.use_state(0)
	local function grid_h(): number
		local shown = rows
		local w = width:get()
		if w > 0 then
			local across = math.max(1, math.floor((w + GAP) / (CELL + GAP)))
			shown = math.clamp(math.ceil(#cells:get() / across), 1, rows)
		end
		return shown * CELL + (shown - 1) * GAP
	end
	return ui.column {
		id = id,
		class = "forge-agent-picker",
		w_full = true,
		gap = "$space.2",
		on_resize = function(size: { w: number, h: number })
			width:set(size.w)
		end,
		ui.each(swatches, function(t: Tint): Node
			if t.key == NONE then
				return swatch(NONE, nil, locale.t("forge.agents.look.no_tint"), locale.s("forge.agents.look.no_tint"))
			end
			return swatch(t.key, t.color, t.label, t.label)
		end, {
			key = function(t: Tint): string
				return t.key
			end,
			id = `{id}-tints`,
			role = "radiogroup",
			label = locale.t("forge.agents.look.tint"),
			direction = "row",
			flex_wrap = true,
			w_full = true,
			items = "center",
			gap = "$zeron.space.hair",
		}),
		ui.scroll {
			id = `{id}-icons`,
			w_full = true,
			max_h = grid_h,
			overscroll = "contain",
			ui.each(cells, function(name: string): Node
				return cell(name)
			end, {
				key = function(name: string): string
					return name
				end,
				role = "radiogroup",
				label = locale.t("forge.agents.look.icons"),
				direction = "row",
				flex_wrap = true,
				w_full = true,
				gap = ui.raw(GAP, "the icon grid's own gutter"),
			}),
		},
	}
end)
