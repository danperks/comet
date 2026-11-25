-- Your MCP servers' host calls (account/mcp, src/mcp_servers.rs), answered
-- here as the host and its engine would: a list kept here, changed as the
-- engine changes its own. ui/mcp_fixture.luau requires it; the tests drive
-- it (tests/settings_mcp.test.luau).
--
-- What was asked, in order, is `mcp_stub_calls` ("name" or "name:detail"
-- each). A secret is never written there: `fork.mcp.save` logs how long
-- each typed secret was ("…:env=17:headers=0:bearer=9"), and keeps the
-- draft itself only in `mcp_stub_last_draft`, for a test to see it reached
-- the host whole (the one place a fixture holds what the app never does).
--
--   mcp_stub.servers    "some" (a local one connected, a network one that
--                       failed, an OAuth one to sign in to, one signed in
--                       and off) or "none": the list as a visit starts
--   mcp_stub.list       how `fork.mcp.list` answers: "ok", "wait" (never),
--                       or a word it fails with ("offline", "outdated",
--                       or the engine's words)
--   mcp_stub.answer     the word the next change fails with ("ok": it
--                       goes), then "ok" again
--   mcp_stub.refresh    "ok", or "wait": held until `mcp_stub.refreshed`
--   mcp_stub.sign_in    "lands" (at once), "wait" (until
--                       `mcp_stub.sign_in_lands` or
--                       `mcp_stub.sign_in_fails`), "timed_out", or
--                       "connect_fails" (signed in, the connect after
--                       refused)
--   mcp_stub.import     how many servers an import finds new (0, 1, 2)

local mcp = require("@account/mcp")

local M = {}

local calls = ui.state("mcp_stub_calls", {} :: { string })
local last_draft = ui.state("mcp_stub_last_draft", nil :: any)
local servers_mode = ui.state("mcp_stub.servers", "some")
local list_mode = ui.state("mcp_stub.list", "ok")
local answer = ui.state("mcp_stub.answer", "ok")
local refresh_mode = ui.state("mcp_stub.refresh", "ok")
local sign_in_mode = ui.state("mcp_stub.sign_in", "lands")
local import_count = ui.state("mcp_stub.import", 2)

local function some(): { mcp.Server }
	return {
		{
			id = "m-github",
			name = "GitHub",
			enabled = true,
			kind = "local",
			command = "npx",
			args = { "-y", "@modelcontextprotocol/server-github" },
			env_names = { "GITHUB_TOKEN" },
			header_names = {},
			transport = "streamable-http",
			status = "connected",
			tools = 26,
			has_env = true,
			has_headers = false,
			has_bearer = false,
			oauth = "not-applicable",
		},
		{
			id = "m-search",
			name = "Search",
			enabled = true,
			kind = "network",
			url = "https://search.example.com/mcp",
			args = {},
			env_names = {},
			header_names = { "X-Api-Key" },
			transport = "sse",
			status = "error",
			error = "connection refused",
			has_env = false,
			has_headers = true,
			has_bearer = true,
			oauth = "not-applicable",
		},
		{
			id = "m-linear",
			name = "Linear",
			enabled = true,
			kind = "oauth",
			url = "https://mcp.linear.app/mcp",
			args = {},
			env_names = {},
			header_names = {},
			transport = "streamable-http",
			status = "needs-auth",
			has_env = false,
			has_headers = false,
			has_bearer = false,
			oauth = "signed-out",
		},
		{
			id = "m-notion",
			name = "Notion",
			enabled = false,
			kind = "oauth",
			url = "https://mcp.notion.com/mcp",
			args = {},
			env_names = {},
			header_names = {},
			transport = "streamable-http",
			status = "off",
			tools = 1,
			has_env = false,
			has_headers = false,
			has_bearer = false,
			oauth = "connected",
		},
	}
end

-- The engine's list. (Made as it's first asked for, so a test's
-- `mcp_stub.servers` set before the page opens is what it starts from.)
local list: { mcp.Server }? = nil
local function servers(): { mcp.Server }
	if not list then
		list = if servers_mode:peek() == "none" then {} else some()
	end
	return list :: { mcp.Server }
end
local next_id = 1

local function log(entry: string)
	calls:push(entry)
end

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

-- One held until something settles it (a refresh under way, a sign-in out
-- in the browser).
type Held = { ok: ((any) -> ())?, bad: ((any) -> ())? }
local function held(into: { [string]: Held }, id: string): any
	local p = {}
	function p.after(_self: any, ok: ((any) -> ())?, bad: ((any) -> ())?)
		into[id] = { ok = ok, bad = bad }
	end
	return p
