-- What a chat's reply draws a link as (ds/markdown `link_chip`), rather
-- than as a link: one of its agent's skills (a link to its SKILL.md,
-- wherever the agent keeps it: `…/skills/<name>/SKILL.md`, the skill in the
-- chat's list), or a file of its folder. Forge (markdown-chips): a pull
-- request's link stays a link, with a glyph before it in its state's colour
-- once the host knows it (account/forge_pr_links). Nil: a link.
--
--   transcript { link_chip = LinkChips(function() return store.session:peek() end) }

local FileLinks = require("@app/screens/chat/file_links")
local Invocations = require("@app/screens/chat/invocations")
local PrLinks = require("@account/forge_pr_links")

export type Chip = { file: boolean?, skill: string?, pr: string? }

return function(session: () -> any?): (target: string) -> Chip?
	return function(target: string): Chip?
		-- The web's: a pull request's, or a link as it is (never a file or
		-- a skill).
		if string.match(target, "^https?://") then
			local state = PrLinks.state(target)
			return if state then { pr = state } else nil
		end
		local s = session()
		local place: Invocations.Target? = if s and s.id then { chat = s.id, device = s.device } else nil
		local skill = Invocations.skill_of(target, if s then s.harness else nil, place)
		if skill then
			return { skill = skill }
		end
		if FileLinks.chip(target, if s then s.cwd else nil) then
			return { file = true }
		end
		return nil
	end
end
