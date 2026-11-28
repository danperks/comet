-- Forge (transcript-density): the transcript's level of tool calls and
-- thinking on this device (Summary, In progress, Full, Expanded:
-- ds/forge_density), kept across launches, the same on every device of
-- yours (@account/forge_density), and its row in Settings → Appearance →
-- Transcript, the GPUI app's "Tool calls and thinking" (crates/ui
-- density.rs, settings/density_row.rs). It replaces General's Compact mode
-- switch, whose state is Summary here.
--
--   density.level()      the level now, followed where it's read
--   density.set(level)   chosen here: kept, and written to the account
--   density.row()        the settings row's parts (`ds.Settings.Row`)
--
-- Kept as upstream's `prefs.compact_transcript` (Summary, on or off) and
-- `rest`, the level while that's off (forge_density_rules), so a transcript
-- lays out compact by the state it always read, and a device whose Compact
-- mode was on is on Summary with nothing moved.
--
-- With the account (the rules are forge_density_rules `sync`):
-- - A frame naming another level: it becomes this device's.
-- - An account holding none: this device's level is written to it, unless
--   it's the default. So a device that had Compact mode on gives the account
--   Summary, once.
-- - A level chosen here, whatever set it (the row, or the state behind the
--   old switch): written. Nothing before the first frame: until then the
--   account's own is unknown.
--
-- Required wherever a chat shows (screens/chat/shared), so the level is
-- bound and followed from the window's start.

local prefs = require("@app/screens/settings/prefs")
local account = require("@account/forge_density")
local Density = require("@ds/forge_density")
local Select = require("@ds/select")
local rules = require("@app/screens/settings/forge_density_rules")

local M = {}

-- Which of In progress, Full and Expanded it is while Summary is off.
M.rest = ui.persist("forge_transcript_density", Density.DEFAULT)

function M.level(): string
	return rules.of(prefs.compact_transcript:get(), M.rest:get())
end
local function peek(): string
	return rules.of(prefs.compact_transcript:peek(), M.rest:peek())
end

function M.set(level: string)
	if not Density.known(level) then
		return
	end
	local compact, rest = rules.pair(level)
	ui.batch(function()
		if rest then
			M.rest:set(rest)
		end
		prefs.compact_transcript:set(compact)
	end)
end

-- What every transcript lays out by (ds/transcript, ds/activity).
Density.bind(M.level)

-- This device's level and the account's, kept in step for the window's life.
do
	-- Set from a frame now: not a change of this device's to send back.
	local applying = false
	-- This device's level as last looked at (nil: not yet).
	local was: string? = nil
	local heard = 0
	ui.effect(function()
		local now = account.now:get()
		if now.frames == heard then
			return
		end
		heard = now.frames
		local what, key = rules.sync(now, peek())
		if what == "seed" and key then
			account.write(key)
		elseif what == "apply" and key then
			applying = true
			M.set(key)
			applying = false
			was = key
		end
	end)
	ui.effect(function()
		local mine = M.level()
		local changed = was ~= nil and was ~= mine
		was = mine
		if changed and not applying and account.now:peek().frames > 0 then
			account.write(mine)
		end
	end)
end

-- Each level's words (`settings.appearance.density.<name>`, and
-- `<name>_description` under the row).
local NAME: { [string]: string } = {
	compact = "summary",
	["in-progress"] = "in_progress",
	default = "full",
	detailed = "expanded",
}

function M.row(): { [string]: any }
	local label = ui.t("settings.appearance.density.label")
	return {
		label = label,
		description = function(): string
			return ui.t(`settings.appearance.density.{NAME[M.level()]}_description`):get()
		end,
		control = ui.component(function(): Node
			-- (The select's own state: the level is two.)
			local chosen = ui.use_state(peek())
			ui.effect(function()
				local now = M.level()
				if now ~= chosen:peek() then
					chosen:set(now)
				end
			end)
			return Select {
				value = chosen,
				name = label,
				w = 128,
				options = function(): { any }
					local out = {}
					for _, level in Density.LEVELS do
						table.insert(out, { value = level, label = ui.t(`settings.appearance.density.{NAME[level]}`):get() })
					end
					return out
				end,
				on_change = function(level: string)
					M.set(level)
				end,
			}
		end)(),
	}
end

return M
