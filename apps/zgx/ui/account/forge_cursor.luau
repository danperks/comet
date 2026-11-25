-- Forge (cursor-source, cursor-cli-login): a device's Cursor, as its
-- engine says it (src/forge_cursor.rs): which source its new Cursor chats
-- start on, and its `cursor-agent` CLI's own sign-in. Settings → Providers
-- → Cursor's settings reads them (screens/settings/forge_cursor.luau).
--
-- A device is its id, or nil for this one. The host's calls go through
-- `M.call`, so a fixture can answer as the host would
-- (ui/forge_cursor_stub.luau).
--
--   cursor.source(device)     { source = "sdk" | "cli", overridden }, or nil
--                             until the device answers (and on one whose
--                             engine has no such setting). `overridden`:
--                             its ZERON_CURSOR_SOURCE holds it to `source`
--   cursor.load_source(device)
--   cursor.set_source(device, source, failed?)   saved there; `failed(word)`
--                             if it wasn't ("offline", "failed", …)
--   cursor.cli(device)        { status?, starting, error? }: `status`
--                             { installed, signed_in, email?, pending }, nil
--                             until the device answers; `starting` while a
--                             sign-in is being started; `error`, why the
--                             last one didn't ("not_installed", "no_link",
--                             "offline", "failed", …)
--   cursor.load_cli(device)
--   cursor.sign_in(device)    `cursor-agent login` there, its page opened
--                             in this Mac's browser; the status is asked
--                             again every two seconds, for ten minutes, until
--                             it's signed in or the login is over
--
-- The sign-in's page never comes here: the host opens it itself.

local M = {}

function M.call(name: string, arg: any?): any
	return ui.call(name, arg)
end

export type Source = { source: string, overridden: boolean }
export type Status = { installed: boolean, signed_in: boolean, email: string?, pending: boolean }
export type Cli = { status: Status?, starting: boolean, error: string? }

-- How often a sign-in under way is asked after, and how many times.
M.POLL_MS = 2000
M.POLLS = 300

-- By device ("" for this one).
local sources = ui.state("forge.cursor_sources", {} :: { [string]: Source })
local clis = ui.state("forge.cursor_clis", {} :: { [string]: Cli })
-- Each device's latest sign-in: an older one's answers are dropped.
local runs: { [string]: number } = {}

local NONE: Cli = { starting = false }

local function key_of(device: string?): string
	return device or ""
end

local function arg_of(device: string?): any
	return { device = device }
end

-- Why a call failed, as the host's word.
local function word(err: any): string
	local said = if type(err) == "table" then err.message else err
	return if type(said) == "string" and said ~= "" then said else "failed"
end

local function put_source(key: string, source: Source?)
	sources:set_key({ key }, source)
end

local function put_cli(key: string, change: (now: Cli) -> Cli)
	local all = table.clone(clis:peek())
	all[key] = change(all[key] or NONE)
	clis:set(all)
end

function M.source(device: string?): Source?
	return sources:get()[key_of(device)]
end

function M.load_source(device: string?)
	local key = key_of(device)
	M.call("forge.cursor_source", arg_of(device)):after(function(source: Source)
		put_source(key, source)
	end, function()
		put_source(key, nil)
	end)
end

function M.set_source(device: string?, source: string, failed: ((word: string) -> ())?)
	local key = key_of(device)
	M.call("forge.cursor_source_set", { device = device, source = source }):after(function(saved: Source)
		put_source(key, saved)
	end, function(err: any)
		if failed then
			failed(word(err))
		end
	end)
end

function M.cli(device: string?): Cli
	return clis:get()[key_of(device)] or NONE
end

function M.load_cli(device: string?)
	local key = key_of(device)
	M.call("forge.cursor_cli", arg_of(device)):after(function(status: Status)
		put_cli(key, function(now: Cli): Cli
			-- (A sign-in being started keeps its own word.)
			return { status = status, starting = now.starting, error = if now.starting then now.error else nil }
		end)
	end, function()
		put_cli(key, function(now: Cli): Cli
			return { status = nil, starting = now.starting, error = now.error }
		end)
	end)
end

-- Asks again after a while, until it's signed in or the login is over.
local function poll(device: string?, run: number, left: number)
	local key = key_of(device)
	if left <= 0 then
		return
	end
	ui.after(M.POLL_MS, function()
		if runs[key] ~= run then
			return
		end
		M.call("forge.cursor_cli", arg_of(device)):after(function(status: Status)
			if runs[key] ~= run then
				return
			end
			put_cli(key, function(now: Cli): Cli
				return { status = status, starting = now.starting, error = now.error }
			end)
			if not status.signed_in and status.pending then
				poll(device, run, left - 1)
			end
		end, function()
			-- (Out of reach for a moment: asked again.)
			if runs[key] == run then
				poll(device, run, left - 1)
			end
		end)
	end)
end

function M.sign_in(device: string?)
	local key = key_of(device)
	if (clis:peek()[key] or NONE).starting then
		return
	end
	local run = (runs[key] or 0) + 1
	runs[key] = run
	put_cli(key, function(now: Cli): Cli
		return { status = now.status, starting = true }
	end)
	M.call("forge.cursor_cli_sign_in", arg_of(device)):after(function()
		if runs[key] ~= run then
			return
		end
		put_cli(key, function(now: Cli): Cli
			local status = if now.status then table.clone(now.status) else { installed = true, signed_in = false, pending = false }
			status.pending = true
			return { status = status, starting = false }
		end)
		poll(device, run, M.POLLS)
	end, function(err: any)
		if runs[key] ~= run then
			return
		end
		put_cli(key, function(now: Cli): Cli
			return { status = now.status, starting = false, error = word(err) }
		end)
	end)
end

return M
