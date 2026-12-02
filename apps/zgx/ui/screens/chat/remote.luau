-- Chats that run on a service's side, not an engine's: Cursor Cloud's agents
-- and Grok Bots (src/chat/cursor_cloud.rs). Nothing of the local machine is
-- theirs, so the chat page leaves out what works on one: the panel's Files,
-- Git and Terminal tabs, the place a chat works (device, worktree, branch)
-- and the local agent and model picker. What's left is the conversation, its
-- composer, and a link to the chat's page in Cursor.
--
--   remote.session(s)   whether a session as the host publishes it
--                       (`chat.session`: `remote_only`, `provider`) is one
--   remote.id(id)       whether a chat's id is one (`cursor-agent:…`,
--                       `cursor-bot:…`), for where only the id is at hand
--   remote.url(s)       its page in Cursor (`cursor_url`), where it has one

local M = {}

-- Providers the host names (crates/proto cursor_cloud: PROVIDER, BOT_PROVIDER).
local PROVIDERS = { ["cursor-cloud"] = true, ["cursor-grokbot"] = true }

function M.session(s: any): boolean
	if type(s) ~= "table" then
		return false
	end
	return s.remote_only == true or PROVIDERS[s.provider] == true
end

function M.id(id: string?): boolean
	return type(id) == "string" and (string.sub(id, 1, 13) == "cursor-agent:" or string.sub(id, 1, 11) == "cursor-bot:")
end

function M.url(s: any): string?
	if type(s) == "table" and type(s.cursor_url) == "string" and s.cursor_url ~= "" then
		return s.cursor_url
	end
	return nil
end

return M
