-- Cursor Cloud, as the host reads it from the engine (src/cursor_cloud.rs):
-- the person's Cursor accounts (API keys the edge keeps; none ever comes back
-- here), and the projects, agents and Grok Bots made on them. Settings → Cloud
-- shows and changes the accounts, the sidebar's Bots section lists the bots
-- (`sessions.bots`, src/sessions.rs) and makes them. Unlike Cloud itself, none
-- of it needs the hosted Cloud to be available.
--
--   cc.now:get()      { phase = "unknown" | "loading" | "ready" | "failed",
--                       accounts, max_accounts?, failure?, busy, add_error? }
--   cc.load()           the accounts, read again
--   cc.connected()      at least one account (tracked)
--   cc.account(slot)    that account (tracked)
--   cc.add(key, label?, done?)   connect a Cursor API key: its first sync
--                       follows; `add_error` says why one didn't take
--   cc.remove(slot)     disconnect an account (its rows leave the sidebar)
--   cc.sync(slot?)      read what an account holds again
--   cc.clear_add_error()
--   cc.models(slot?), cc.environments(slot?)   promises of the catalogs
--   cc.create_project(args), cc.create_agent(args)   promises of what was made
--   cc.create_bot(name, description?, slot?, done?)  make a bot
--   cc.delete_bot(slot, bot, done?)     remove one
--
-- An account: { slot, name, email?, label?, api_key_name?, last_sync_at?,
-- last_error?, projects, agents, bots }. A failure is an outcome word (offline,
-- signed_out, outdated) or the edge's own sentence; `cc.says(failure)` words it.
-- Every call is a field, so a fixture answers in the host's place (`ask_*`).

local auth = require("@account/auth")
local locale = require("@ds/locale")

local M = {}

export type Account = {
	slot: string,
	name: string,
	email: string?,
	label: string?,
	api_key_name: string?,
	last_sync_at: number?,
	last_error: string?,
	projects: number,
	agents: number,
	bots: number,
}
export type Now = {
	phase: string,
	accounts: { Account },
	max_accounts: number?,
	failure: string?,
	-- What an account is doing, by slot: "sync" | "remove".
	busy: { [string]: string },
	-- Why the key last added didn't take.
	add_error: string?,
	adding: boolean,
}

