-- Your MCP servers, as this device's engine keeps them (src/mcp_servers.rs):
-- a local command, a network URL, or a remote that signs in with OAuth,
-- handed to ACP agents on their next session. Settings → MCP shows and
-- changes them (screens/settings/mcp.luau). The host calls go through
-- `M.call`, so a fixture can answer them as the host would
-- (ui/mcp_stub.luau).
--
--   mcp.servers:get()     the servers, in the engine's order: { id, name,
--                         enabled, kind ("local" | "network" | "oauth"),
--                         command?, args, cwd?, env_names, url?,
--                         header_names, transport ("streamable-http" |
--                         "sse"), status ("off" | "connecting" | "connected"
--                         | "error" | "needs-auth"), tools?, error?, has_env,
--                         has_headers, has_bearer, oauth ("not-applicable" |
--                         "signed-out" | "connected" | "expired"), icon? }
--   mcp.phase:get()       "loading" | "ready" | "offline" | "outdated" (an
--                         engine without MCP settings) | "failed"
--                         (`mcp.failure`: the engine's words)
--   mcp.refreshing:get()  the server being connected to again ("" none: one
--                         at a time)
--   mcp.waiting:get()     the servers whose sign-in is out in the browser,
--                         by id
--   mcp.load()            the list, asked for again
--   mcp.save(draft, ok, bad)       a server added (no `id`) or changed:
--                         `ok(server)`. `draft` is the editor's text as
--                         typed (src/mcp_servers.rs `fork.mcp.save`)
--   mcp.set_enabled(id, on, bad, ok)   on or off: `ok(server)`
--   mcp.remove(id, ok, bad)        the server and what it saved, gone
--   mcp.refresh(id, bad)  connected to again, its tools counted: false when
--                         another refresh is under way (nothing asked)
--   mcp.sign_in(id, ok, bad)       the browser sign-in, waited for:
--                         `ok(error?)` once it lands (`error`: signed in,
--                         but connecting after failed, in the server's
--                         words)
--   mcp.sign_out(id, ok, bad)      its sign-in revoked and forgotten
--   mcp.import(ok, bad)   `~/.cursor/mcp.json` and `~/.claude.json`'s
--                         servers copied in: `ok(n)`, how many were new
--   mcp.standing(server, waiting, refreshing)   how a row says it stands
--   mcp.word(err)         a failure's word, or the engine's own words
--
-- `bad(word)` is an outcome word (offline, outdated, invalid, url_invalid,
-- url_https, timed_out…) or what the engine or the server said.
--
-- A typed secret (an env value, a header, a token) passes through `save`'s
-- draft to the host call and nowhere else: it is never kept here, logged,
-- or put in a state. A server only names what it has saved.

local M = {}

export type Server = {
	id: string,
	name: string,
	enabled: boolean,
	kind: string,
	command: string?,
	args: { string },
	cwd: string?,
	env_names: { string },
	url: string?,
	header_names: { string },
	transport: string,
	status: string,
	tools: number?,
	error: string?,
	has_env: boolean,
	has_headers: boolean,
	has_bearer: boolean,
	oauth: string,
	icon: string?,
}

-- What the editor sends: its fields as typed (the host parses them).
export type Draft = {
	id: string?,
	kind: string,
	enabled: boolean?,
	name: string,
	command: string?,
	args: string?,
	cwd: string?,
	env: string?,
	url: string?,
	transport: string?,
	headers: string?,
	bearer: string?,
}

function M.call(name: string, arg: any?): any
	return ui.call(name, arg)
end

M.servers = ui.state("fork_mcp_servers", {} :: { Server })
M.phase = ui.state("fork_mcp_phase", "loading")
M.failure = ui.state("fork_mcp_failure", "")
M.refreshing = ui.state("fork_mcp_refreshing", "")
M.waiting = ui.state("fork_mcp_waiting", {} :: { [string]: boolean })

-- A failure's word (the host's), or what the engine or a server said.
function M.word(err: any): string
	if type(err) == "string" then
		return err
	elseif type(err) == "table" or type(err) == "userdata" then
		return err.message or ""
	end
	return ""
end

function M.find(id: string): Server?
	for _, s in M.servers:peek() do
		if s.id == id then
			return s
		end
	end
	return nil
end

-- One server as the engine now has it: in its place, or (new) at the end.
local function patch(server: Server)
	local list = table.clone(M.servers:peek())
	for i, s in list do
		if s.id == server.id then
			list[i] = server
			M.servers:set(list)
			return
		end
	end
	table.insert(list, server)
	M.servers:set(list)
end

local function drop(id: string)
	local list = {}
	for _, s in M.servers:peek() do
		if s.id ~= id then
			table.insert(list, s)
		end
	end
	M.servers:set(list)
