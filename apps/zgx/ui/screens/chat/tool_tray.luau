-- What an agent's tools ask of the person in the chat shown, in cards over
-- the docked composer (account/agent_tools; the GPUI app drew them in the
-- transcript's trailer): control of this Mac asked for or approved
-- (tools/computer_use), a secret asked for (tools/secure_input), and the
-- line that says the chat is asleep (tools/sleep), nearest the composer.
-- The transcript keeps their room clear (`room`, added to its `foot`), as
-- it does the composer's.
--
--   Tray.room()                 the height the cards take over the composer
--                               (0 with none), followed
--   Tray.Tray(chat, dock_h)     the cards for `chat()` (its id), standing on
--                               a composer `dock_h()` tall
--
-- The chat page's (screens/chat/session). A split's pane and a side chat's
-- tab (screens/chat/lane_tab) don't show it yet.

local Dock = require("@app/screens/chat/dock")
local ComposerDock = require("@ds/composer_dock")
local shared = require("@app/screens/chat/shared")
local prefs = require("@app/screens/settings/prefs")
local tools = require("@account/agent_tools")
local SecureInput = require("@app/screens/chat/tools/secure_input")
local Sleep = require("@app/screens/chat/tools/sleep")
local ComputerUse = require("@app/screens/chat/tools/computer_use")

local M = {}

-- Between the cards, and from the last to the composer.
M.GAP = 8

-- The cards' height as last laid out.
local height = ui.state("fork_tool_tray_height", 0)

-- The pills that float over the composer's top (its folded trays', "Todo
-- 2/2"; the transcript's Jump to latest): while either shows, the cards
-- stand on them, not under them.
local function pills(): number
	local showing = shared.pill_width:get() ~= nil or shared.jump_width:get() ~= nil
	return if showing then ComposerDock.PILL_H + ComposerDock.PILL_GAP else 0
end

function M.room(): number
	local h = height:get()
	return if h > 0 then h + M.GAP + pills() else 0
end

type Card = {
	key: string,
	kind: "computer_request" | "computer_approved" | "secure_input" | "sleep",
	computer: tools.ComputerRequest?,
	chat: string?,
	request: tools.SecureInput?,
	sleep: tools.Sleep?,
}

function M.Tray(chat: () -> string?, dock_h: () -> number): Node
	-- The chat's cards, top to bottom: what waits on the person, then what
	-- only says how the chat stands (approved, asleep).
	local cards = ui.computed(function(): { Card }
		local id = chat()
		local out: { Card } = {}
		if id then
			-- A request waiting, else that it's approved (a chat asking
			-- again while approved shows the request).
			local computer = tools.computer_use:get()
			local asked = false
			for _, request in computer.pending do
				if request.chat == id then
					asked = true
					table.insert(out, { key = `computer_request:{request.id}`, kind = "computer_request", computer = request })
				end
			end
			if not asked and table.find(computer.approved, id) then
				table.insert(out, { key = `computer_approved:{id}`, kind = "computer_approved", chat = id })
			end
		end
		for _, request in tools.secure_inputs:get() do
			if request.chat == id then
				table.insert(out, { key = `secure_input:{request.id}`, kind = "secure_input", request = request })
			end
		end
		for _, sleep in tools.sleeps:get() do
			if sleep.id == id then
				table.insert(out, { key = `sleep:{sleep.id}`, kind = "sleep", sleep = sleep })
			end
		end
		return out
	end)
	return ui.overlay {
		absolute = true,
		left = 0,
		right = 0,
		top = 0,
		bottom = 0,
		pointer_events = "none",
		ui.row {
			absolute = true,
			pointer_events = "none",
			left = 0,
			right = 0,
			bottom = function(): number
				return Dock.GAP + dock_h() + pills() + M.GAP
			end,
			px = Dock.SIDES,
			justify = "center",
			ui.column {
				id = "chat-tool-tray",
				w_full = true,
				pointer_events = "auto",
				max_w = function(): number
					return prefs.conversation_width:get()
				end,
				on_resize = function(size: { w: number, h: number })
					if math.abs(height:peek() - size.h) > 0.01 then
						height:set(size.h)
					end
				end,
				-- (Each built once, by its key, and kept as the list moves:
				-- what's typed in a request's field stays. A card follows
				-- what changes of it through `row`.)
				ui.each(cards, function(card: Card, _index: number, row: State<Card>): Node
					if card.kind == "computer_request" then
						return ComputerUse.Request(card.computer :: tools.ComputerRequest)
					elseif card.kind == "computer_approved" then
						return ComputerUse.Approved(card.chat :: string)
					elseif card.kind == "secure_input" then
						return SecureInput(card.request :: tools.SecureInput)
					end
					local first = card.sleep :: tools.Sleep
					return Sleep(first.id, function(): tools.Sleep
						return row:get().sleep or first
					end)
				end, {
					key = function(card: Card): string
						return card.key
					end,
					w_full = true,
					gap = ui.raw(M.GAP, "between the tray's cards"),
				}),
			},
		},
	}
end

return M