end
local refreshes: { [string]: Held } = {}
local sign_ins: { [string]: Held } = {}

local function find(id: string): (mcp.Server?, number)
	for i, s in servers() do
		if s.id == id then
			return s, i
		end
	end
	return nil, 0
end

-- A copy, as each answer from the host is its own.
local function copy(s: mcp.Server): mcp.Server
	local c = table.clone(s)
	c.args = table.clone(s.args)
	c.env_names = table.clone(s.env_names)
	c.header_names = table.clone(s.header_names)
	return c
end
local function all(): { mcp.Server }
	local out = {}
	for _, s in servers() do
		table.insert(out, copy(s))
	end
	return out
end

-- The word a change fails with this once, if a test asked for one.
local function refused(): string?
	local word = answer:peek()
	if word == "ok" then
		return nil
	end
	answer:set("ok")
	return word
end

local function trimmed(s: string?): string
	return string.match(s or "", "^%s*(.-)%s*$") or ""
end

local function lines(text: string?): { string }
	local out = {}
	for line in string.gmatch(text or "", "[^\n]+") do
		local t = trimmed(line)
		if t ~= "" then
			table.insert(out, t)
		end
	end
	return out
end

-- The names in `name<sep>value` lines, added to those saved (a patch merges).
local function names(saved: { string }, text: string?, sep: string): { string }
	local out = table.clone(saved)
	for _, line in lines(text) do
		local at = string.find(line, sep, 1, true)
		local name = if at then trimmed(string.sub(line, 1, at - 1)) else ""
		if name ~= "" and not table.find(out, name) then
			table.insert(out, name)
		end
	end
	table.sort(out)
	return out
end

-- A draft as the host and the engine take it: the server it makes, or the
-- word it's refused with (src/mcp_servers.rs `problem`).
local function upsert(d: mcp.Draft): (mcp.Server?, string?)
	local name = trimmed(d.name)
	if name == "" then
		return nil, "name_required"
	end
	local was = if d.id then (find(d.id)) else nil
	if d.id and not was then
		return nil, "server not found"
	end
	local s: mcp.Server = if was
		then was
		else {
			id = `m-new-{next_id}`,
			name = name,
			enabled = true,
			kind = d.kind,
			args = {},
			env_names = {},
			header_names = {},
			transport = "streamable-http",
			status = if d.kind == "oauth" then "needs-auth" else "off",
			has_env = false,
			has_headers = false,
			has_bearer = false,
			oauth = if d.kind == "oauth" then "signed-out" else "not-applicable",
		}
	if d.kind == "local" then
		local command = trimmed(d.command)
		if command == "" then
			return nil, "command_required"
		end
		s.command = command
		s.args = lines(d.args)
		local cwd = trimmed(d.cwd)
		s.cwd = if cwd ~= "" then cwd else nil
		s.env_names = names(s.env_names, d.env, "=")
		s.has_env = #s.env_names > 0
	else
		local url = trimmed(d.url)
		if url == "" then
			return nil, "url_required"
		elseif not (string.match(url, "^https?://[^/%s]+")) then
			return nil, "url_invalid"
		elseif d.kind == "oauth" and string.match(url, "^http://") and not string.match(url, "^http://localhost") then
			return nil, "url_https"
		end
		s.url = url
		s.transport = if d.transport == "sse" then "sse" else "streamable-http"
		s.header_names = names(s.header_names, d.headers, ":")
		s.has_headers = #s.header_names > 0
		if d.kind == "network" and trimmed(d.bearer) ~= "" then
			s.has_bearer = true
		end
	end
	s.name = name
	if d.enabled == false then
		s.enabled = false
	end
	if not was then
		next_id += 1
		table.insert(servers(), s)
	end
	return s, nil
end

-- A server connected to: how it stands after (the stub's servers always
-- answer, with three tools).
local function connect(s: mcp.Server)
	if s.kind == "oauth" and s.oauth ~= "connected" then
		s.status = "needs-auth"
		return
	end
	s.status = if s.enabled then "connected" else "off"
	s.tools = 3
	s.error = nil
end

local function signed_in(s: mcp.Server)
	s.oauth = "connected"
	connect(s)
end

local stub = mcp :: any