end

-- The list, asked for again: the engine's cached state, nothing probed. A
-- list already shown stays while it comes, and stays if it doesn't.
function M.load()
	if M.phase:peek() ~= "ready" then
		M.phase:set("loading")
	end
	M.call("fork.mcp.list"):after(function(reply: any)
		ui.batch(function()
			M.servers:set(reply.servers or {})
			M.phase:set("ready")
		end)
	end, function(err: any)
		if M.phase:peek() == "ready" then
			return
		end
		local word = M.word(err)
		ui.batch(function()
			if word == "offline" or word == "outdated" then
				M.phase:set(word)
			else
				M.failure:set(word)
				M.phase:set("failed")
			end
		end)
	end)
end

function M.save(draft: Draft, ok: ((server: Server) -> ())?, bad: ((word: string) -> ())?)
	M.call("fork.mcp.save", draft):after(function(server: Server)
		patch(server)
		if ok then
			ok(server)
		end
	end, function(err: any)
		if bad then
			bad(M.word(err))
		end
	end)
end

function M.set_enabled(id: string, on: boolean, bad: ((word: string) -> ())?, ok: ((server: Server) -> ())?)
	M.call("fork.mcp.set_enabled", { id = id, enabled = on }):after(function(server: Server)
		patch(server)
		if ok then
			ok(server)
		end
	end, function(err: any)
		if bad then
			bad(M.word(err))
		end
	end)
end

function M.remove(id: string, ok: (() -> ())?, bad: ((word: string) -> ())?)
	M.call("fork.mcp.remove", id):after(function()
		drop(id)
		if ok then
			ok()
		end
	end, function(err: any)
		if bad then
			bad(M.word(err))
		end
	end)
end

-- Connected to again: its status, tools and mark as they are now, in its
-- row. One at a time (the host holds each at least half a second, so it
-- reads as a refresh even when the answer is instant).
function M.refresh(id: string, bad: ((word: string) -> ())?): boolean
	if M.refreshing:peek() ~= "" then
		return false
	end
	M.refreshing:set(id)
	M.call("fork.mcp.refresh", id):after(function(server: Server?)
		M.refreshing:set("")
		if server then
			patch(server)
		else
			M.load()
		end
	end, function(err: any)
		M.refreshing:set("")
		M.load()
		if bad then
			bad(M.word(err))
		end
	end)
	return true
end

local function set_waiting(id: string, on: boolean)
	M.waiting:set_key(id, if on then true else nil)
end

-- The browser sign-in: the page opened, then waited for (the host asks the
-- engine until it lands, fails or times out). Started again for the same
-- server, the earlier wait gives way ("superseded": the new one's to end).
function M.sign_in(id: string, ok: ((error: string?) -> ())?, bad: ((word: string) -> ())?)
	set_waiting(id, true)
	M.call("fork.mcp.sign_in", id):after(function(reply: any)
		set_waiting(id, false)
		if reply and reply.server then
			patch(reply.server)
		else
			M.load()
		end
		if ok then
			ok(reply and reply.error)
		end
	end, function(err: any)
		local word = M.word(err)
		if word == "superseded" then
			return
		end
		set_waiting(id, false)
		if bad then
			bad(word)
		end
	end)
end

function M.sign_out(id: string, ok: (() -> ())?, bad: ((word: string) -> ())?)
	M.call("fork.mcp.sign_out", id):after(function(server: Server)
		patch(server)
		if ok then
			ok()
		end
	end, function(err: any)
		if bad then
			bad(M.word(err))
		end
	end)
end

function M.import(ok: ((n: number) -> ())?, bad: ((word: string) -> ())?)
	M.call("fork.mcp.import"):after(function(reply: any)
		ui.batch(function()
			M.servers:set(reply.servers or {})
			M.phase:set("ready")
		end)
		if ok then
			ok(reply.imported or 0)
		end
	end, function(err: any)
		if bad then
			bad(M.word(err))
		end
	end)
end

-- How a row says its server stands. A sign-in under way wins over a refresh
-- (the connect after a fresh sign-in is the server connecting for the first
-- time, not a re-check), and either over what the engine last saw; a server
-- that's off says so whatever it was when it was last on.
function M.standing(server: Server, waiting: boolean, refreshing: boolean): string
	if waiting then
		return "connecting"
	elseif refreshing then
		return "refreshing"
	elseif not server.enabled then
		return "off"
	end
	return server.status
end

-- Whether a row offers Sign in (an OAuth server not signed in) or Sign out.
function M.signed_in(server: Server): boolean
	return server.kind == "oauth" and server.oauth == "connected"
end

return M
