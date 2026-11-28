-- Remote hosts followed by `screens/agent_tools` (`remote_hosts` and the
-- window's `fork.agent_tools.follow` effect): an online remote device hosting
-- a non-archived Agent stays followed even when no chat on that host is open
-- or running, so its sleeping coordinator keeps showing in the sidebar.

local agent_tools = require("../screens/agent_tools")

local function joined(hosts: { string }): string
	return table.concat(hosts, ",")
end

local function base_now(): any
	return {
		here = "cursor-laptop",
		devices = {
			{ id = "cursor-laptop", platform = "macos", here = true, online = true },
			{ id = "personal-mac", platform = "macos", here = false, online = true },
			{ id = "studio", platform = "macos", here = false, online = true },
			{ id = "alpha-box", platform = "linux", here = false, online = true },
			{ id = "offline-mac", platform = "macos", here = false, online = false },
			{ id = "unknown-online", platform = "linux", here = false },
			{ id = "cloud-flag", platform = "linux", here = false, online = true, cloud = true },
			{ id = "cloud-plat", platform = "cloud", here = false, online = true },
		},
		chats = {
			{ id = "local-open", device = "cursor-laptop", status = "working" },
			{ id = "dep-chat", device = "personal-mac" },
		},
		archived = {},
	}
end

test("remote hosts: includes an online remote Agent host even when no chat there is open or running", function()
	local now = base_now()
	-- Backward-compatible 2-arg call: idle remote chat with another chat open follows nothing.
	expect(joined(agent_tools.remote_hosts(now, "local-open"))).to_be("")
	expect(joined(agent_tools.remote_hosts(now, "dep-chat"))).to_be("personal-mac")

	-- Active and paused remote Agents keep their online hosts followed even while local chat is open.
	local agents = {
		{ id = "dep", chat = "dep-chat", device = "personal-mac", state = "active" },
		{ id = "bo", chat = "bo-chat", device = "studio", state = "paused" },
		{ id = "gone", chat = "gone-chat", device = "alpha-box", state = "archived" },
	}
	expect(joined(agent_tools.remote_hosts(now, "local-open", agents))).to_be("personal-mac,studio")
	expect(joined(agent_tools.remote_hosts(now, nil, agents))).to_be("personal-mac,studio")
	-- Also accepts the full forge_agents.now table shape.
	expect(joined(agent_tools.remote_hosts(now, "local-open", { ready = true, agents = agents }))).to_be("personal-mac,studio")
end)

test("remote hosts: excludes local, offline, cloud, and unknown devices hosting Agents", function()
	local now = base_now()
	-- Device matching `now.here` even if `here` flag is false.
	table.insert(now.devices, { id = "cursor-laptop", platform = "macos", here = false, online = true })
	local agents = {
		{ id = "a-local", device = "cursor-laptop", state = "active" },
		{ id = "a-off", device = "offline-mac", state = "active" },
		{ id = "a-nil-online", device = "unknown-online", state = "active" },
		{ id = "a-cloud-flag", device = "cloud-flag", state = "active" },
		{ id = "a-cloud-plat", device = "cloud-plat", state = "active" },
		{ id = "a-cloud-agent", device = "personal-mac", state = "active", cloud = true },
		{ id = "a-missing", device = "never-heard-of", state = "active" },
	}
	expect(joined(agent_tools.remote_hosts(now, "local-open", agents))).to_be("")

	-- Nothing followed until this device (`now.here`) is known.
	local unready = base_now()
	unready.here = nil
	expect(joined(agent_tools.remote_hosts(unready, nil, {
		{ id = "dep", device = "personal-mac", state = "active" },
	}))).to_be("")
end)

test("remote hosts: deduplicates across Agents and chats and sorts cleanly", function()
	local now = base_now()
	table.insert(now.devices, { id = "zebra", platform = "linux", here = false, online = true })
	table.insert(now.devices, { id = "middle", platform = "linux", here = false, online = true })
	table.insert(now.chats, { id = "run-z", device = "zebra", status = "working" })
	table.insert(now.chats, { id = "run-p", device = "personal-mac", status = "waiting" })
	table.insert(now.archived, { id = "arch-open", device = "middle" })

	local agents = {
		{ id = "z1", device = "zebra", state = "active" },
		{ id = "z2", device = "zebra", state = "paused" },
		{ id = "p1", device = "personal-mac", state = "active" },
		{ id = "a1", device = "alpha-box", state = "active" },
	}
	expect(joined(agent_tools.remote_hosts(now, "arch-open", agents))).to_be("alpha-box,middle,personal-mac,zebra")
end)

local function settle(app: any)
	app:frames(30)
end

local function follow_calls(app: any): { string }
	local out = {}
	for _, c in (app:state("agent_tools_stub_calls") :: any) or {} do
		if string.sub(c, 1, 23) == "fork.agent_tools.follow" then
			table.insert(out, c)
		end
	end
	return out
end

local function set_sessions(app: any, patch: { devices: { any }?, chats: { any }? })
	local now = table.clone(app:state("sessions") :: any)
	if patch.devices ~= nil then
		now.devices = patch.devices
	end
	if patch.chats ~= nil then
		now.chats = patch.chats
	end
	app:set_state("sessions", now)
	settle(app)
end

local function set_agents(app: any, list: { any })
	app:set_state("forge.agents", { ready = true, here = "mac", agents = list })
	settle(app)
end

test("remote hosts: effect follows an online remote Agent host and keeps it when clicking off its chat", function()
	local app = mount("agent_tools_fixture.luau")
	app:resize(900, 700)
	app:command("go_s2")
	settle(app)

	-- Add a cloud device beside mac (here), box (online) and old (offline);
	-- s1 is an idle coordinator chat on box, s2 is a local chat on mac.
	local devices = {
		{ id = "mac", name = "MacBook Pro", platform = "macos", here = true, online = true },
		{ id = "box", name = "Build box", platform = "linux", here = false, online = true },
		{ id = "old", name = "Old laptop", platform = "macos", here = false, online = false },
		{ id = "cloud-1", name = "Cloud", platform = "cloud", here = false, online = true, cloud = true },
	}
	local chats = {
		{ id = "s1", title = "DepositScout", device = "box", updated = 0, created = 0 },
		{ id = "s2", title = "Local chat", device = "mac", updated = 0, created = 0 },
	}
	set_sessions(app, { devices = devices, chats = chats })
	expect(#follow_calls(app)).to_be(0)

	-- A non-archived remote Agent arrives in forge.agents while local chat s2 is open.
	set_agents(app, {
		{ id = "dep", name = "DepositScout", chat = "s1", device = "box", remote = true, state = "active" },
	})
	local told = follow_calls(app)
	expect(told[#told]).to_be("fork.agent_tools.follow:box")

	-- Clicking into the Agent's chat, then back off onto a local chat and Home,
	-- keeps box followed without dropping it.
	local count_before_nav = #told
	app:command("go_s1")
	settle(app)
	app:command("go_s2")
	settle(app)
	app:command("go_home")
	settle(app)
	expect(#follow_calls(app)).to_be(count_before_nav)

	-- Local, offline, cloud, and archived Agents do not add any hosts.
	set_agents(app, {
		{ id = "dep", name = "DepositScout", chat = "s1", device = "box", remote = true, state = "active" },
		{ id = "local-a", name = "Local", chat = "s2", device = "mac", remote = false, state = "active" },
		{ id = "off-a", name = "Offline", chat = "o1", device = "old", remote = true, state = "active" },
		{ id = "cloud-a", name = "Cloud", chat = "c1", device = "cloud-1", remote = true, state = "active" },
		{ id = "arch-a", name = "Archived", chat = "a1", device = "box", remote = true, state = "archived" },
	})
	expect(#follow_calls(app)).to_be(count_before_nav)

	-- Archiving / removing the remote Agent releases its host.
	set_agents(app, {})
	told = follow_calls(app)
	expect(told[#told]).to_be("fork.agent_tools.follow:")

	-- Re-adding a paused Agent follows box again; box going offline releases it.
	set_agents(app, {
		{ id = "dep", name = "DepositScout", chat = "s1", device = "box", remote = true, state = "paused" },
	})
	told = follow_calls(app)
	expect(told[#told]).to_be("fork.agent_tools.follow:box")

	local offline_devices = table.clone(devices)
	offline_devices[2] = { id = "box", name = "Build box", platform = "linux", here = false, online = false }
	set_sessions(app, { devices = offline_devices })
	told = follow_calls(app)
	expect(told[#told]).to_be("fork.agent_tools.follow:")

	expect(app:error()).to_be_nil()
end)
