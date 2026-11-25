-- Forge (sound-pack): what the design system's controls ask to be heard
-- (ds/cues), on their own: a primary, a danger and a secondary button, one
-- disabled, one with a press of its own; a switch; a menu's rows, one
-- disabled, and a `ui.menu_item` row lit as zgx's own (Menu.lights). What
-- was asked for is forge_cues_stub's `forge_cues_stub_played`
-- (tests/forge_cues.test.luau).

ui.theme.strict("warn")
local ds = require("@ds")
ds.setup()
require("./forge_cues_stub")

local clicks = ui.state("forge_cues_clicks", {} :: { string })
local function clicked(what: string): () -> ()
	return function()
		clicks:push(what)
	end
end

local on = ui.state("forge_cues_switch", false)
local lit = ui.state("forge_cues_lit", 0)
local els = {}

return ui.column {
	w = 640,
	h = 520,
	p = "$space.4",
	gap = "$space.4",
	bg = "$background",
	ui.row {
		gap = "$space.3",
		ds.Button { "Continue", id = "primary", on_click = clicked("primary") },
		ds.Button { "Delete", id = "danger", tone = "danger", on_click = clicked("danger") },
		ds.Button { "Cancel", id = "secondary", tone = "secondary", on_click = clicked("secondary") },
		ds.Button { "Skip", id = "ghost", tone = "ghost", on_click = clicked("ghost") },
		ds.Button { "Not yet", id = "disabled", disabled = true, on_click = clicked("disabled") },
		-- (A press of its own is still its own.)
		ds.Button { "Hold", id = "own", on_press = clicked("own-press"), on_release = clicked("own-release") },
	},
	ds.Switch { value = on, label = "Frosted", on_change = clicked("switch") },
	ds.Menu.Panel {
		w = 232,
		ds.Menu.Group {
			ds.Menu.Row { id = "row-one", label = "Last updated", on_click = clicked("row-one") },
			ds.Menu.Row { id = "row-two", label = "Created", on_click = clicked("row-two") },
			ds.Menu.Row { id = "row-off", label = "Archived", disabled = true },
			ds.Menu.Row { id = "row-own", label = "Hovered", on_hover = function(inside: boolean)
				clicks:push(if inside then "row-own-in" else "row-own-out")
			end },
		},
		ds.Menu.Rule {},
		ds.Menu.Group {
			ui.menu_item(ds.Menu.lights(ds.Menu.look({ id = "lit-one", ui.text { "Light" } }, false), 1, lit, els)),
			ui.menu_item(ds.Menu.lights(ds.Menu.look({ id = "lit-off", disabled = true, ui.text { "Dark" } }, false), 2, lit, els)),
		},
	},
	-- Somewhere to rest the pointer between rows.
	ui.div { id = "away", w = 200, h = 40 },
}
