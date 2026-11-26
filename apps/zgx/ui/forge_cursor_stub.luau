-- Forge: a device's Cursor (account/forge_cursor, src/forge_cursor.rs),
-- answered here as the host would with no engine. The settings' stub
-- requires it, so Settings → Providers' Cursor settings build headless
-- (tests/forge_cursor_settings.test.luau).
--
-- What was asked, in order, is `forge_cursor_stub_calls`
-- ("name:device:detail" each, the device "" for this one). What the device
-- answers is in states a test sets:
--   forge_cursor_stub.source   { source, overridden }, or false: a device
--                              whose engine has no such setting
--   forge_cursor_stub.cli      { installed, signed_in, email?, pending }, or
--                              false: the same
--   forge_cursor_stub.fail     the word the next save or sign-in fails with
--                              ("" for none)
-- and `ui.command`s change it as the device would on its own:
--   forge_cursor_stub.cursor    Cursor among the agents of the device shown
--   forge_cursor_stub.finished  the sign-in's page finished in the browser
--
-- A sign-in here opens nothing and has no page: only that it was asked for
-- is logged.

local cursor = require("@account/forge_cursor")
local agents = require("@account/agents")

local M = {}

-- (A sign-in under way is asked after sooner than a test would wait.)
cursor.POLL_MS = 20

local calls = ui.state("forge_cursor_stub_calls", {} :: { string })
local source = ui.state("forge_cursor_stub.source", { source = "cli", overridden = false } :: any)
local cli = ui.state("forge_cursor_stub.cli", { installed = true, signed_in = false, pending = false } :: any)
local fail = ui.state("forge_cursor_stub.fail", "")

-- A promise already settled, as the host's settle: `:after` at once.
local function settled(value: any, word: string?): any
	local p = {}
	function p.after(_self: any, ok: ((any) -> ())?, bad: ((any) -> ())?)
		if word then
			if bad then
				bad({ message = word })
			end
		elseif ok then
			ok(value)
		end
	end
	return p
end

-- A change: failed if the next is to, else `value()`.
local function change(value: () -> any): any
	local word = fail:peek()
	if word ~= "" then
		fail:set("")
		return settled(nil, word)
	end
	return settled(value())
end

local answers: { [string]: (arg: any) -> any } = {
	["forge.cursor_source"] = function()
		local now = source:peek()
		return if now then settled(table.clone(now)) else settled(nil, "outdated")
	end,
	["forge.cursor_source_set"] = function(arg: any)
		return change(function()
			local now = table.clone(source:peek() or { source = "cli", overridden = false })
			-- (Held by its environment, the saved choice changes nothing.)
			if not now.overridden then
				now.source = arg.source
			end
			source:set(now)
			return table.clone(now)
		end)
	end,
	["forge.cursor_cli"] = function()
		local now = cli:peek()
		return if now then settled(table.clone(now)) else settled(nil, "outdated")
	end,
	["forge.cursor_cli_sign_in"] = function()
		return change(function()
			local now = table.clone(cli:peek() or { installed = true, signed_in = false, pending = false })
			now.pending = not now.signed_in
			cli:set(now)
			return true
		end)
	end,
}

local stub = cursor :: any
stub.call = function(name: string, arg: any?): any
	local a = (arg or {}) :: any
	calls:push(`{name}:{a.device or ""}:{a.source or ""}`)
	local answer = answers[name]
	return if answer then answer(a) else settled(nil, "failed")
end

ui.command {
	id = "forge_cursor_stub.cursor",
	title = "Cursor among the agents shown",
	run = function()
		local now = table.clone(agents.now:peek())
		local list = table.clone(now.list)
		table.insert(list, {
			id = "cursor",
			name = "Cursor",
			mark = "cursor",
			installed = true,
			can_install = true,
			enabled = true,
			version = "1.0.0",
			installing = false,
			login = "idle",
			accounts = {},
		})
		now.list = list
		agents.now:set(now)
	end,
}
ui.command {
	id = "forge_cursor_stub.finished",
	title = "The CLI's sign-in finished in the browser",
	run = function()
		cli:set({ installed = true, signed_in = true, email = "ada@example.net", pending = false })
	end,
}

return M
