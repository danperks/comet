-- Forge (transcript-density): the transcript's level of tool calls and
-- thinking as the account has it (src/chat/density.rs), for every device of
-- yours. This device's own follows it and writes it
-- (screens/settings/forge_density).
--
--   density.now:get()   { frames, seed, density? }: the account's level as
--                       last heard. `frames` counts what's been heard (0:
--                       nothing yet); `density` is its key ("compact",
--                       "in-progress", "default", "detailed"), absent while
--                       the account has never chosen; `seed`: it holds
--                       none, and this device's is what it starts with
--   density.set(key)    the account's level from now (`SetDensity`). A
--                       promise of the level it holds; refused for a
--                       template that's a preview
--   density.write(key)  the same, nothing waited for

local M = {}

export type Now = { frames: number, seed: boolean, density: string? }

M.now = ui.shared("forge.density", { frames = 0, seed = false } :: Now)

function M.set(key: string): any
	return ui.call("forge.density.set", key)
end
-- The same, nothing to wait for (a preview's refusal is its own to say).
function M.write(key: string)
	M.set(key):after(function() end, function() end)
end

return M
