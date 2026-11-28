-- Forge (sound-pack): Settings → Notifications' two switches for the Cuelume
-- sound pack (the fleet's GPUI app's `cuelumeSounds` and `interfaceSounds`,
-- both on until switched off): Cuelume's versions of the three session
-- chimes, and the interface's cues (ds/cues: a menu row's tick, a primary
-- or danger button's press and release, a switch's toggle, a new session's
-- arrival). The host plays both and so is told how they stand
-- (`sound.pack`, src/forge_sounds.rs), now and as each changes. (A host
-- with no sounds of its own, a test's bare one, has nothing to be told.)
--
-- Loaded with the chimes (screens/settings/chimes), so the host knows
-- before anything is heard.

local host = require("@app/screens/settings/host")

local M = {}

M.cuelume = ui.persist("forge_sounds_cuelume", true)
M.interface = ui.persist("forge_sounds_interface", true)

ui.effect(function()
	pcall(host.invoke, "sound.pack", { cuelume = M.cuelume:get(), interface = M.interface:get() })
end)

return M
