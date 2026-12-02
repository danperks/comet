-- Cursor Cloud, answered here as the host would (no engine or edge in a test
-- host): account/cursor_cloud's calls. Required by ui/cloud_stub.luau, so every
-- fixture that has Cloud has this; tests/cursor_cloud.test.luau drives it.
--
-- The account has no Cursor account until `cursor_stub.connect`. What was
-- asked, in order, is `cursor_stub_calls` (a state). `ui.command`s change the
-- data as the edge would on its own:
--   cursor_stub.connect         one account (dev@cursor.test), signed in
--   cursor_stub.second_account  another (ops@cursor.test)
--   cursor_stub.bots            two bots, one on each account, and a Cursor
--                               project with an agent chat, published as the
--                               host does (sessions.bots, the projects)
--   cursor_stub.fail_next       the next call that changes something is refused
--                               ("Cursor said no.")
--   cursor_stub.last_error      the first account's last sync failed

local auth = require("@account/auth")
local cc = require("@account/cursor_cloud")
local sessions = require("@account/sessions")

local calls = ui.state("cursor_stub_calls", {} :: { string })
local accounts = ui.state("cursor_stub_accounts", {} :: { cc.Account })
local refuse = ui.state("cursor_stub_refuse", false)

local function log(entry: string)
	calls:push(entry)
end

local function settled(value: any, word: string?): any
	local p = { done = true }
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

-- A call that changes something: refused once, when `fail_next` says.
local function change(value: any): any
	if refuse:peek() then
		refuse:set(false)
		return settled(nil, "Cursor said no.")
	end
	return settled(value)
end

local function account(slot: string, email: string, label: string?): cc.Account
	return { slot = slot, name = label or email, email = email, label = label, api_key_name = `{slot}-key`, last_sync_at = os.time() - 120, projects = 1, agents = 2, bots = 1 }
end

local c = cc :: any
c.ask_accounts = function(): any
	log("accounts")
	return settled({ accounts = accounts:peek(), max_accounts = 3 })
end
c.ask_add = function(args: { api_key: string, label: string? }): any
	log(`add:{args.label or ""}`)
	local made = change({ account = { slot = "kn" } })
	local ok = false
	made:after(function()
		ok = true
	end, function() end)
	if ok then
		local now = table.clone(accounts:peek())
		table.insert(now, account(`k{#now + 1}`, "new@cursor.test", args.label))
		accounts:set(now)
	end
	return made
end
c.ask_remove = function(slot: string): any
	log(`remove:{slot}`)
	local left = {}
	for _, a in accounts:peek() do
		if a.slot ~= slot then
			table.insert(left, a)
		end
	end
	accounts:set(left)
	return settled({ removed = true })
end
c.ask_sync = function(args: { slot: string?, force: boolean? }): any
	log(`sync:{args.slot or "*"}`)
	return change({ results = {} })
end
c.ask_create_bot = function(args: { name: string, description: string?, slot: string? }): any
	log(`create_bot:{args.name}:{args.slot or ""}`)
	local slot = args.slot or "k1"
	return change({ bot = { id = `cursor-bot:{slot}:made`, name = args.name, provider = "cursor-grokbot", slot = slot, bot = "made", status = "idle" }, created = true })
end
c.ask_delete_bot = function(args: { slot: string, bot: string }): any
	log(`delete_bot:{args.slot}:{args.bot}`)
	local now = table.clone(sessions.now:peek()) :: any
	local left = {}
	for _, b in now.bots or {} do
		if b.session_id ~= args.bot then
			table.insert(left, b)
		end
	end
	now.bots = left
	sessions.now:set(now)
	return change({ removed = true })
end
c.create_project = function(args: { [string]: any }): any
	log(`create_project:{args.name or ""}:{args.slot or ""}`)
	return change({ slot = args.slot or "k1", project = { id = "p9" }, space = `cursor-proj:{args.slot or "k1"}:p9`, chat = `cursor-agent:{args.slot or "k1"}:coord` })
end
c.create_agent = function(args: { [string]: any }): any
	log(`create_agent:{args.prompt or ""}:{args.slot or ""}`)
	return change({ slot = args.slot or "k1", agent = { id = "a9" }, chat = `cursor-agent:{args.slot or "k1"}:a9`, space = `cursor-inbox:{args.slot or "k1"}` })
end

local function sign_in()
	if auth.state:peek() ~= "signed_in" then
		auth.account:set({ state = "signed_in", env = "staging", user = { id = "user_ada", email = "ada@example.net", first_name = "Ada" } } :: any)
	end
end

ui.command {
	id = "cursor_stub.connect",
	title = "One Cursor account is connected",
	run = function()
		sign_in()
		accounts:set({ account("k1", "dev@cursor.test", nil) })
		cc.load()
	end,
}
ui.command {
	id = "cursor_stub.second_account",
	title = "A second Cursor account is connected",
	run = function()
		local now = table.clone(accounts:peek())
		table.insert(now, account("k2", "ops@cursor.test", "Ops"))
		accounts:set(now)
		cc.load()
	end,
}
ui.command {
	id = "cursor_stub.bots",
	title = "Two Grok Bots and a Cursor project are published",
	run = function()
		local now = table.clone(sessions.now:peek()) :: any
		now.bots = {
			{ id = "cursor-bot:k1:b1", name = "Release helper", provider = "cursor-grokbot", device = "cursor-cloud:k1", account_slot = "k1", account_email = "dev@cursor.test", session_id = "b1", status = "running", created = 100, updated = 300 },
			{ id = "cursor-bot:k2:b2", name = "Triage", provider = "cursor-grokbot", device = "cursor-cloud:k2", account_slot = "k2", account_email = "ops@cursor.test", session_id = "b2", status = "idle", created = 100, updated = 200 },
		}
		local projects = table.clone(now.projects or {})
		table.insert(projects, { id = "cursor-proj:k1:p1", name = "Billing", device = "cursor-cloud:k1", path = "", git = false, provider = "cursor-cloud", cursor_url = "https://cursor.com/agents/p1", cursor_account_email = "dev@cursor.test", cursor_role = "project", created = 50 })
		now.projects = projects
		sessions.now:set(now)
	end,
}
ui.command {
	id = "cursor_stub.fail_next",
	title = "The next Cursor call that changes something is refused",
	run = function()
		refuse:set(true)
	end,
}
ui.command {
	id = "cursor_stub.last_error",
	title = "The first account's last sync failed",
	run = function()
		local now = table.clone(accounts:peek())
		local first = table.clone(now[1]) :: any
		first.last_error = "Cursor rejected the key."
		now[1] = first
		accounts:set(now)
		cc.load()
	end,
}

return {}
