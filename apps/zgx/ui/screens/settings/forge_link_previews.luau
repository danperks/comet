-- Forge (link-previews): Link previews, on this device: bare addresses in
-- the composer's draft show as chips saying the page's title (the GPUI
-- app's `link_previews`, crates/ui settings.rs and link_unfurl.rs). Off
-- until it's turned on in Settings → General: on, the host fetches each
-- page a draft names (src/forge_link_previews.rs says how carefully).
--
--   previews.on           the setting (kept; carried from the old app's
--                         `linkPreviews`: src/carried_settings.rs)
--   previews.row()        its row's parts (`ds.Settings.Row`)
--
-- Required wherever a chat shows (screens/chat/shared), so the host hears
-- the setting and the composer's chips are bound from the window's start.

local links = require("@account/forge_link_previews")
local LinkChips = require("@ds/forge_link_chips")
local Switch = require("@ds/switch")

local M = {}

M.on = ui.persist("forge_link_previews", false)

-- The host fetches only while it's on.
ui.effect(function()
	links.enable(M.on:get() == true)
end)

LinkChips.bind {
	enabled = function(): boolean
		return M.on:get() == true
	end,
	picture = links.picture,
}

function M.row(): { [string]: any }
	local label = ui.t("settings.general.link_previews.label")
	return {
		label = label,
		description = ui.t("settings.general.link_previews.description"),
		control = Switch { value = M.on, label = label },
	}
end

return M
