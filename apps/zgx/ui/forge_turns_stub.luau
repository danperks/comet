-- Forge (port group 3, sending while a turn runs): what the host says of a
-- chat's queue and of turns that stop, for ui/chat_fixture.luau (the fixture
-- is the engine there): `ui.command`s that change the open chat as
-- src/chat.rs would.
--
-- `queue-send-now` (tests/forge_queue_now): the open chat's queue, each row
-- with what the host says of it (`now`: it can be sent now, stopping the
-- turn; src/chat/queue_now.rs).
--
--   forge_turns_stub.queue_two    two messages wait, either can go now
--   forge_turns_stub.queue_held   the first is being edited on another
--                                 device (it can't go), the second can
--   forge_turns_stub.queue_old    two wait on a host that doesn't send a
--                                 queued row on request (no `now`)
--
-- (Each writes the session as it stands: run it after the fixture's own
-- `start_reply`, which publishes the session from its record.)
--
-- `cancelled-send-marker` (tests/forge_not_sent): Stop cancels a message
-- steered into the turn before it ran. The engine writes it into the
-- transcript marked (`not_sent` on its row, src/chat/not_sent.rs).
--
--   forge_turns_stub.stop_cancels   the reply being written is cut short,
--                                   and "And then the sidebar" (row
--                                   `cancelled`) is in the transcript, not
--                                   sent; the turn is over
--
-- `turn-recovery` (tests/forge_turn_recovery): what a turn left behind, as
-- src/chat/turn_recovery.rs says it in `forge.turn`.
--
--   forge_turns_stub.stopped   the reply being written is cut short and the
--                              turn is over: `stopped`, the reply's id
--   forge_turns_stub.silent    the prompt "fix the sidebar" (message `m1`,
--                              the transcript's last) was sent from here
--                              and its turn showed nothing: `silent`, until the script takes it
--                              (`forge_turns_taken` notes each take)

local store = require("@app/screens/chat/store")
local turn_api = require("@app/screens/chat/forge_turn_api")

local M = {}

-- What the script took of `silent` (`<chat>:<message>,` each).
local taken = ui.state("forge_turns_taken", "")
turn_api.taken = function(id: string, message: string)
	taken:append(`{id}:{message},`)
	local now = turn_api.turn:peek()
	if now and now.id == id and now.silent and now.silent.message == message then
		turn_api.turn:set { id = id, stopped = now.stopped }
	end
end

-- The reply being written cut short, and the turn over.
local function stop()
	local n = store.messages:len()
	local live = store.messages:peek()[n]
	if live and live.role == "assistant" and live.streaming then
		store.messages:set_key({ n, "text" }, store.draft:peek().text)
		store.messages:set_key({ n, "streaming" }, false)
		store.draft:set { id = "", text = "" }
	end
	local s = store.session:peek()
	if s and s.id then
		local next = table.clone(s) :: any
		next.running = false
		store.session:set(next)
	end
end

local function queue(rows: { any })
	local s = store.session:peek()
	if s and s.id then
		local next = table.clone(s) :: any
		next.queue = rows
		store.session:set(next)
	end
end

ui.command {
	id = "forge_turns_stub.queue_two",
	title = "Forge: two messages wait, either can be sent now",
	run = function()
		queue {
			{ id = "q1", text = "First queued", now = true },
			{ id = "q2", text = "Second queued", now = true },
		}
	end,
}
ui.command {
	id = "forge_turns_stub.queue_held",
	title = "Forge: the first queued message is held on another device",
	run = function()
		queue {
			{ id = "q1", text = "First queued", locked = "Editing on devbox" },
			{ id = "q2", text = "Second queued", now = true },
		}
	end,
}
ui.command {
	id = "forge_turns_stub.queue_old",
	title = "Forge: two messages wait on a host that can't send one now",
	run = function()
		queue {
			{ id = "q1", text = "First queued" },
			{ id = "q2", text = "Second queued" },
		}
	end,
}

ui.command {
	id = "forge_turns_stub.stop_cancels",
	title = "Forge: Stop cancels a steered message before it ran",
	run = function()
		ui.batch(function()
			stop()
			store.messages:push { id = "cancelled", role = "user", text = "And then the sidebar", attachments = {}, not_sent = true }
		end)
	end,
}
ui.command {
	id = "forge_turns_stub.stopped",
	title = "Forge: Stop cuts the reply being written short",
	run = function()
		local n = store.messages:len()
		local live = store.messages:peek()[n]
		local s = store.session:peek()
		ui.batch(function()
			stop()
			if s and s.id and live then
				turn_api.turn:set { id = s.id, stopped = live.id }
			end
		end)
	end,
}
ui.command {
	id = "forge_turns_stub.silent",
	title = "Forge: a prompt's turn ended having shown nothing",
	run = function()
		local s = store.session:peek()
		if s and s.id then
			local now = turn_api.turn:peek()
			store.messages:push { id = "m1", role = "user", text = "fix the sidebar", attachments = {} }
			turn_api.turn:set { id = s.id, stopped = if now and now.id == s.id then now.stopped else nil, silent = { message = "m1", text = "fix the sidebar" } }
		end
	end,
}

return M
