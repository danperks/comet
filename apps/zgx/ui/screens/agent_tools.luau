-- What an agent's tools do to this window beyond a chat's own page
-- (account/agent_tools, src/agent_tools), for the whole main window:
--
--   which other devices' engines are listened to: the open chat's host,
--   any host running a turn, and any host with a non-archived Agent
--   (`remote_hosts`), told to the host as it changes;
--   a request that waits on the person (a secret asked for, control of this
--   Mac) announced once, with a banner that opens its chat and the "request"
--   chime;
--   an agent's urgent ping (`notify_user`, high urgency) rung with that
--   chime, once: its banner is the host's;
--   a page an agent asks to show (`open_url`) opened once, in the open
--   chat's browser tab or the system browser (`open`).
--
-- A chat's own part (the request's card over its composer) is
-- screens/chat/tool_tray. Required once, by the settings module the shell
-- preloads (screens/settings/init), as the sessions' chimes are.

local M = {}

-- A turn going on there: its agent may ask at any moment.
local RUNNING: { [string]: boolean } = { working = true, waiting = true, input = true }

-- The other devices whose engines hold requests or sleeps this window should
-- show: the open chat's host, every host running a turn, and every host with
-- a non-archived Agent (its coordinator may be asleep while idle, and its
-- sidebar row still shows the sleep). Never this device (its engine is always
-- listened to), a Cloud machine (they aren't reached this way) or a device
-- that's offline; none until this device is known. Sorted, each once.
function M.remote_hosts(now: any, open: string?, agents: any?): { string }
	local out: { string } = {}
	if type(now) ~= "table" or not now.here then
		return out
	end
	local reachable: { [string]: boolean } = {}
	for _, d in now.devices or {} do
		if not d.here and d.id ~= now.here and not d.cloud and d.platform ~= "cloud" and d.online == true then
			reachable[d.id] = true
		end
	end
	local named: { [string]: boolean } = {}
	local function add(device: any)
		if type(device) ~= "string" or not reachable[device] or named[device] then
			return
		end
		named[device] = true
		table.insert(out, device)
	end
	local function name(c: any, running_only: boolean)
		if c.cloud then
			return
		end
		if c.id == open or (running_only and RUNNING[c.status or ""]) then
			add(c.device)
		end
	end
	for _, c in now.chats or {} do
		name(c, true)
	end
	-- (An archived chat that's open is still read; its turns aren't waited on.)
	for _, c in now.archived or {} do
		name(c, false)
	end
	local agent_list = if type(agents) == "table" and type(agents.agents) == "table" then agents.agents else agents
	if type(agent_list) == "table" then
		for _, a in agent_list do
			if type(a) == "table" and a.state ~= "archived" and not a.cloud then
				add(a.device)
			end
		end
	end
	table.sort(out)
	return out
end

-- (No interface: a test reading `remote_hosts` alone, as screens/shell/keys.)
if ui == nil then
	return M
end

local tools = require("@account/agent_tools")
local sessions = require("@account/sessions")
local forge_agents = require("@account/forge_agents")
local route = require("@app/screens/shell/route")
local prefs = require("@app/screens/settings/prefs")
local host = require("@app/screens/settings/host")
local Links = require("@ds/links")

-- What the host was last told (a reload tells it nothing new).
local told = ui.state("fork_agent_tools_hosts", "")
ui.effect(function()
	local now = sessions.now:get()
	local r = route.current:get()
	local agents_now = forge_agents.now:get()
	local hosts = M.remote_hosts(now, if r.name == "session" then r.session else nil, if type(agents_now) == "table" then agents_now.agents else nil)
	local key = table.concat(hosts, "\n")
	if key ~= told:peek() then
		told:set(key)
		tools.follow(hosts)
	end
end)

-- A request the agent waits on, said once (the host remembers which, across
-- windows and reloads): a banner that opens its chat, and the "request"
-- chime, each by its own setting. Even while Zeron is in front: the agent
-- is held up until it's answered.
function M.announce(key: string, title: string, body: string, chat: string?): boolean
	if not tools.fresh(key) then
		return false
	end
	tools.announce(title, body, chat)
	if prefs.chimes("request") then
		host.invoke("sound.play", "request")
	end
	return true
end

ui.effect(function()
	for _, request in tools.secure_inputs:get() do
		M.announce(request.id, ui.t("chat.agent_tools.secure_input.requested", { label = request.label }):get(), request.prompt, request.chat)
	end
end)

ui.effect(function()
	for _, request in tools.computer_use:get().pending do
		M.announce(request.id, ui.t("chat.agent_tools.computer_use.requested"):get(), request.reason, request.chat)
	end
end)

-- A page an agent asked to show: in the browser tab beside what's open
-- when the agent said "internal", or said nothing and "Open links in" is
-- Zeron, and there is a chat or page open to hold the tab; else in the
-- system browser. Answers which ("app" | "system").
function M.open(request: tools.OpenUrl): string
	local inside = request.target == "internal"
	if request.target == nil then
		local in_app = Links.in_app
		inside = in_app ~= nil and in_app()
	end
	local panel = Links.panel
	if inside and panel and panel(request.url) then
		return "app"
	end
	tools.open_outside(request.url)
	return "system"
end

-- Each request once: across windows (the first to see it takes it) and
-- reloads (the host remembers which).
ui.effect(function()
	local request = tools.open_url:get()
	if type(request) == "table" and tools.fresh(`open_url:{request.seq}`) then
		M.open(request)
	end
end)

-- An agent's ping the host showed as a banner: a high one also rings, once
-- across windows and reloads.
ui.effect(function()
	local ping = tools.notify_user:get()
	if type(ping) == "table" and ping.urgency == "high" and tools.fresh(`notify_user:{ping.seq}`) and prefs.chimes("request") then
		host.invoke("sound.play", "request")
	end
end)

return M
