-- Forge: a chat locked to Opus 4.8 by Cursor's safety filter
-- (screens/chat/forge_opus_lock, src/forge_opus_lock.rs), said here as the
-- host says it with no engine. The chat's fixture requires it
-- (tests/forge_opus_lock.test.luau).
--
--   forge_opus_lock_stub.locked   the open chat's transcript holds the
--                                 notice: its session says the fallback
--                                 model (the fixture's "opus", named as the
--                                 host names the fallback) and that it is
--                                 locked, whatever its config said

local store = require("@app/screens/chat/store")

local M = {}

-- The fallback's name, as the host says it (src/forge_opus_lock.rs `LABEL`).
M.LABEL = "Opus 4.8"

ui.command {
	id = "forge_opus_lock_stub.locked",
	title = "Forge: the open chat is locked to Opus 4.8",
	run = function()
		local s = store.session:peek()
		if s and s.id then
			local next = table.clone(s) :: any
			next.model = "opus"
			next.model_label = M.LABEL
			next.forge_opus_locked = true
			store.session:set(next)
		end
	end,
}

return M
