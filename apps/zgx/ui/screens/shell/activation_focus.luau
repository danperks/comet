-- Coming back to the window puts the caret in the composer, as Forge does
-- (the shipping fork's crates/ui shell/activation_focus.rs), so you can
-- type straight after switching to the app. Only when nothing holds the
-- keyboard: a terminal, a file's editor, a rename's field or an open menu
-- keeps it. And only where the composer is where the keys would go:
-- not in Settings or on a plugin's page, not under the palette or New
-- project's, and not while the panel beside the chat had the keyboard last
-- (its tabs, its terminal, its page).
--
--   activation_focus.should_focus(held, composer)   the rule
--   activation_focus.activated()                    the window came back
--
-- (zgx tells a script whether anything has focus, not what: a button
-- clicked last keeps it too, where the old app's buttons took none.)

local M = {}

-- Whether coming back should move the keyboard to the composer: `held`,
-- something has it now; `composer`, the composer is where it would go.
function M.should_focus(held: boolean, composer: boolean): boolean
	return composer and not held
end

-- Whether the composer is where the keys would go, with nothing holding
-- them.
local function composer_next(): boolean
	local route = require("@app/screens/shell/route")
	local view = require("@app/screens/shell/view")
	local boundary = require("@app/screens/shell/boundary")
	local name = route.current:peek().name
	if name ~= "session" and name ~= "home" then
		return false
	end
	if view.palette:peek() or view.add_project:peek() then
		return false
	end
	local panel: any = boundary.load("@app/screens/panel")
	return not (panel and panel.has_keyboard and (panel.has_keyboard :: any)() == true)
end

function M.activated()
	if not M.should_focus(ui.focus_snapshot() ~= nil, composer_next()) then
		return
	end
	local boundary = require("@app/screens/shell/boundary")
	local shared: any = boundary.load("@app/screens/chat/shared")
	if shared and shared.focus then
		shared.focus:add(1)
	end
end

-- (No interface: a test reading the rule alone, as screens/shell/keys.)
if ui ~= nil then
	-- As the window comes to the front, not as it's made (a chat arrived at
	-- has the keys already: screens/chat).
	local was = ui.window.active:peek() ~= false
	ui.effect(function()
		local now = ui.window.active:get() ~= false
		local came_back = now and not was
		was = now
		if came_back then
			-- (After the effect: it follows the window alone, not what
			-- the rule reads.)
			ui.after(0, M.activated)
		end
	end)
end

return M
