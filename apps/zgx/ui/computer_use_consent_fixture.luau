-- The computer-use consent sheet, mounted on its own with a request made up
-- here (no engine in a test host): what
-- tests/agent_tools_computer_use_consent.test.luau drives. The host's
-- `fork.computer_use.consent` is set here; its one action is logged
-- (`calls`) and answered as the host would: the sheet busy, then (the
-- engine having taken it) nothing left to show, or, with `refuse` run
-- first, the error.

ui.theme.strict("warn")
local ds = require("@ds")
ds.setup()
local consent = require("@screens/chat/tools/computer_use_consent")

local shown = ui.shared("fork.computer_use.consent", { busy = false } :: any)

local REQUEST = { id = "r1", chat = "s2", title = "Fix the login page", reason = "Check the login page renders after the change." }

local said: { string } = {}
local calls = ui.state("calls", "")
local refuse = false

ui.actions {
	["fork.computer_use.decide"] = function(arg: any)
		table.insert(said, `decide:{tostring(arg.allow)}`)
		calls:set(table.concat(said, ","))
		if refuse then
			shown:set({ busy = false, request = table.clone(REQUEST), error = "not_here" } :: any)
		else
			shown:set({ busy = false } :: any)
		end
	end,
}

ui.command {
	id = "refuse",
	title = "The engine won't take the next answer",
	run = function()
		refuse = true
	end,
}
ui.command {
	id = "untitled",
	title = "A request from a chat with no title yet",
	run = function()
		local request = table.clone(REQUEST)
		request.id, request.title = "r2", ""
		shown:set({ busy = false, request = request } :: any)
	end,
}

shown:set({ busy = false, request = table.clone(REQUEST) } :: any)

return ui.column {
	w = 460,
	h = 400,
	consent.View(),
}