M.now = ui.state("account_cursor_cloud", { phase = "unknown", accounts = {}, busy = {}, adding = false } :: Now)
-- A read still out when the scripts reload never answers these ones (its
-- promise was the old scripts'): asked again from here.
do
	local was = M.now:peek()
	if was.phase == "loading" or was.adding or next(was.busy) ~= nil then
		local next_now = table.clone(was) :: any
		next_now.phase = if #was.accounts > 0 then "ready" else "unknown"
		next_now.adding = false
		next_now.busy = {}
		M.now:set(next_now)
	end
end

local function patch(fields: { [string]: any })
	local next_now = table.clone(M.now:peek()) :: any
	for k, v in fields do
		next_now[k] = v
	end
	M.now:set(next_now)
end

local function busy(slot: string, what: string?)
	local next_busy = table.clone(M.now:peek().busy) :: any
	next_busy[slot] = what
	patch { busy = next_busy }
end

local function word_of(e: any): string
	return if type(e) == "table" and type(e.message) == "string" then e.message else "failed"
end

-- A failure in words for the screen: the host's outcome words, else the edge's
-- sentence as it gave it.
function M.says(failure: string?): string
	if failure == nil or failure == "" or failure == "failed" then
		return locale.s("cursor_cloud.failed")
	elseif failure == "offline" or failure == "signed_out" or failure == "outdated" then
		return locale.s(`cursor_cloud.{failure}`)
	end
	return failure
end

-- Signed in is the account's: the edge answers for no one else.
function M.available(): boolean
	return auth.state:get() == "signed_in"
end

function M.connected(): boolean
	return #M.now:get().accounts > 0
end

function M.account(slot: string?): Account?
	if not slot then
		return nil
	end
	for _, a in M.now:get().accounts do
		if a.slot == slot then
			return a
		end
	end
	return nil
end

local function take(answer: any)
	patch {
		phase = "ready",
		accounts = answer.accounts or {},
		max_accounts = answer.max_accounts,
		failure = nil :: any,
	}
end

function M.ask_accounts(): any
	return ui.call("cursor_cloud.accounts", nil)
end
function M.ask_add(args: { api_key: string, label: string? }): any
	return ui.call("cursor_cloud.add_account", args)
end
function M.ask_remove(slot: string): any
	return ui.call("cursor_cloud.remove_account", { slot = slot })
end
function M.ask_sync(args: { slot: string?, force: boolean? }): any
	return ui.call("cursor_cloud.sync", args)
end

function M.load()
	if M.now:peek().phase == "unknown" or M.now:peek().phase == "failed" then
		patch { phase = "loading" }
	end
	M.ask_accounts():after(take, function(e: any)
		-- (What was known stays: a failed re-read says so beside it.)
		if #M.now:peek().accounts > 0 then
			patch { failure = word_of(e) }
		else
			patch { phase = "failed", failure = word_of(e) }
		end
	end)
end

function M.clear_add_error()
	if M.now:peek().add_error ~= nil then
		patch { add_error = nil :: any }
	end
end

-- Connect `key`: the account is shown as it lands, its rows as the sync does.
-- (`done`: called with whether it took.)
function M.add(key: string, label: string?, done: ((boolean) -> ())?)
	if M.now:peek().adding then
		return
	end
	patch { adding = true, add_error = nil :: any }
	M.ask_add({ api_key = key, label = label }):after(function()
		patch { adding = false }
		M.load()
		if done then
			done(true)
		end
	end, function(e: any)
		patch { adding = false, add_error = word_of(e) }
		if done then
			done(false)
		end
	end)
end

function M.remove(slot: string)
	if M.now:peek().busy[slot] then
		return
	end
	busy(slot, "remove")
	M.ask_remove(slot):after(function()
		busy(slot, nil)
		M.load()
	end, function(e: any)
		busy(slot, nil)
		patch { failure = word_of(e) }
	end)
end

function M.sync(slot: string?)
	local key = slot or "*"
	if M.now:peek().busy[key] then
		return
	end
	busy(key, "sync")
	M.ask_sync({ slot = slot }):after(function()
		busy(key, nil)
		M.load()
	end, function(e: any)
		busy(key, nil)
		patch { failure = word_of(e) }
		M.load()
	end)
end

function M.models(slot: string?): any
	return ui.call("cursor_cloud.models", { slot = slot })
end

function M.environments(slot: string?): any
	return ui.call("cursor_cloud.environments", { slot = slot })
end

function M.create_project(args: { [string]: any }): any
	return ui.call("cursor_cloud.create_project", args)
end

function M.create_agent(args: { [string]: any }): any
	return ui.call("cursor_cloud.create_agent", args)
end

function M.ask_create_bot(args: { name: string, description: string?, slot: string? }): any
	return ui.call("cursor_cloud.create_bot", args)
end
function M.ask_delete_bot(args: { slot: string, bot: string }): any
	return ui.call("cursor_cloud.delete_bot", args)
end

-- (`done`: called with the bot made, or with nil and why it wasn't.)
function M.create_bot(name: string, description: string?, slot: string?, done: ((any?, string?) -> ())?)
	M.ask_create_bot({ name = name, description = description, slot = slot }):after(function(made: any)
		M.load()
		if done then
			done(made.bot, nil)
		end
	end, function(e: any)
		if done then
			done(nil, word_of(e))
		end
	end)
end

function M.delete_bot(slot: string, bot: string, done: ((boolean, string?) -> ())?)
	M.ask_delete_bot({ slot = slot, bot = bot }):after(function()
		M.load()
		if done then
			done(true, nil)
		end
	end, function(e: any)
		if done then
			done(false, word_of(e))
		end
	end)
end

-- Signed out, nothing of the account's Cursor accounts stays for the next one.
function M.forget()
	M.now:set { phase = "unknown", accounts = {}, busy = {}, adding = false }
end

-- Read as the account signs in (the sidebar's Bots section stands on it), and
-- nothing kept once signed out. (Again after a reload that dropped a read.)
local loaded_for = ui.state("account_cursor_cloud_for", "")
ui.effect(function()
	local u = auth.user:get()
	if auth.state:get() == "signed_in" and u then
		if loaded_for:peek() ~= u.id or M.now:peek().phase == "unknown" then
			loaded_for:set(u.id)
			M.load()
		end
	elseif loaded_for:peek() ~= "" then
		loaded_for:set("")
		M.forget()
	end
end)

return M
