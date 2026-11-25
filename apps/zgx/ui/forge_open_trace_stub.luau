-- Forge (open-chat-trace): the scripts' half of `ZERON_TRACE_OPEN_CHAT`
-- (screens/chat/forge_open_trace) with no host. `stub(on)`: the knob as
-- the host would publish it before the window's scripts load, the open
-- chat's rows drawn from `chat.messages`, and each paint the host would be
-- told of counted in `forge_open_trace_painted`. Its fixtures:
-- forge_open_trace_fixture (on) and forge_open_trace_off_fixture
-- (tests/forge_open_trace.test.luau).

return function(on: boolean): Node
	ui.shared("forge.trace.open_chat", false):set(on)

	local trace = require("@app/screens/chat/forge_open_trace") :: any
	local painted = ui.state("forge_open_trace_painted", 0)
	trace.painted = function()
		painted:set(painted:peek() + 1)
	end

	local messages = ui.shared("chat.messages", {} :: { any })
	return ui.column {
		id = "rows",
		ui.each(messages, function(m: any): Node
			return ui.text { m.text }
		end),
	}
end
