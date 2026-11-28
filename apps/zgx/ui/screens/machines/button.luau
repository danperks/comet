-- Forge (`machines`): the Machines page's button, beside Settings' at the
-- sidebar's foot (ds/sidebar's `forge_foot`): a toggle, on while the page
-- shows; a click opens it on the machine shown last, a click again goes
-- back where the chats were. The GPUI app's `machines-trigger`.

local ds = require("@ds")
local route = require("@app/screens/shell/route")

local M = {}

function M.open(): boolean
	return route.current:get().name == "machines"
end

function M.toggle()
	if route.current:peek().name == "machines" then
		route.leave_settings()
	else
		route.machines()
	end
end

-- `size`, `opacity`: settings' button's (the foot's slot; hidden on the rail).
function M.Button(size: number, opacity: any): Node
	local on = ui.use_state(M.open())
	ui.effect(function()
		local v = M.open()
		if on:peek() ~= v then
			on:set(v)
		end
	end)
	return ds.ToggleButton {
		id = "machines-trigger",
		on = on,
		-- (ToggleButton's label is its tooltip: a string.)
		label = ui.t("forge.machines.title"):get(),
		icon = "monitor",
		tone = "quiet",
		w = size,
		h = size,
		rounded = "$radius.lg",
		shrink = 0,
		opacity = opacity,
		on_change = M.toggle,
	}
end

return M
