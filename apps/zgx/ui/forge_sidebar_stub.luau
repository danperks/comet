-- Forge: the sidebar's view options (port group 7), on shell_fixture. Its
-- sessions as the tests of them want them (tests/forge_sidebar_*.test.luau):
--
--   forge_sidebar_stub.days   the fixture's sessions spread over the days,
--                             whatever the clock says: Fix the build and
--                             Write the docs moved today, Tidy the tests
--                             yesterday, Ship the release four days ago,
--                             Answer the review a month ago; Write the docs
--                             was made ten days ago, the rest when they
--                             last moved
--   forge_sidebar_stub.many   eight more sessions, all moved now
--   forge_sidebar_stub.tall   sixty more sessions in Atlas ("Tall 1" the
--                             newest), all moved now: taller than the list
--                             shows, Tall 40 and Tall 50 asking, sessions
--                             at rest before, between and after them
--   forge_sidebar_stub.side_working   Fix the build's first side chat
--                             (the fixture's `side_chats`) is working
--
-- And the account's view choices (@account/forge_session_list), answered
-- as the host would (src/forge_session_list.rs; tests/forge_session_list):
-- what each `set` wrote to the account is `forge_sidebar_stub_sets` (a
-- state: the fields written, a record a call; none before the first frame,
-- and only those the account lacks or holds otherwise).
--   forge_sidebar_stub.account_says     a frame: the account holds
--                             `forge_sidebar_stub_frame` (a state, a display)
--   forge_sidebar_stub.account_empty    a frame: it holds nothing, its
--                             replica has heard (the seed)
--   forge_sidebar_stub.account_unheard  a frame: it holds nothing yet, its
--                             replica hasn't heard from the server
--
-- `M.shell(model, publish)`: with shell_fixture's model.

local list = require("@account/forge_session_list")

local M = {}

local sets = ui.state("forge_sidebar_stub_sets", {} :: { any })
local frame = ui.state("forge_sidebar_stub_frame", {} :: { [string]: any })
-- The account's choices as the host keeps them (nil: no frame yet).
local held: { [string]: any }? = nil
local stub = list :: any
local function write(display: { [string]: any }): { [string]: any }
	local wrote: { [string]: any } = {}
	if held then
		for field, v in display do
			if held[field] ~= v then
				held[field], wrote[field] = v, v
			end
		end
	end
	sets:push(wrote)
	return wrote
end
stub.set = function(display: { [string]: any }): any
	local wrote = write(display)
	return {
		after = function(_self: any, good: ((any) -> ())?)
			if good then
				good(wrote)
			end
		end,
	}
end
stub.write = function(display: { [string]: any })
	write(display)
end
local function heard(display: { [string]: any }, seed: boolean)
	held = table.clone(display)
	list.now:set({ frames = list.now:peek().frames + 1, seed = seed, display = display } :: any)
end

local DAY = 86400

function M.shell(model: any, publish: () -> ())
	local function find(id: string): any
		for _, c in model.chats do
			if c.id == id then
				return c
			end
		end
		return nil
	end
	ui.command {
		id = "forge_sidebar_stub.days",
		title = "Forge: sessions over the days",
		menu = "Fixture",
		run = function()
			local now = os.time()
			local d = os.date("*t", now) :: any
			-- (Midnight this morning, here: days are the calendar's.)
			local midnight = now - (d.hour * 3600 + d.min * 60 + d.sec)
			local at: { [string]: number } = {
				a1 = now,
				a2 = now,
				a3 = midnight - DAY / 2,
				b1 = midnight - 3 * DAY - DAY / 2,
				b2 = now - 30 * DAY,
			}
			for id, when in at do
				local c = find(id)
				c.updated, c.created = when, when
			end
			find("a2").created = now - 10 * DAY
			publish()
		end,
	}
	ui.command {
		id = "forge_sidebar_stub.account_says",
		title = "Forge: the account's view choices arrive",
		menu = "Fixture",
		run = function()
			heard(table.clone(frame:peek()), false)
		end,
	}
	ui.command {
		id = "forge_sidebar_stub.account_empty",
		title = "Forge: the account has no view choices",
		menu = "Fixture",
		run = function()
			heard({}, true)
		end,
	}
	ui.command {
		id = "forge_sidebar_stub.account_unheard",
		title = "Forge: the account's replica hasn't heard yet",
		menu = "Fixture",
		run = function()
			heard({}, false)
		end,
	}
	ui.command {
		id = "forge_sidebar_stub.side_working",
		title = "Forge: a side chat is working",
		menu = "Fixture",
		run = function()
			local kids = (model.children or {}).a1
			if kids and kids[1] then
				kids[1].status = "working"
				publish()
			end
		end,
	}
	ui.command {
		id = "forge_sidebar_stub.many",
		title = "Forge: eight more sessions, now",
		menu = "Fixture",
		run = function()
			local now = os.time()
			for i = 1, 8 do
				table.insert(model.chats, { id = `fm{i}`, title = `More {i}`, project = "atlas", device = "mac", updated = now - i, created = now - i, agent = "claude" })
			end
			publish()
		end,
	}
	ui.command {
		id = "forge_sidebar_stub.tall",
		title = "Forge: sixty more sessions, now, two far down asking",
		menu = "Fixture",
		run = function()
			local now = os.time()
			for i = 1, 60 do
				local asks = i == 40 or i == 50
				table.insert(model.chats, { id = `ft{i}`, title = `Tall {i}`, project = "atlas", device = "mac", status = if asks then "input" else nil, updated = now - i, created = now - i, agent = "claude" })
			end
			publish()
		end,
	}
end

return M
