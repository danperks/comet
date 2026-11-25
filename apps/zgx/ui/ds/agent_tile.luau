-- Forge: a Zeron Agent's tile (docs/agents.md), wherever an Agent shows:
-- its icon over a wash of its tint. One of the 60 bundled icons
-- (assets/agent-icons, Solar Linear; `zeron_proto::agents::look::ICONS`),
-- an emoji, or its name's initial for an icon this build doesn't have.
-- Without a tint, the neutral tile: a quiet wash, the glyph in secondary ink.
-- Not ds/agent_mark, which is a harness's mark.
--
--   AgentTile { glyph = { kind = "icon", value = "rocket" }, tint = "#12a594", size = 22 }
--
-- `glyph` and `tint` are what the host says of the Agent (src/forge_agents.rs
-- `agents_value`): the tint is the Agent's own colour, one of the set every
-- client shares (`look::TINTS`), so it comes as a colour, not a token.
-- Either may be a function (a row whose Agent changes): the tile follows
-- them in place.

local Icon = require("@self/icon")

export type Glyph = { kind: "icon" | "text" | "initial", value: string }
export type Props = {
	glyph: Glyph | () -> Glyph,
	tint: (string | () -> string?)?,
	size: number?,
}

-- How strongly its tint washes the tile, under the glyph in the tint itself.
local WASH = 0.18
-- A glyph's share of its tile: an icon's, and an emoji's or initial's.
local ICON = 0.62
local LETTER = 0.55

local function corner(size: number): string
	return if size >= 56 then "$radius.xl" elseif size >= 32 then "$radius.md" else "$radius.sm"
end

local function tile(props: Props): Node
	local size = props.size or 22
	local given, tint = props.glyph, props.tint
	local function glyph(): Glyph
		return if type(given) == "function" then given() else given
	end
	local function hue(): string?
		if type(tint) == "function" then
			return tint()
		end
		return tint
	end
	local OWN = "an Agent's own colour, the host's"
	local function ink(): any
		local h = hue()
		return if h then ui.raw(h, OWN) else "$text.secondary"
	end
	local icon_size = math.floor(size * ICON + 0.5)
	local letter_size = ui.raw(math.floor(size * LETTER + 0.5), "an Agent's emoji or initial, in proportion to its tile")
	local function letter(weight: string?): Node
		return ui.text {
			function(): string
				return glyph().value
			end,
			text_size = letter_size,
			line_height = size,
			h = size,
			align = "center",
			weight = weight,
			aria_hidden = true,
		}
	end
	return ui.div {
		class = "forge-agent-tile",
		w = size,
		h = size,
		shrink = 0,
		rounded = corner(size),
		overflow = "hidden",
		relative = true,
		items = "center",
		justify = "center",
		bg = "$zeron.secondary.bg",
		color = ink,
		-- (Its tint's wash over the neutral one, so either theme's page
		-- shows through the same; none, the neutral tile alone.)
		ui.div {
			absolute = true,
			left = 0,
			top = 0,
			w = size,
			h = size,
			bg = function(): any
				local h = hue()
				return if h then ui.raw(h, OWN) else "#00000000"
			end,
			opacity = WASH,
		},
		-- (Which kind shows is a real swap: each built once, kept while it
		-- shows, its value followed in place.)
		ui.switch(function(): string
			local g = glyph()
			if g.kind == "icon" then
				return "icon"
			elseif g.kind == "text" then
				return "text"
			end
			-- (No name yet: a robot, quietly.)
			return if g.value == "" then "blank" else "initial"
		end, {
			icon = ui.svg {
				src = function(): string
					return `assets/agent-icons/{glyph().value}.svg`
				end,
				w = icon_size,
				h = icon_size,
				shrink = 0,
				tint = "currentColor",
				aria_hidden = true,
			},
			text = letter(nil),
			initial = letter("$font.weight.semibold"),
			blank = ui.div { color = "$text.tertiary", Icon { name = "bot", size = icon_size } },
		}),
	}
end

return tile
