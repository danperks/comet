--!strict
-- Forge (transcript-density): how this device keeps the transcript's level
-- and how it and the account stay in step (screens/settings/forge_density),
-- as rules alone: no `ui` here, so a test reads them as they are.
--
-- Kept as two values. `compact` is upstream's own "Compact mode"
-- (`settings_compact_transcript`, prefs.luau), which is Summary: what lays
-- a transcript out compact still reads it, and a device whose switch was on
-- is on Summary with nothing to move. `rest` is which of the other three it is
-- while Summary is off. Any pair is a level.

local Density = require("@ds/forge_density")

local M = {}

-- The level a pair is.
function M.of(compact: boolean, rest: string?): string
	if compact then
		return "compact"
	end
	return if rest ~= nil and rest ~= "compact" and Density.known(rest) then rest else Density.DEFAULT
end

-- The pair a level is: `compact`, and `rest` (nil for Summary, which
-- leaves the other as it was).
function M.pair(level: string): (boolean, string?)
	if level == "compact" then
		return true, nil
	end
	return false, level
end

-- What a frame from the account (`{ seed, density? }`,
-- @account/forge_density) asks of this device, whose level is `mine`:
--   "apply", key   the account holds another level: it becomes this
--                  device's, nothing written back
--   "seed", mine   the account holds none (and may be seeded): this
--                  device's level is written to it, unless it's the default
--   nil            nothing: the frame is the echo of this device's own
--                  write, or the account holds none and so does this device
function M.sync(now: { seed: boolean?, density: string? }, mine: string): (string?, string?)
	local theirs = now.density
	if theirs ~= nil and Density.known(theirs) then
		if theirs ~= mine then
			return "apply", theirs
		end
		return nil, nil
	end
	if now.seed == true and mine ~= Density.DEFAULT then
		return "seed", mine
	end
	return nil, nil
end

return M
