-- Forge (sound-pack): the interface's cues, Cuelume's: a tick as the pointer
-- moves over a menu's rows, a press and a release on a primary or danger
-- button, a switch's toggle, a new session's arrival. The host plays them
-- (src/forge_sounds.rs, through the System Sound server), and decides
-- whether: Settings → Notifications' "Interface sounds", a tick at most
-- every 150 ms. Nothing where the host has none (a gallery, a plugin's
-- preview of the kit alone).
--
--   cues.play("tick")      "tick" | "press" | "release" | "toggle" | "arrival"
--   cues.presses(props)    a button's press and release, added to its props
--   cues.hovers(props)     a menu row's tick, added to its props

local M = {}

export type Cue = "tick" | "press" | "release" | "toggle" | "arrival"

-- (A field, so a fixture can hear what would have played.)
function M.play(name: Cue)
	pcall(ui.invoke, "sound.cue", name)
end

-- `props`' own press and release kept, the cue before each. (An `Action`
-- for either is left as it is: there's no function to go on to.)
function M.presses(props: { [any]: any })
	local press, release = props.on_press, props.on_release
	if press == nil or type(press) == "function" then
		props.on_press = function(e: any)
			M.play("press")
			if press then
				press(e)
			end
		end
	end
	if release == nil or type(release) == "function" then
		props.on_release = function(e: any)
			M.play("release")
			if release then
				release(e)
			end
		end
	end
end

-- `props`' own `on_hover` kept, a tick as the pointer comes onto the row.
function M.hovers(props: { [any]: any })
	local hover = props.on_hover
	if hover == nil or type(hover) == "function" then
		props.on_hover = function(inside: boolean)
			if inside then
				M.play("tick")
			end
			if hover then
				hover(inside)
			end
		end
	end
end

return M
