-- Forge: the icon and colour picker for a Zeron Agent's tile
-- (ds/agent_picker), on its own: the tile it's picking for beside it, a few
-- icons and tints as the host would offer them, and what's chosen kept in
-- `icon` and `tint` (nil: none). For captures and tests
-- (`fixture=agent_picker_fixture.luau`, tests/agent_picker.test.luau).
--
-- `ui.command`s: `many` offers enough icons to scroll; `chosen` starts on
-- an icon and a tint.

ui.theme.strict("warn")
local ds = require("@ds")
ds.setup()
local AgentTile = require("@ds/agent_tile")
local AgentPicker = require("@ds/agent_picker")

local TINTS = {
	{ key = "red", label = "Red", color = "#e5484d" },
	{ key = "green", label = "Green", color = "#30a46c" },
	{ key = "blue", label = "Blue", color = "#3e63dd" },
}
local FEW = { "bot", "code", "bug", "rocket", "bolt" }
-- (Names in assets/agent-icons, in `look::ICONS`' order: more than three
-- rows of them.)
local MANY = {
	"bot", "cpu-bolt", "programming", "code", "code-square", "git-branch", "git-pull-request", "bug", "test-tube", "rocket", "bolt",
	"atom", "bell", "box", "brain", "cat", "cloud", "compass", "crown", "database", "fire", "flag", "ghost", "key", "layers",
	"leaf", "map", "planet", "radar", "server", "shop", "stars", "sun", "target", "telescope", "toolbox", "ufo", "wallet",
}

local icons = ui.state("icons", FEW)
local icon = ui.state("icon", nil :: string?)
local tint = ui.state("tint", nil :: string?)

ui.command {
	id = "many",
	title = "Enough icons to scroll",
	run = function()
		icons:set(MANY)
	end,
}
ui.command {
	id = "chosen",
	title = "An icon and a tint chosen",
	run = function()
		icon:set("rocket")
		tint:set("blue")
	end,
}

local function colour(): string?
	for _, t in TINTS do
		if t.key == tint:get() then
			return t.color
		end
	end
	return nil
end

return ui.column {
	id = "fixture",
	w = 360,
	p = "$space.4",
	gap = "$space.3",
	ui.row {
		gap = "$space.2",
		items = "center",
		ui.div {
			id = "tile",
			AgentTile {
				glyph = function(): any
					local i = icon:get()
					return if i then { kind = "icon", value = i } else { kind = "initial", value = "G" }
				end,
				tint = colour,
				size = 32,
			},
		},
		ui.text { "Grace", text_size = "$font.size.md", color = "$text.primary" },
	},
	AgentPicker {
		id = "picker",
		icons = function(): { string }
			return icons:get()
		end,
		tints = function(): { any }
			return TINTS
		end,
		icon = function(): string?
			return icon:get()
		end,
		tint = function(): string?
			return tint:get()
		end,
		initial = function(): string
			return "G"
		end,
		on_icon = function(v: string?)
			icon:set(v)
		end,
		on_tint = function(v: string?)
			tint:set(v)
		end,
	},
}
