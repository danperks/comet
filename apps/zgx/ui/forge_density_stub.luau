-- Forge (transcript-density): the transcript's level of tool calls and
-- thinking (screens/settings/forge_density), with no engine. The chat's and
-- the shell's fixtures require it (tests/forge_density.test.luau).
--
-- The account's level (@account/forge_density), answered as the host would
-- (src/chat/density.rs): each `set` is noted in `forge_density_stub_sets`
-- (a state: the keys written, in order), kept as the account's, and heard
-- back a moment on, as the engine's watch says a write.
--
--   forge_density_stub.account_says     a frame: the account holds
--                                       `forge_density_stub_frame` (a state,
--                                       a level's key)
--   forge_density_stub.account_empty    a frame: it holds none, its replica
--                                       has heard (the seed)
--   forge_density_stub.account_unheard  a frame: it holds none yet, its
--                                       replica hasn't heard from the server
--
-- And a reply at work in the chat shown, as the host lays one out
-- (src/chat.rs `blocks_of`):
--
--   forge_density_stub.works    a reply being written: what it says, then a
--                               group of two calls made together, the first
--                               still running (the host names it for the
--                               group's closed row: `forge_shown`)
--   forge_density_stub.next     both done, a third under way: the group's last
--   forge_density_stub.thinks   it thinks: a thought being written ends
--                               the group
--   forge_density_stub.settles  the reply is done, ending on its group
--   forge_density_stub.says     the reply goes on in words after the group

local account = require("@account/forge_density")
local store = require("@app/screens/chat/store")

local M = {}

local sets = ui.state("forge_density_stub_sets", {} :: { string })
local frame = ui.state("forge_density_stub_frame", "default")
-- The account's level as the host would hold it (nil: none).
local held: string? = nil

local function heard(density: string?, seed: boolean)
	held = density
	account.now:set({ frames = account.now:peek().frames + 1, seed = seed, density = density } :: any)
end

local stub = account :: any
local function write(key: string)
	sets:push(key)
	-- (The engine's watch says a write that changed something.)
	if held ~= key then
		ui.after(0, function()
			heard(key, false)
		end)
	end
end
stub.set = function(key: string): any
	write(key)
	return {
		after = function(_self: any, good: ((any) -> ())?)
			if good then
				good(key)
			end
		end,
	}
end
stub.write = write

ui.command {
	id = "forge_density_stub.account_says",
	title = "Forge: the account's transcript level arrives",
	menu = "Fixture",
	run = function()
		heard(frame:peek(), false)
	end,
}
ui.command {
	id = "forge_density_stub.account_empty",
	title = "Forge: the account has no transcript level",
	menu = "Fixture",
	run = function()
		heard(nil, true)
	end,
}
ui.command {
	id = "forge_density_stub.account_unheard",
	title = "Forge: the account's replica hasn't heard yet",
	menu = "Fixture",
	run = function()
		heard(nil, false)
	end,
}

-- The reply at work: its row, by where it is.
local REPLY = "fd1"
local function place(): number?
	return store.messages:index_of("id", REPLY)
end
local BUILD = { id = "fk1", kind = "exec", verb = "Ran", target = "cargo build", call = "cargo build --release\n  --features beta" }
local STATUS = { id = "fk2", kind = "exec", verb = "Ran", target = "git status" }
local READ = { id = "fk3", kind = "read", verb = "Read", target = "main.rs" }
local SAID = { id = "fp1", kind = "text", text = "I'll check the build first." }
local function group(tools: { any }, summary: string, live: boolean, shown: string?): any
	return { id = "g:fk1", kind = "tools", summary = summary, live = live, forge_shown = shown, tools = tools }
end
local function lay(blocks: { any })
	local at = place()
	if at then
		store.messages:set_key({ at, "blocks" }, blocks)
	end
end

ui.command {
	id = "forge_density_stub.works",
	title = "Forge: a reply at work, two calls made together",
	menu = "Fixture",
	run = function()
		if place() then
			return
		end
		store.messages:push {
			id = REPLY,
			role = "assistant",
			text = SAID.text,
			model = "Opus",
			streaming = true,
			started = ui.now() / 1000,
			blocks = { SAID, group({ BUILD, STATUS }, "Ran 2 commands", true, BUILD.id) },
		}
	end,
}
ui.command {
	id = "forge_density_stub.next",
	title = "Forge: the reply's next call",
	menu = "Fixture",
	run = function()
		lay({ SAID, group({ BUILD, STATUS, READ }, "Ran 2 commands · read 1 file", true, nil) })
	end,
}
ui.command {
	id = "forge_density_stub.thinks",
	title = "Forge: the reply thinks",
	menu = "Fixture",
	run = function()
		local thought = { id = "fr1", kind = "thought", verb = "Thought process", call = "The build is clean, so the failure is in the tests.", prose = true, live = true }
		lay({ SAID, group({ BUILD, STATUS, READ, thought }, "Thought · ran 2 commands · read 1 file", true, nil) })
	end,
}
ui.command {
	id = "forge_density_stub.settles",
	title = "Forge: the reply is done, ending on its group",
	menu = "Fixture",
	run = function()
		local at = place()
		if not at then
			return
		end
		ui.batch(function()
			lay({ SAID, group({ BUILD, STATUS, READ }, "Ran 2 commands · read 1 file", false, nil) })
			store.messages:set_key({ at, "streaming" }, false)
			store.messages:set_key({ at, "at" }, "Sep 8, 1:44 PM")
		end)
	end,
}
ui.command {
	id = "forge_density_stub.says",
	title = "Forge: the reply goes on in words",
	menu = "Fixture",
	run = function()
		lay({
			SAID,
			group({ BUILD, STATUS, READ }, "Ran 2 commands · read 1 file", false, nil),
			{ id = "fp2", kind = "text", text = "The build is clean." },
		})
	end,
}

return M
