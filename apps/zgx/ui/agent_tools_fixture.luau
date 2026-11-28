-- The chat page (ui/chat_fixture.luau) with the agent tools' host calls
-- stubbed (ui/agent_tools_stub.luau) and the window's part of them running
-- (screens/agent_tools): what tests/agent_tools_*.test.luau drive. A test
-- publishes what the engine would list (`fork.secure_input`, …) and reads
-- what was asked of the host from `agent_tools_stub_calls`; a chime played
-- is in `settings_stub_calls` ("sound.play:request").

require("./settings_stub")
require("./agent_tools_stub")
local node = require("./chat_fixture")
require("@app/screens/agent_tools")

-- The browser tab with nowhere to open (no chat or page showing): it takes
-- no link, as the shell's does then.
ui.command {
	id = "no_panel",
	title = "The browser tab takes nothing",
	run = function()
		local Links = require("@ds/links")
		Links.panel = function(_url: string): boolean
			return false
		end
	end,
}

return node
