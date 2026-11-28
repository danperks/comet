-- Forge: the remote control window, mounted on its own (no engine and no
-- second window in a test host): what tests/remote_control.test.luau
-- drives. Its host is ui/remote_stub.luau and ui/screen_stub.luau.

ui.theme.strict("warn")
local ds = require("@ds")
ds.setup()
require("./screen_stub")
local remote = require("@screens/remote")

return ui.column {
	w_full = true,
	h_full = true,
	bg = "$background",
	remote.View(),
}
