-- The composer's trays with what a session runs in the background, for
-- tests/running_tray.test.luau: the list (`test_running_tasks`) set whole
-- each time, as the host publishes it, and the tray open
-- (`test_running_tray`). Here, beside app.luau, as a mounted script loads
-- modules from its own directory down.

ui.theme.strict("warn")
local ds = require("@ds")
local Dock = require("@ds/composer_dock")
ds.setup()

local calls = ui.state("calls", {} :: { string })
local function call(what: string)
	local list = table.clone(calls:peek())
	table.insert(list, what)
	calls:set(list)
end

local mount_gen = ui.state("test_deck_mount", "1" :: string?)
local deck_key = ui.state("test_deck_key", "c1")
local tasks = ui.state("test_running_tasks", {} :: { Dock.Task })
local queue = ui.state("test_deck_queue", {} :: { Dock.Queued })
local todos = ui.state("test_deck_todos", {} :: { Dock.Todo })
local alerts = ui.state("test_deck_alerts", {} :: { Dock.Alert })
local open = ui.state("test_running_tray", nil :: Dock.Tray?)

return ui.column {
	w_full = true,
	h_full = true,
	p = "$space.4",
	justify = "end",
	ui.presence(function(): string?
		return mount_gen:get()
	end, function(): Node
		return Dock.Dock {
			tasks = tasks,
			-- (Empty unless a test fills them: the deck's tabs then.)
			queue = queue,
			todos = todos,
			alerts = alerts,
			on_alert_action = function(id: string)
				call(`alert:{id}`)
			end,
			on_dismiss_alert = function(id: string)
				call(`dismiss:{id}`)
			end,
			open = open,
			key = function(): any
				return deck_key:get()
			end,
			on_stop_task = function(id: string)
				call(`stop:{id}`)
			end,
			on_stop_all = function()
				call("stop_all")
			end,
			on_open_task = function(id: string)
				call(`open:{id}`)
			end,
		}
	end, { w_full = true, shrink = 0 }),
}
