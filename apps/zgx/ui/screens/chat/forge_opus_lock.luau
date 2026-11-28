-- Forge: a chat Cursor's Opus safety filter moved to Opus 4.8 for good, as
-- its model picker is told of it (ds.ModelPicker's `lock`). The host reads
-- the notice from the chat's transcript and says so on the session
-- (src/forge_opus_lock.rs: `forge_opus_locked`, with `model` and
-- `model_label` already the fallback's); the picker then shows that model,
-- drops a pick of any other, dims the other rows, and tints its chip under a
-- tooltip saying why. A new chat (no session) is never locked.
--
-- `ds.Composer { model_lock = ForgeOpusLock(function() return session:get() end) }`

local ds = require("@ds")

return function(session: () -> any): () -> ds.ModelLock?
	return function(): ds.ModelLock?
		-- (The chat page's session or a lane's: only these three are read.)
		local s = session()
		if not s or s.forge_opus_locked ~= true or s.model == nil then
			return nil
		end
		return {
			model = s.model,
			label = s.model_label or "",
			why = ui.t("chat.forge_opus_lock.why", { model = s.model_label or "" }):get(),
		}
	end
end
