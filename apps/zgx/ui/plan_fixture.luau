-- (Forge: `plan-view`.) The right panel with its Plan tab
-- (screens/panel/plan) for a session, with no engine: for
-- tests/plan_view.test.luau and captures. The session (chat-1) is made up
-- here; the plan the host would read from its transcript
-- (screens/panel/plan_api's `plan`) is set by commands, and Build's call is
-- stood in for, each noted in `calls` (`build:<chat>:<model>:<harness>:
-- <effort>:<mode>`).
--
-- Commands: `plan_tail` (the chat's newest entries only: nothing known
-- yet), `plan_none` (its whole transcript, no write-up), `plan_first` (a
-- write-up, waiting to be built), `plan_second` (a newer one), `plan_built`
-- (the agent wrote to the tree since: it waits no more), `plan_elsewhere`
-- (another chat's plan), `plan_closed` (no chat), `running_on` /
-- `running_off` (a turn runs), `pick` (the composer's unsent model and
-- effort), `build_fails` / `build_works`, `fixture.light` / `fixture.dark`.

ui.theme.strict("warn")
local ds = require("@ds")
ds.setup()
local _stub = require("@app/files_stub")
local sessions = require("@account/sessions")
local store = require("@app/screens/chat/store")
local shared = require("@app/screens/chat/shared")
local route = require("@app/screens/shell/route")
local api = require("@app/screens/panel/plan_api") :: any

local said = ui.state("calls", "")
local function note(what: string)
	said:set(if said:peek() == "" then what else `{said:peek()},{what}`)
end

-- A promise settled a beat later, as a host's is.
local function settled(ok: boolean, value: any): any
	return {
		after = function(_self: any, done: ((any) -> ())?, failed: ((any) -> ())?)
			ui.after(0, function()
				if ok and done then
					done(value)
				elseif not ok and failed then
					failed(value)
				end
			end)
		end,
	}
end

for _, scheme in { "light", "dark" } do
	ui.command {
		id = `fixture.{scheme}`,
		title = `Fixture: {scheme}`,
		menu = "Fixture",
		run = function()
			ui.theme.follow_system(false)
			ui.theme.current:set(`zeron-{scheme}`)
		end,
	}
end

local NOW = os.time()
sessions.now:set({
	state = "ready",
	here = "d",
	devices = { { id = "d", name = "work-laptop", platform = "macos", here = true, online = true } },
	projects = { { id = "p1", name = "comet-native", device = "d", path = "/Users/me/comet-native", git = true } },
	chats = {
		{ id = "chat-1", title = "Plan the importer", project = "p1", device = "d", branch = "zeron/importer", cwd = "/proj", status = "idle", updated = NOW, created = NOW - 3600 },
	},
	archived = {},
	children = {},
	places = { pinned = {}, sections = {} },
	places_ready = true,
} :: any)
store.catalog:set({
	state = "ready",
	harnesses = { { id = "codex", name = "Codex" } },
	models = { { value = "codex/gpt", label = "GPT", harness = "codex" } },
} :: any)

local running = false
local function publish_session()
	store.session:set({ id = "chat-1", state = "ready", title = "Plan the importer", plan = true, running = running } :: any)
end
publish_session()

-- The plan, as the host says it.
local FIRST = [[
# Import contacts from CSV

The importer reads a CSV export, maps its columns to contact fields and writes the rows in batches.

## Steps

1. Parse the file with the streaming reader, so a large export never sits in memory.
2. Map columns by header name, with `email` required and the rest optional.
3. Write in batches of 500 inside one transaction per batch.

## Risks

- Duplicate emails: skip and report them, never overwrite.
- A malformed row stops its batch only.

```sql
create unique index contacts_email on contacts (lower(email));
```
]]
local SECOND = "# Import contacts, take two\n\nThe same importer, with a dry run first.\n"
local function say(plan: any)
	api.plan:set(plan)
end
ui.command { id = "plan_tail", title = "The chat's newest entries only", run = function()
	say({ id = "chat-1", whole = false, awaiting = false, todos = false })
end }
ui.command { id = "plan_none", title = "The whole transcript, no write-up", run = function()
	say({ id = "chat-1", whole = true, awaiting = false, todos = false })
end }
ui.command { id = "plan_first", title = "A write-up, waiting to be built", run = function()
	say({ id = "chat-1", whole = true, markdown = FIRST, awaiting = true, todos = true })
end }
ui.command { id = "plan_second", title = "A newer write-up", run = function()
	say({ id = "chat-1", whole = true, markdown = SECOND, awaiting = true, todos = false })
end }
ui.command { id = "plan_built", title = "Written to the tree since", run = function()
	say({ id = "chat-1", whole = true, markdown = FIRST, awaiting = false, todos = true })
end }
ui.command { id = "plan_elsewhere", title = "Another chat's plan", run = function()
	say({ id = "chat-2", whole = true, markdown = SECOND, awaiting = true, todos = false })
end }
ui.command { id = "plan_closed", title = "No chat", run = function()
	say(nil)
end }
ui.command { id = "running_on", title = "A turn runs", run = function()
	running = true
	publish_session()
end }
ui.command { id = "running_off", title = "No turn runs", run = function()
	running = false
	publish_session()
end }

-- The composer's unsent choices (screens/chat/composer keeps them here).
ui.command { id = "pick", title = "An unsent model and effort", run = function()
	shared.picks:set({ ["chat-1"] = { model = "codex/gpt", effort = "high", options = { mode = "plan" } } })
end }
local picks_left = ui.state("test_picks", 0)
ui.effect(function()
	local n = 0
	for _ in shared.picks:get() do
		n += 1
	end
	picks_left:set(n)
end)

-- Build's host call.
local build_fails = false
api.build = function(id: string, pick: any): any
	local p = pick or {}
	local mode = if p.options then p.options.mode else nil
	note(`build:{id}:{p.model or ""}:{p.harness or ""}:{p.effort or ""}:{mode or ""}`)
	if build_fails then
		return settled(false, { message = "offline" })
	end
	return settled(true, nil)
end
ui.command { id = "build_fails", title = "Build fails", run = function()
	build_fails = true
end }
ui.command { id = "build_works", title = "Build works", run = function()
	build_fails = false
end }

local Panel = require("@app/screens/panel")
route.open_session("chat-1")

-- The rule that brings the tab forward, each case (the old
-- `only_a_write_up_the_previous_frame_lacked_brings_the_pane_forward`).
local Plan = require("@app/screens/panel/plan")
ui.state("test_arrived", {
	lacked_then_has = Plan.arrived(false, true),
	lacked_then_lacks = Plan.arrived(false, false),
	had_then_has = Plan.arrived(true, true),
	first_look_has = Plan.arrived(nil, true),
})

local session = ui.state("test_plan_session", { id = "chat-1", cwd = "/proj" } :: any)

return ui.column {
	w_full = true,
	h_full = true,
	bg = "$zeron.window",
	-- (As the shell's root: every focus, and every key nothing took.)
	on_focus = function()
		Panel.focus_moved()
	end,
	on_key = function(e): boolean
		return Panel.home_key(e)
	end,
	ds.toast.Host {},
	Panel.Panel {
		session = session,
		project = { id = "p1", path = "/proj", name = "comet-native" },
		grow = 1,
		w_full = true,
		min_h = 0,
	},
}
