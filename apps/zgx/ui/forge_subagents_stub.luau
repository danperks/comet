-- Forge: what the host says of subagents and of other chats' messages, for
-- ui/chat_fixture.luau (the fixture is the engine there): `ui.command`s that
-- change the open chat as src/chat.rs and src/sessions.rs would.
--
-- `subagent-wait` (tests/forge_subagent_wait): the reply being written
-- hands its work to subagents, `forge_waiting` on its row.
--
-- `agent-message-lines` (tests/forge_agent_line): another chat's turn ends
-- and Zeron delivers its reply, `sender.reply` on the prompt's row; or a
-- webhook channel fires, `sender.kind = "webhook"`.
--
-- `running-subagents-card` (tests/forge_running_children): the open chat's
-- side chats at work (`forge_running` on their rows), and the chat's own
-- status.

local store = require("@app/screens/chat/store")
local sessions = require("@account/sessions")

-- The newest message, if it's a reply being written.
local function live(): number?
	local n = store.messages:len()
	local m = store.messages:peek()[n]
	return if m and m.role == "assistant" and m.streaming then n else nil
end

for _, case in { { "forge_wait_2", 2 }, { "forge_wait_1", 1 }, { "forge_wait_none", nil } } do
	ui.command {
		id = case[1],
		title = `The reply waits on {case[2] or "no"} subagents`,
		run = function()
			local n = live()
			if n then
				store.messages:set_key({ n, "forge_waiting" }, case[2] or ui.null)
			end
		end,
	}
end

-- A listed chat's reply (s2's, "Short chat" now, "Old title" when sent).
ui.command {
	id = "forge_reply_from_chat",
	title = "Another chat's reply is delivered",
	run = function()
		store.messages:push { id = "reply1", role = "user", text = "Done: the flake is fixed.", at = "Sep 8, 5:03 PM", copy = "Done: the flake is fixed.", sender = { chat = "s2", title = "Old title", reply = true } }
	end,
}

-- A webhook channel's trigger (src/chat.rs: `kind = "webhook"`, no chat).
ui.command {
	id = "forge_webhook_message",
	title = "A webhook channel wakes the chat's Agent",
	run = function()
		store.messages:push {
			id = "hook1",
			role = "user",
			text = '{"event":"deploy","status":"ok"}',
			at = "Sep 8, 5:04 PM",
			copy = '{"event":"deploy","status":"ok"}',
			sender = { kind = "webhook", channel = "ch-1", title = "GitHub Deploys" },
		}
	end,
}

-- s1's side chats: two at work that Zeron's tools started (one on the
-- build box, three minutes into `cargo test`; one here, just started, with
-- nothing to show yet), one at rest, and one at work whose start isn't known.
local function children(list: { any })
	local now = table.clone(sessions.now:peek() :: any)
	local all = table.clone(now.children or {})
	all.s1 = list
	now.children = all
	sessions.now:set(now)
end
local function running(extra: { any }?): { any }
	local at = os.time()
	local list: { any } = {
		{ id = "w3", parent = "s1", title = "t-13: Read the changelog", device = "mac", updated = 40, created = 40, child_kind = "subagent" },
		{
			id = "w2",
			parent = "s1",
			title = "t-12: Port the settings page",
			device = "mac",
			status = "working",
			updated = 30,
			created = 30,
			child_kind = "subagent",
			forge_running = { started = at - 20, activity = "", tag = "t-12", title = "Port the settings page" },
		},
		{
			id = "w1",
			parent = "s1",
			title = "t-11: Fix the flaky test",
			device = "box",
			status = "working",
			updated = 20,
			created = 20,
			child_kind = "subagent",
			forge_running = { started = at - 200, activity = "cargo test · 412 of 900", tag = "t-11", title = "Fix the flaky test" },
		},
		{ id = "w0", parent = "s1", title = "Look into the logs", device = "mac", status = "working", updated = 10, created = 10, forge_running = { activity = "Reading the logs", title = "Look into the logs" } },
	}
	for _, c in extra or {} do
		table.insert(list, c)
	end
	return list
end
ui.command {
	id = "forge_children_run",
	title = "s1's side chats run: three at work, one at rest",
	run = function()
		children(running())
	end,
}
ui.command {
	id = "forge_child_moves",
	title = "The flaky test's chat says what it does next",
	run = function()
		local list = running()
		list[3].forge_running.activity = "All 900 pass. Writing it up."
		children(list)
	end,
}
ui.command {
	id = "forge_children_rest",
	title = "s1's side chats all come to rest",
	run = function()
		local list = running()
		for _, c in list do
			c.status, c.forge_running = nil, nil
		end
		children(list)
	end,
}
-- The open chat's own row: its turn on, and at rest.
for _, case in { { "forge_parent_works", "working" }, { "forge_parent_rests", nil } } do
	ui.command {
		id = case[1],
		title = `s1's own status: {case[2] or "at rest"}`,
		run = function()
			local now = table.clone(sessions.now:peek() :: any)
			now.chats = table.clone(now.chats)
			for i, c in now.chats do
				if c.id == "s1" then
					local row = table.clone(c)
					row.status = case[2]
					now.chats[i] = row
				end
			end
			sessions.now:set(now)
		end,
	}
end

return {}
