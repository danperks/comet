-- Settings → General → Thread naming's "Rename threads": how often this
-- Mac's engine names a thread again as it goes on (new chats only, every
-- turn, every few turns), the shipping app's TitleFrequencyRow (crates/ui
-- settings/title_frequency.rs) over the engine's `GetTitleFrequency` /
-- `SetTitleFrequency` (crates/engine/src/title_frequency.rs). A rename by
-- hand is never replaced: that's the engine's to keep.
--
-- Asked once a visit (`load`); a pick shows at once and goes back as it
-- was if the engine refuses it.

local host = require("@app/screens/settings/host")
local ds = require("@ds")
local toast = require("@ds/toast")

local M = {}

-- The engine's words for each, in the order offered.
M.CHOICES = { "newChat", "everyTurn", "everyFewTurns" }

-- What the engine said (nil until it has), and why it couldn't (an outcome
-- word).
M.value = ui.state("settings_title_frequency", nil :: string?)
M.failed = ui.state("settings_title_frequency_failed", nil :: string?)

local function engine(method: string, params: { [string]: any }?): any
	return host.call("settings.engine", { method = method, params = params or {} })
end

local function frequency_of(answer: any): string?
	return if type(answer) == "table" and type(answer.frequency) == "string" then answer.frequency else nil
end

function M.load()
	engine("GetTitleFrequency"):after(function(v: any)
		M.value:set(frequency_of(v))
		M.failed:set(nil)
	end, function(err: any)
		M.failed:set(err.message)
	end)
end

local function set(frequency: string, says: (word: string?) -> Message)
	local before = M.value:peek()
	M.value:set(frequency)
	engine("SetTitleFrequency", { frequency = frequency }):after(function(v: any)
		local now = frequency_of(v)
		if now then
			M.value:set(now)
		end
	end, function(err: any)
		M.value:set(before)
		toast.show { title = ui.t("settings.engine.couldnt_save"):get(), body = says(err.message):get(), tone = "danger" }
	end)
end

-- The row's parts (`ds.Settings.Row`'s props); `says` words an outcome.
function M.row(says: (word: string?) -> Message): { [string]: any }
	local label = ui.t("settings.general.title_frequency.label")
	local options = {}
	for _, f in M.CHOICES do
		table.insert(options, { value = f, label = ui.t(`settings.general.title_frequency.{f}`) })
	end
	return {
		label = label,
		description = function()
			local failed = M.failed:get()
			if failed then
				return says(failed):get()
			end
			local v = M.value:get()
			if not v then
				return ui.t("common.loading"):get()
			end
			return ui.t(`settings.general.title_frequency.{v}_description`):get()
		end,
		control = ui.component(function(): Node
			local chosen = ui.use_state(M.value:peek() or M.CHOICES[1])
			ui.effect(function()
				local v = M.value:get()
				if v and v ~= chosen:peek() then
					chosen:set(v)
				end
			end)
			return ui.div {
				opacity = function()
					return if M.value:get() == nil then "$zeron.disabled" else 1
				end,
				disabled = function()
					return M.value:get() == nil
				end,
				ds.Select {
					value = chosen,
					name = label,
					w = 200,
					options = options,
					on_change = function(v: string)
						if M.value:peek() == nil then
							return
						end
						set(v, says)
					end,
				},
			}
		end)(),
	}
end

return M
