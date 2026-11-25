-- Settings → MCP servers (screens/settings/mcp.luau, the GPUI app's
-- crates/ui settings/mcp.rs): your servers listed as the engine has them,
-- one added of each kind, edited (a blank secret keeps what's saved),
-- turned on and off, connected to again, signed in to and out of, removed
-- after a confirm, and imported. And where a typed secret goes: to the host
-- with Save, and into no named state. On the shell in ui/mcp_fixture.luau,
-- the host's calls answered by ui/mcp_stub.luau.

local PAGE = "#settings-page"
local NAV = "#settings-nav"
local LIST = "#setting-mcp"

local function open(set: { [string]: any }?): any
	local app = mount("mcp_fixture.luau")
	app:resize(1200, 900)
	app:frames(30)
	app:command("settings_stub.sign_in")
	for name, value in set or {} do
		app:set_state(name, value)
	end
	app:command("shell.settings")
	app:frames(20)
	app:click(`{NAV} >> role:tab "MCP servers"`)
	app:frames(30)
	return app
end

local function shows(app: any, scope: string, text: string): boolean
	return app:has(scope) and app:tree(scope):find(text, 1, true) ~= nil
end

-- What was asked of the host, in order.
local function calls(app: any): { string }
	return (app:state("mcp_stub_calls") :: any) or {}
end
local function asked(app: any, entry: string): boolean
	return table.find(calls(app), entry) ~= nil
end
local function times(app: any, prefix: string): number
	local n = 0
	for _, c in calls(app) do
		if string.sub(c, 1, #prefix) == prefix then
			n += 1
		end
	end
	return n
end

-- Whether a toast with this title is up.
local function toasted(app: any, title: string): boolean
	for _, t in (app:state("ds_toasts") :: any) or {} do
		if t.title == title then
			return true
		end
	end
	return false
end

-- A row's ⋯ opened, its menu settled.
local function menu(app: any, name: string)
	app:click(`{PAGE} >> role:button "More for {name}"`)
	expect(app:wait('role:menu >> role:button "Edit"', { timeout_ms = 15000 })).to_be(true)
	app:wait('"nothing"', { timeout_ms = 400 })
end
local function choose(app: any, name: string, item: string)
	menu(app, name)
	app:click(`role:menu >> role:button "{item}"`)
	app:frames(30)
end

local function field(name: string): string
	return `{PAGE} >> role:textbox "{name}"`
end

-- Add server, then a kind: its editor.
local function new(app: any, kind: string)
	app:click(`{PAGE} >> role:button "Add server"`)
	app:frames(30)
	app:click(`{PAGE} >> role:button "{kind}"`)
	app:frames(30)
end

local function save(app: any)
	app:click(`{PAGE} >> role:button "Save"`)
	app:frames(40)
end

-- Anything a state holds, as text (to look for what must not be there).
local function flat(v: any, seen: { [any]: boolean }?): string
	if type(v) ~= "table" then
		return tostring(v)
	end
	local s = seen or {}
	if s[v] then
		return ""
	end
	s[v] = true
	local out = {}
	for k, x in v do
		table.insert(out, `{tostring(k)}={flat(x, s)}`)
	end
	return table.concat(out, " ")
end

-- Every named state the page, its store and the toasts keep, and what the
-- stubs log.
local NAMED = {
	"fork_mcp_servers",
	"fork_mcp_phase",
	"fork_mcp_failure",
	"fork_mcp_refreshing",
	"fork_mcp_waiting",
	"fork_mcp_view",
	"fork_mcp_editing",
	"fork_mcp_problem",
	"fork_mcp_importing",
	"fork_mcp_removing",
	"fork_mcp_removing_name",
	"ds_toasts",
	"mcp_stub_calls",
	"calls",
	"settings_stub_calls",
}
local function kept(app: any): string
	local out = {}
	for _, name in NAMED do
		table.insert(out, flat(app:state(name)))
	end
	return table.concat(out, "\n")
end

-- The list ────────────────────────────────────────────────────────────────

test("MCP: each server says how it stands, its kind, its tools and what went wrong", function()
	local app = open()
	expect(app:has(`{PAGE} >> role:heading "MCP servers"`)).to_be(true)
	-- (The page says which agents get these, and that secrets stay here.)
	expect(shows(app, PAGE, "Handed to ACP agents (Devin, Grok, Hermes, Pi, Antigravity)")).to_be(true)
	expect(shows(app, LIST, "Connected · Local · 26 tools")).to_be(true)
	expect(shows(app, LIST, "Error · Network")).to_be(true)
	expect(shows(app, LIST, "connection refused")).to_be(true)
	-- An OAuth server not signed in asks for it; one that's off says Off,
	-- whatever it was (and one tool is "1 tool").
	expect(shows(app, LIST, "Sign in · OAuth")).to_be(true)
	expect(shows(app, LIST, "Off · OAuth · 1 tool")).to_be(true)
	expect(app:has(`{LIST} >> role:button "Sign in to Linear"`)).to_be(true)
	expect(app:has(`{LIST} >> role:button "Sign in to Notion"`)).to_be(false)
	expect(app:tree(`{LIST} >> role:switch "Use GitHub"`)).to_contain(" checked")
	expect(app:tree(`{LIST} >> role:switch "Use Notion"`)).to_contain("unchecked")
	-- Listed once (the engine's cached state: nothing is probed to show it).
	expect(calls(app)).to_equal({ "fork.mcp.list" })
	-- Sign out is only a signed-in OAuth server's.
	menu(app, "Linear")
	expect(app:has('role:menu >> role:button "Sign out"')).to_be(false)
	app:key("Escape")
	app:frames(40)
	menu(app, "GitHub")
	expect(app:has('role:menu >> role:button "Sign out"')).to_be(false)
	app:key("Escape")
	app:frames(40)
	menu(app, "Notion")
	expect(app:has('role:menu >> role:button "Sign out"')).to_be(true)
end)

test("MCP: loading, none, no engine, an old engine and a failure each say so", function()
	local app = open({ ["mcp_stub.list"] = "wait" })
	expect(app:has(`{LIST} >> "Loading…"`)).to_be(true)

	app = open({ ["mcp_stub.servers"] = "none" })
	expect(shows(app, LIST, "No MCP servers yet")).to_be(true)
	expect(shows(app, LIST, "Add a local command, a network URL, or an OAuth remote.")).to_be(true)

	app = open({ ["mcp_stub.list"] = "offline" })
	expect(shows(app, LIST, "Can't show your MCP servers")).to_be(true)
	expect(shows(app, LIST, "Zeron isn't running on this computer.")).to_be(true)

	app = open({ ["mcp_stub.list"] = "outdated" })
	expect(shows(app, LIST, "Update Zeron on this computer to change this.")).to_be(true)

	-- The engine's own words, and a way to ask again.
	app = open({ ["mcp_stub.list"] = "mcp-servers.json: expected a list" })
	expect(shows(app, LIST, "mcp-servers.json: expected a list")).to_be(true)
	app:set_state("mcp_stub.list", "ok")
	app:click(`{LIST} >> role:button "Try again"`)
	app:frames(30)
	expect(shows(app, LIST, "Connected · Local · 26 tools")).to_be(true)
end)

-- Adding ──────────────────────────────────────────────────────────────────

test("MCP: Add server asks which kind, each saying what it is", function()
	local app = open()
	app:click(`{PAGE} >> role:button "Add server"`)
	app:frames(30)
	expect(app:has(`{PAGE} >> role:heading "New server"`)).to_be(true)
	expect(shows(app, PAGE, "A command on this machine (stdio).")).to_be(true)
	expect(shows(app, PAGE, "A remote HTTP, SSE, or streamable URL.")).to_be(true)
	expect(shows(app, PAGE, "A remote server that requires login.")).to_be(true)
	-- The way back.
	app:click(`{PAGE} >> role:button "Back to MCP servers"`)
	app:frames(30)
	expect(app:has(`{PAGE} >> role:button "Add server"`)).to_be(true)
	expect(times(app, "fork.mcp.save")).to_be(0)
end)

test("MCP: a local server is added with its command, arguments and environment, then connected to", function()
	local app = open()
	new(app, "Local")
	expect(app:has(`{PAGE} >> role:heading "New Local server"`)).to_be(true)
	-- Nothing to save until it has a name and a command.
	expect(app:tree(`{PAGE} >> role:button "Save"`)).to_contain("disabled")
	app:fill(field("Name"), "Files")
	expect(app:tree(`{PAGE} >> role:button "Save"`)).to_contain("disabled")
	app:fill(field("Command"), "npx")
	app:fill(field("Arguments"), "-y\n@modelcontextprotocol/server-filesystem")
	app:fill(field("Working directory"), "/work/atlas")
	app:fill(field("Environment"), "FILES_TOKEN=tok_local_4242")
	app:frames(5)
	save(app)
	-- Back at the list, its row there, asked at once how it stands.
	expect(app:has(`{PAGE} >> role:button "Add server"`)).to_be(true)
	expect(shows(app, LIST, "Files")).to_be(true)
	expect(asked(app, "fork.mcp.save:new:local:Files:env=26:headers=0:bearer=0")).to_be(true)
	expect(asked(app, "fork.mcp.refresh:m-new-1")).to_be(true)
	expect(shows(app, LIST, "Connected · Local · 3 tools")).to_be(true)
	-- The host got the fields as typed.
	local draft = app:state("mcp_stub_last_draft") :: any
	expect(draft.kind).to_be("local")
	expect(draft.id).to_be_nil()
	expect(draft.command).to_be("npx")
	expect(draft.args).to_be("-y\n@modelcontextprotocol/server-filesystem")
	expect(draft.cwd).to_be("/work/atlas")
	expect(draft.env).to_be("FILES_TOKEN=tok_local_4242")
	-- And the value is nowhere else: only its name comes back.
	expect(kept(app)).never.to_contain("tok_local_4242")
	expect(flat(app:state("fork_mcp_servers"))).to_contain("FILES_TOKEN")
end)

test("MCP: a network server takes a URL, a transport, headers and a bearer token", function()
	local app = open()
	new(app, "Network")
	expect(app:has(`{PAGE} >> role:heading "New Network server"`)).to_be(true)
	expect(app:has(field("Command"))).to_be(false)
	app:fill(field("Name"), "Docs")
	app:fill(field("URL"), "https://docs.example.com/sse")
	app:click(`{PAGE} >> role:button "Transport"`)
	app:frames(20)
	app:click('role:menu "Transport" >> role:menuitem "SSE"')
	app:frames(20)
	app:fill(field("Headers"), "X-Team: tm_header_777")
	app:fill(field("Bearer token"), "bearer_secret_9001")
	app:frames(5)
	-- Typed, the token is in no named state (it's the field's own).
	expect(kept(app)).never.to_contain("bearer_secret_9001")
	expect(kept(app)).never.to_contain("tm_header_777")
	save(app)
	expect(asked(app, "fork.mcp.save:new:network:Docs:env=0:headers=21:bearer=18")).to_be(true)
	local draft = app:state("mcp_stub_last_draft") :: any
	expect(draft.url).to_be("https://docs.example.com/sse")
	expect(draft.transport).to_be("sse")
	expect(draft.headers).to_be("X-Team: tm_header_777")
	expect(draft.bearer).to_be("bearer_secret_9001")
	expect(shows(app, LIST, "Docs")).to_be(true)
	expect(kept(app)).never.to_contain("bearer_secret_9001")
	expect(kept(app)).never.to_contain("tm_header_777")
end)

test("MCP: an OAuth server takes no token, and waits to be signed in to", function()
	local app = open()
	new(app, "OAuth")
	expect(app:has(`{PAGE} >> role:heading "New OAuth server"`)).to_be(true)
	expect(app:has(field("Bearer token"))).to_be(false)
	app:fill(field("Name"), "Sentry")
	-- Not https: refused, said in words, the editor kept as typed.
	app:fill(field("URL"), "http://mcp.sentry.dev/mcp")
	app:frames(5)
	save(app)
	expect(shows(app, PAGE, "Couldn't save the server")).to_be(true)
	expect(app:has(`{PAGE} >> ~"An OAuth server's URL must be https. http is only allowed on localhost."`)).to_be(true)
	expect(app:text(field("Name"))).to_be("Sentry")
	app:fill(field("URL"), "https://mcp.sentry.dev/mcp")
	app:frames(5)
	save(app)
	expect(shows(app, LIST, "Sentry")).to_be(true)
	expect(app:has(`{LIST} >> role:button "Sign in to Sentry"`)).to_be(true)
	-- (Nothing to ask of it until it's signed in.)
	expect(times(app, "fork.mcp.refresh")).to_be(0)
	expect(app:state("mcp_stub_last_draft").bearer).to_be_nil()
end)

test("MCP: what the engine refuses is said in its words, and Enter saves", function()
	local app = open()
	new(app, "Network")
	app:fill(field("Name"), "Docs")
	app:fill(field("URL"), "ftp://docs.example.com")
	app:frames(5)
	app:click(field("URL"))
	app:key("Enter")
	app:frames(40)
	expect(app:has(`{PAGE} >> ~"The URL must start with http:// or https:// and name a host."`)).to_be(true)
	app:fill(field("URL"), "https://docs.example.com/mcp")
	app:set_state("mcp_stub.answer", "a server named Docs already exists")
	app:click(field("URL"))
	app:key("Enter")
	app:frames(40)
	expect(shows(app, PAGE, "a server named Docs already exists")).to_be(true)
	expect(shows(app, PAGE, "must start with http")).to_be(false)
	-- Cancel: nothing added.
	app:click(`{PAGE} >> role:button "Cancel"`)
	app:frames(30)
	expect(shows(app, LIST, "Docs")).to_be(false)
end)

-- Editing ─────────────────────────────────────────────────────────────────

test("MCP: editing shows what's saved by name only, and a blank secret keeps it", function()
	local app = open()
	choose(app, "Search", "Edit")
	expect(app:has(`{PAGE} >> role:heading "Edit Network server"`)).to_be(true)
	expect(app:text(field("Name"))).to_be("Search")
	expect(app:text(field("URL"))).to_be("https://search.example.com/mcp")
	expect(shows(app, PAGE, "SSE")).to_be(true)
	-- Its secrets: blank, named where they have names.
	expect(app:text(field("Headers"))).to_be("")
	expect(app:text(field("Bearer token"))).to_be("")
	expect(shows(app, PAGE, "saved: X-Api-Key")).to_be(true)
	expect(shows(app, PAGE, "Optional. Blank keeps the saved one.")).to_be(true)
	app:fill(field("Name"), "Web search")
	app:frames(5)
	save(app)
	-- Its own id, and nothing for the secrets: the engine keeps its own.
	expect(asked(app, "fork.mcp.save:m-search:network:Web search:env=0:headers=0:bearer=0")).to_be(true)
	expect(shows(app, LIST, "Web search")).to_be(true)
	local draft = app:state("mcp_stub_last_draft") :: any
	expect(draft.id).to_be("m-search")
	expect(draft.transport).to_be("sse")
	local servers = app:state("fork_mcp_servers") :: any
	expect(#servers).to_be(4)
	expect(servers[2].header_names[1]).to_be("X-Api-Key")
	expect(servers[2].has_bearer).to_be(true)
end)

test("MCP: a local server's editor holds its command and arguments, its env by name", function()
	local app = open()
	choose(app, "GitHub", "Edit")
	expect(app:has(`{PAGE} >> role:heading "Edit Local server"`)).to_be(true)
	expect(app:text(field("Command"))).to_be("npx")
	expect(app:text(field("Arguments"))).to_be("-y\n@modelcontextprotocol/server-github")
	expect(app:text(field("Environment"))).to_be("")
	expect(shows(app, PAGE, "saved: GITHUB_TOKEN")).to_be(true)
	-- One more value: added to what's saved.
	app:fill(field("Environment"), "GITHUB_HOST=ghe.example.com")
	app:frames(5)
	save(app)
	local servers = app:state("fork_mcp_servers") :: any
	expect(servers[1].env_names).to_equal({ "GITHUB_HOST", "GITHUB_TOKEN" })
end)

test("MCP: editing a server that's off leaves it off", function()
	local app = open()
	choose(app, "Notion", "Edit")
	app:fill(field("Name"), "Notion wiki")
	app:frames(5)
	save(app)
	expect(app:state("mcp_stub_last_draft").enabled).to_be(false)
	expect(shows(app, LIST, "Off · OAuth · 1 tool")).to_be(true)
	expect(app:tree(`{LIST} >> role:switch "Use Notion wiki"`)).to_contain("unchecked")
	expect(times(app, "fork.mcp.refresh")).to_be(0)
end)

-- On and off, and asked again ─────────────────────────────────────────────

test("MCP: a server turns off and on; on, it's connected to again", function()
	local app = open()
	app:click(`{LIST} >> role:switch "Use GitHub"`)
	app:frames(30)
	expect(asked(app, "fork.mcp.set_enabled:m-github:false")).to_be(true)
	expect(shows(app, LIST, "Off · Local · 26 tools")).to_be(true)
	expect(times(app, "fork.mcp.refresh")).to_be(0)
	app:click(`{LIST} >> role:switch "Use GitHub"`)
	app:frames(30)
	expect(asked(app, "fork.mcp.set_enabled:m-github:true")).to_be(true)
	expect(asked(app, "fork.mcp.refresh:m-github")).to_be(true)
	expect(shows(app, LIST, "Connected · Local · 3 tools")).to_be(true)
	-- Refused: the switch goes back to what the engine has, and says why.
	app:set_state("mcp_stub.answer", "offline")
	app:click(`{LIST} >> role:switch "Use Search"`)
	app:frames(30)
	expect(app:tree(`{LIST} >> role:switch "Use Search"`)).to_contain(" checked")
	expect(shows(app, PAGE, "Couldn't do that")).to_be(true)
	expect(shows(app, PAGE, "Zeron isn't running on this computer.")).to_be(true)
end)

test("MCP: Refresh asks one server at a time, and says Refreshing until it answers", function()
	local app = open({ ["mcp_stub.refresh"] = "wait" })
	choose(app, "Search", "Refresh")
	-- Asked again: no tool count or old error meanwhile.
	expect(shows(app, LIST, "Refreshing · Network")).to_be(true)
	expect(shows(app, LIST, "connection refused")).to_be(false)
	-- Another server's refresh waits its turn: nothing more is asked.
	choose(app, "GitHub", "Refresh")
	expect(times(app, "fork.mcp.refresh")).to_be(1)
	expect(shows(app, LIST, "Connected · Local · 26 tools")).to_be(true)
	app:command("mcp_stub.refreshed")
	app:frames(30)
	expect(shows(app, LIST, "Connected · Network · 3 tools")).to_be(true)
	expect(app:state("fork_mcp_refreshing")).to_be("")
	-- One that fails says why, in the server's words.
	app:set_state("mcp_stub.refresh", "ok")
	app:set_state("mcp_stub.answer", "spawn npx: No such file or directory")
	choose(app, "GitHub", "Refresh")
	expect(shows(app, PAGE, "spawn npx: No such file or directory")).to_be(true)
	expect(app:state("fork_mcp_refreshing")).to_be("")
	-- (The next thing asked clears it.)
	choose(app, "GitHub", "Refresh")
	expect(shows(app, PAGE, "spawn npx")).to_be(false)
end)

-- Signing in and out ──────────────────────────────────────────────────────

test("MCP: Sign in waits for the browser, then the server connects", function()
	local app = open({ ["mcp_stub.sign_in"] = "wait" })
	app:click(`{LIST} >> role:button "Sign in to Linear"`)
	app:frames(30)
	expect(asked(app, "fork.mcp.sign_in:m-linear")).to_be(true)
	-- Out in the browser: the row waits, and says it's connecting.
	expect(shows(app, LIST, "Connecting · OAuth")).to_be(true)
	expect(shows(app, `{LIST} >> role:button "Sign in to Linear"`, "Waiting…")).to_be(true)
	-- Pressed again, the page opens again and the wait starts over: the
	-- wait before gives way without a word.
	app:click(`{LIST} >> role:button "Sign in to Linear"`)
	app:frames(30)
	expect(times(app, "fork.mcp.sign_in")).to_be(2)
	expect(shows(app, LIST, "Connecting · OAuth")).to_be(true)
	expect(shows(app, PAGE, "Couldn't do that")).to_be(false)
	app:command("mcp_stub.sign_in_lands")
	app:frames(30)
	expect(shows(app, LIST, "Connected · OAuth · 3 tools")).to_be(true)
	expect(app:has(`{LIST} >> role:button "Sign in to Linear"`)).to_be(false)
	expect(toasted(app, "Signed in")).to_be(true)
	menu(app, "Linear")
	expect(app:has('role:menu >> role:button "Sign out"')).to_be(true)
end)

test("MCP: a sign-in refused, timed out, or that can't connect after says so", function()
	local app = open({ ["mcp_stub.sign_in"] = "wait" })
	app:click(`{LIST} >> role:button "Sign in to Linear"`)
	app:frames(30)
	app:command("mcp_stub.sign_in_fails")
	app:frames(30)
	expect(shows(app, PAGE, "access_denied")).to_be(true)
	expect(shows(app, LIST, "Sign in · OAuth")).to_be(true)
	expect(shows(app, `{LIST} >> role:button "Sign in to Linear"`, "Waiting…")).to_be(false)
	expect(toasted(app, "Signed in")).to_be(false)

	app = open({ ["mcp_stub.sign_in"] = "timed_out" })
	app:click(`{LIST} >> role:button "Sign in to Linear"`)
	app:frames(30)
	expect(shows(app, PAGE, "Timed out waiting for browser sign-in")).to_be(true)
	expect(shows(app, LIST, "Sign in · OAuth")).to_be(true)

	-- Signed in, but the server wouldn't list its tools: both are said, and
	-- its row shows the error.
	app = open({ ["mcp_stub.sign_in"] = "connect_fails" })
	app:click(`{LIST} >> role:button "Sign in to Linear"`)
	app:frames(30)
	expect(toasted(app, "Signed in")).to_be(true)
	expect(shows(app, PAGE, "tools/list failed")).to_be(true)
	expect(shows(app, LIST, "Error · OAuth")).to_be(true)
end)

test("MCP: Sign out forgets the sign-in, and the row asks for it again", function()
	local app = open()
	app:click(`{LIST} >> role:button "Sign in to Linear"`)
	app:frames(30)
	expect(shows(app, LIST, "Connected · OAuth · 3 tools")).to_be(true)
	choose(app, "Linear", "Sign out")
	expect(asked(app, "fork.mcp.sign_out:m-linear")).to_be(true)
	expect(shows(app, LIST, "Sign in · OAuth")).to_be(true)
	expect(app:has(`{LIST} >> role:button "Sign in to Linear"`)).to_be(true)
	expect(toasted(app, "Signed out")).to_be(true)
end)

-- Removing ────────────────────────────────────────────────────────────────

test("MCP: a server is removed after a confirm that says what goes with it", function()
	local app = open()
	choose(app, "Search", "Remove…")
	local dialog = 'role:dialog "Remove “Search”?"'
	expect(app:has(dialog)).to_be(true)
	expect(app:has(`{dialog} >> ~"Its saved tokens, env values and sign-in are deleted from this device."`)).to_be(true)
	-- Cancel: nothing asked, the server stays.
	app:click(`{dialog} >> role:button "Cancel"`)
	app:frames(30)
	expect(times(app, "fork.mcp.remove")).to_be(0)
	expect(shows(app, LIST, "Search")).to_be(true)
	choose(app, "Search", "Remove…")
	app:click(`{dialog} >> role:button "Remove server"`)
	app:frames(30)
	expect(asked(app, "fork.mcp.remove:m-search")).to_be(true)
	expect(app:state("fork_mcp_removing_open")).to_be(false)
	expect(shows(app, LIST, "Error · Network")).to_be(false)
	-- Refused: it stays, and the page says why.
	app:set_state("mcp_stub.answer", "offline")
	choose(app, "GitHub", "Remove…")
	app:click('role:dialog "Remove “GitHub”?" >> role:button "Remove server"')
	app:frames(30)
	expect(shows(app, LIST, "GitHub")).to_be(true)
	expect(shows(app, PAGE, "Zeron isn't running on this computer.")).to_be(true)
end)

-- Importing ───────────────────────────────────────────────────────────────

test("MCP: Import says how many it copied, or that nothing was new", function()
	local app = open()
	app:click(`{PAGE} >> role:button "Import"`)
	app:frames(30)
	expect(asked(app, "fork.mcp.import")).to_be(true)
	expect(toasted(app, "Imported 2 servers")).to_be(true)
	expect(#(app:state("fork_mcp_servers") :: any)).to_be(6)
	expect(shows(app, LIST, "Imported 1")).to_be(true)
	app:click(`{PAGE} >> role:button "Import"`)
	app:frames(30)
	expect(toasted(app, "Nothing new in ~/.cursor/mcp.json or ~/.claude.json")).to_be(true)
	expect(#(app:state("fork_mcp_servers") :: any)).to_be(6)

	-- One is "1 server"; and into an empty list.
	app = open({ ["mcp_stub.servers"] = "none", ["mcp_stub.import"] = 1 })
	app:click(`{PAGE} >> role:button "Import"`)
	app:frames(30)
	expect(toasted(app, "Imported 1 server")).to_be(true)
	expect(shows(app, LIST, "No MCP servers yet")).to_be(false)
end)

-- The keyboard ────────────────────────────────────────────────────────────

test("MCP: Escape closes the editor or the kinds first, then leaves Settings", function()
	local app = open()
	choose(app, "GitHub", "Edit")
	app:fill(field("Name"), "Changed")
	app:key("Escape")
	app:frames(30)
	-- Back at the list, nothing saved, still in Settings.
	expect(app:has(`{PAGE} >> role:button "Add server"`)).to_be(true)
	expect(shows(app, LIST, "Changed")).to_be(false)
	expect(times(app, "fork.mcp.save")).to_be(0)
	app:click(`{PAGE} >> role:button "Add server"`)
	app:frames(30)
	expect(app:has(`{PAGE} >> role:heading "New server"`)).to_be(true)
	app:key("Escape")
	app:frames(30)
	expect(app:has(`{PAGE} >> role:button "Add server"`)).to_be(true)
	-- From the list, it's Settings' own.
	app:key("Escape")
	app:frames(30)
	expect(app:has(PAGE)).to_be(false)
	-- A visit starts at the list, and lists again.
	app:command("shell.settings")
	app:frames(20)
	app:click(`{NAV} >> role:tab "MCP servers"`)
	app:frames(30)
	expect(app:has(`{PAGE} >> role:button "Add server"`)).to_be(true)
	expect(times(app, "fork.mcp.list")).to_be(2)
end)

test("MCP: the page is named, and its rows said, in the language shown", function()
	local app = open()
	app:set_state("settings_language", "zh-Hans")
	app:frames(30)
	expect(app:has(`{NAV} >> role:tab "MCP 服务器"`)).to_be(true)
	expect(shows(app, LIST, "已连接 · 本地 · 26 个工具")).to_be(true)
end)