stub.call = function(name: string, arg: any?): any
	if name == "fork.mcp.list" then
		log(name)
		local mode = list_mode:peek()
		if mode == "wait" then
			return held({}, "list")
		elseif mode ~= "ok" then
			return settled(nil, mode)
		end
		return settled({ servers = all() })
	elseif name == "fork.mcp.save" then
		local d = arg :: mcp.Draft
		log(`{name}:{d.id or "new"}:{d.kind}:{trimmed(d.name)}:env={#(d.env or "")}:headers={#(d.headers or "")}:bearer={#(d.bearer or "")}`)
		last_draft:set(table.clone(d :: any))
		local word = refused()
		if word then
			return settled(nil, word)
		end
		local s, problem = upsert(d)
		if not s then
			return settled(nil, problem)
		end
		return settled(copy(s))
	elseif name == "fork.mcp.set_enabled" then
		local a = arg :: any
		log(`{name}:{a.id}:{a.enabled}`)
		local word = refused()
		local s = find(a.id)
		if word or not s then
			return settled(nil, word or "server not found")
		end
		-- (As the engine: turned on, it's "off" still until it's asked.)
		s.enabled = a.enabled
		s.status = if a.enabled and s.kind == "oauth" and s.oauth ~= "connected" then "needs-auth" else "off"
		return settled(copy(s))
	elseif name == "fork.mcp.remove" then
		local id = arg :: string
		log(`{name}:{id}`)
		local word = refused()
		local s, at = find(id)
		if word or not s then
			return settled(nil, word or "server not found")
		end
		table.remove(servers(), at)
		return settled(true)
	elseif name == "fork.mcp.refresh" then
		local id = arg :: string
		log(`{name}:{id}`)
		local word = refused()
		local s = find(id)
		if word or not s then
			return settled(nil, word or "server not found")
		end
		if refresh_mode:peek() == "wait" then
			return held(refreshes, id)
		end
		connect(s)
		return settled(copy(s))
	elseif name == "fork.mcp.sign_in" then
		local id = arg :: string
		log(`{name}:{id}`)
		local word = refused()
		local s = find(id)
		if word or not s then
			return settled(nil, word or "server not found")
		end
		local mode = sign_in_mode:peek()
		if mode == "wait" then
			-- (Started again: the wait before it gives way.)
			local before = sign_ins[id]
			if before and before.bad then
				before.bad({ message = "superseded" })
			end
			return held(sign_ins, id)
		elseif mode == "timed_out" then
			return settled(nil, "timed_out")
		elseif mode == "connect_fails" then
			s.oauth = "connected"
			s.status = "error"
			s.error = "tools/list failed"
			return settled({ error = "tools/list failed" })
		end
		signed_in(s)
		return settled({ server = copy(s) })
	elseif name == "fork.mcp.sign_out" then
		local id = arg :: string
		log(`{name}:{id}`)
		local word = refused()
		local s = find(id)
		if word or not s then
			return settled(nil, word or "server not found")
		end
		s.oauth = "signed-out"
		s.status = if s.enabled then "needs-auth" else "off"
		s.tools = nil
		return settled(copy(s))
	elseif name == "fork.mcp.import" then
		log(name)
		local word = refused()
		if word then
			return settled(nil, word)
		end
		local n = import_count:peek()
		for i = 1, n do
			local s = upsert({ kind = "local", name = `Imported {next_id}`, command = "uvx", args = `server-{i}` })
			assert(s)
		end
		-- (Found once: an import again finds nothing new.)
		import_count:set(0)
		return settled({ imported = n, servers = all() })
	end
	error(`mcp_stub: no answer for {name}`)
end

-- What a held call was waiting for arrives.
ui.command {
	id = "mcp_stub.refreshed",
	title = "MCP stub: the refresh under way answers",
	run = function()
		for id, h in refreshes do
			refreshes[id] = nil
			local s = find(id)
			if s then
				connect(s)
				if h.ok then
					h.ok(copy(s))
				end
			end
		end
	end,
}
ui.command {
	id = "mcp_stub.sign_in_lands",
	title = "MCP stub: the browser sign-in lands",
	run = function()
		for id, h in sign_ins do
			sign_ins[id] = nil
			local s = find(id)
			if s then
				signed_in(s)
				if h.ok then
					h.ok({ server = copy(s) })
				end
			end
		end
	end,
}
ui.command {
	id = "mcp_stub.sign_in_fails",
	title = "MCP stub: the browser sign-in is refused",
	run = function()
		for id, h in sign_ins do
			sign_ins[id] = nil
			if h.bad then
				h.bad({ message = "access_denied" })
			end
		end
	end,
}

return M
