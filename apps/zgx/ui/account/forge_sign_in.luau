-- Forge (cursor-auth-errors): a chat's agent signed in from its transcript
-- (src/forge_sign_in.rs). A run refused because its agent is signed out
-- shows a card there (screens/chat/forge_sign_in.luau); this is what the
-- card reads and asks. The host's calls go through `M.call`, `M.invoke`
-- and `M.ask`, so a fixture can answer as the host would
-- (ui/forge_sign_in_stub.luau).
--
--   sign_in.flow(chat)     { step = "waiting" | "done" | "failed", page,
--                          code?, why? }, or nil while there's none (the
--                          card offers Sign in). `page`: its page is known,
--                          to open again; `code`: a device code the page
--                          asks to check; `why` it failed ("start", "lost",
--                          "offline", "timeout", "failed")
--   sign_in.subject(chat)  { harness, name, mark?, place = "here" | "cloud"
--                          | "device", device? }: whose login, and where
--                          (`device`: that other device's id); nil for a
--                          chat the engine hasn't listed
--   sign_in.start(chat)    the login, on the chat's device, its page opened
--                          in this Mac's browser: a promise of "done",
--                          "cancelled" or "settings" (a login that asks for
--                          a pasted code: Settings → Providers takes it)
--   sign_in.reopen(chat)   its page again
--   sign_in.cancel(chat)   given up
--
-- The page's address never comes here: the host opens it itself.

local M = {}

function M.call(name: string, arg: any?): any
	return ui.call(name, arg)
end

function M.invoke(name: string, arg: any?)
	ui.invoke(name, arg)
end

function M.ask(name: string, arg: any?): any
	return ui.call_sync(name, arg)
end

export type Flow = { step: string, page: boolean, code: string?, why: string? }
export type Subject = { harness: string, name: string, mark: string?, place: string, device: string? }

M.flows = ui.shared("forge.sign_in", {} :: { [string]: Flow })

function M.flow(chat: string): Flow?
	return M.flows:get()[chat]
end

function M.subject(chat: string): Subject?
	local ok, subject = pcall(M.ask, "forge.sign_in_subject", chat)
	return if ok and type(subject) == "table" then subject else nil
end

function M.start(chat: string): any
	return M.call("forge.sign_in_start", chat)
end

function M.reopen(chat: string)
	M.call("forge.sign_in_reopen", chat):after(function() end, function() end)
end

function M.cancel(chat: string)
	M.invoke("forge.sign_in_cancel", chat)
end

return M
