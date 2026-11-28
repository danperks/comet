-- Forge: a device's desktop in a window of its own (the
-- `desktop-remote-control` patch; src/screen_share/remote.rs opens it from
-- the main window). Nothing else runs here: no plugin, no template, none of
-- the main window's screens, so what chooses a display, drives the host and
-- ends the share is this window's alone.

ui.theme.strict("warn")
local ds = require("@ds")
ds.setup()

local remote = require("@screens/remote")

-- The look chosen in setup, as the main window has it.
local onboarding = require("@screens/onboarding/state")
local actions = require("@screens/onboarding/actions")
actions.apply_scheme(onboarding.appearance:peek())

return ui.column {
	w_full = true,
	h_full = true,
	bg = "$background",
	remote.View(),
}
