-- What an agent's tools need from the person at this Mac (src/agent_tools):
-- the requests waiting on them, as the host publishes them, and the calls
-- that answer one. The host calls go through `M.call`, `M.invoke` and
-- `M.ask`, so a fixture can answer them as the host would
-- (ui/agent_tools_stub.luau).
--
--   tools.secure_inputs:get()   the secrets asked for, oldest first:
--                               { id, chat, label, prompt, env, actions, at,
--                                 host ("" for this device) }
--   tools.provide(request, value)   the value, to the chat's host: a
--                               promise of whether the host took it (false:
--                               the request was no longer waiting). Refused
--                               with "empty", "too_long", "offline",
--                               "signed_out" or "failed"
--   tools.decline(request)      no value: the same promise
--   tools.sleeps:get()          the chats asleep: { id (the chat), wake_at,
--                               slept_at (epoch ms), reason, host }
--   tools.wake(sleep)           its wake brought forward (Wake now): a
--                               promise, refused "offline", "signed_out" or
--                               "failed"
--   tools.computer_use:get()    { pending = { { id, chat, reason, at } },
--                               approved = { chat ids } }: the chats asking
--                               to control this Mac, and those allowed to
--   tools.review_computer_use(request)  the consent window for it: the only
--                               place it can be approved (no plugin and no
--                               template runs there)
--   tools.deny_computer_use(request)    no: a promise, refused "not_here"
--                               (no longer waiting, or the engine wouldn't
--                               take it from this window) or "failed"
--   tools.revoke_computer_use(chat)     an approval taken back: the same
--   tools.open_url:get()        { seq, url, target = "internal" |
--                               "external" | nil, chat? }: the latest page
--                               an agent asked to show (nil before any); a
--                               new `seq` for each request
--   tools.open_outside(url)     `url` in the system browser
--   tools.notify_user:get()     { seq, urgency = "normal" | "high",
--                               chat? }: the latest `notify_user` ping the
--                               host showed as a banner (nil before any); a
--                               new `seq` for each
--   tools.follow(hosts)         the other devices whose engines to listen
--                               to (screens/agent_tools `remote_hosts`)
--   tools.fresh(key)            whether `key` (a request's id) hasn't been
--                               announced yet, in any window: true once
--   tools.announce(title, body, chat?)  a desktop banner that opens `chat`,
--                               unless Settings → Notifications has them off
--
-- A value passed to `provide` is never kept here, logged, or put in a
-- shared or persisted state: it goes to the host call and nowhere else.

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

export type SecureInput = {
	id: string,
	chat: string,
	label: string,
	prompt: string,
	env: string,
	actions: string,
	at: number,
	host: string,
}

M.secure_inputs = ui.shared("fork.secure_input", {} :: { SecureInput })

function M.provide(request: SecureInput, value: string): any
	return M.call("fork.secure_input.answer", { id = request.id, chat = request.chat, host = request.host, secret = value })
end

function M.decline(request: SecureInput): any
	return M.call("fork.secure_input.answer", { id = request.id, chat = request.chat, host = request.host, declined = true })
end

export type Sleep = { id: string, wake_at: number, slept_at: number, reason: string, host: string }

M.sleeps = ui.shared("fork.sleeps", {} :: { Sleep })

function M.wake(sleep: Sleep): any
	return M.call("fork.sleep.wake", { chat = sleep.id, host = sleep.host })
end

export type ComputerRequest = { id: string, chat: string, reason: string, at: number }
export type ComputerUse = { pending: { ComputerRequest }, approved: { string } }

M.computer_use = ui.shared("fork.computer_use", { pending = {}, approved = {} } :: ComputerUse)

function M.review_computer_use(request: ComputerRequest)
	M.invoke("fork.computer_use.review", request.id)
end

function M.deny_computer_use(request: ComputerRequest): any
	return M.call("fork.computer_use.answer", { op = "deny", chat = request.chat, request = request.id })
end

function M.revoke_computer_use(chat: string): any
	return M.call("fork.computer_use.answer", { op = "revoke", chat = chat })
end

export type OpenUrl = { seq: number, url: string, target: ("internal" | "external")?, chat: string? }

M.open_url = ui.shared("fork.open_url", nil :: OpenUrl?)

function M.open_outside(url: string)
	M.invoke("open_url", url)
end

export type Ping = { seq: number, urgency: "normal" | "high", chat: string? }

M.notify_user = ui.shared("fork.notify_user", nil :: Ping?)

function M.follow(hosts: { string })
	M.invoke("fork.agent_tools.follow", hosts)
end

function M.fresh(key: string): boolean
	return M.ask("fork.agent_tools.fresh", key) == true
end

function M.announce(title: string, body: string, chat: string?)
	M.invoke("fork.agent_tools.announce", { title = title, body = body, chat = chat or "" })
end

return M
