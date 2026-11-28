-- Forge: Settings → Devices → This device: "Allow screen sharing from my
-- other devices" (the old desktop's settings/screen_share.rs). The engine
-- keeps the value, for this computer alone and off until someone turns it
-- on here; the switch mirrors it. A flip shows at once and goes to the
-- engine; one it doesn't keep puts the switch back and says so. Until the
-- engine has answered, the switch is dim and does nothing.

local ds = require("@ds")
local toast = require("@ds/toast")
local screen = require("@account/screen")
local sessions = require("@account/sessions")
local search = require("@app/screens/settings/search")

local M = {}

-- Its row's key, for Settings' search.
M.KEY = "screen_sharing"

-- What the engine last said (nil: not yet), and why it couldn't be asked
-- (an outcome word).
local allow = ui.state("fork.screen.allow", nil :: boolean?)
local failed = ui.state("fork.screen.allow_failed", nil :: string?)

local function says(word: string?): Message
	if word == "outdated" then
		return ui.t("settings.engine.outdated")
	elseif word == "offline" then
		return ui.t("settings.engine.offline")
	end
	return ui.t("common.something_went_wrong")
end

function M.load()
	screen.sharing():after(function(on: any)
		ui.batch(function()
			allow:set(on == true)
			failed:set(nil)
		end)
	end, function(err: any)
		failed:set((err and err.message) or "failed")
	end)
end

local function change(on: boolean)
	local before = allow:peek()
	allow:set(on)
	screen.set_sharing(on):after(function(kept: any)
		allow:set(kept == true)
	end, function(err: any)
		allow:set(before)
		toast.show { title = ui.t("settings.engine.couldnt_save"):get(), body = says(err and err.message):get(), tone = "danger" }
	end)
end

local Switch = ui.component(function(): Node
	local on = ui.use_state(allow:peek() == true)
	ui.effect(function()
		local v = allow:get() == true
		if v ~= on:peek() then
			on:set(v)
		end
	end)
	local function unknown(): boolean
		return allow:get() == nil
	end
	return ui.div {
		opacity = function()
			return if unknown() then "$zeron.disabled" else 1
		end,
		disabled = unknown,
		ds.Switch {
			value = on,
			label = ui.t("screen.sharing.label"),
			on_change = function(v: boolean)
				-- (Not known yet: it stays as it is.)
				if allow:peek() == nil then
					on:set(not v)
					return
				end
				change(v)
			end,
		},
	}
end)

-- The section, under the page's devices. It asks the engine as it's made,
-- and again whenever the window's engine comes back.
function M.section(): Node
	ui.effect(function()
		if sessions.state:get() == "ready" then
			M.load()
		end
	end)
	return ds.Settings.Section {
		title = ui.t("screen.sharing.this_device"),
		ds.Settings.Group {
			search.anchor(
				M.KEY,
				ds.Settings.Row {
					label = ui.t("screen.sharing.label"),
					description = function(): string
						local word = failed:get()
						if word and allow:get() == nil then
							return says(word):get()
						end
						return ui.t("screen.sharing.description"):get()
					end,
					control = Switch {},
				}
			),
		},
	}
end

return M
