-- Forge (open-chat-trace): the last phase of `ZERON_TRACE_OPEN_CHAT=1`
-- (src/chat/open_trace.rs), the one only the window's scripts can tell: the
-- open chat's rows have been drawn. With the knob on (the host's
-- `forge.trace.open_chat`), each time the rows change the host is told a
-- frame later (`ui.after(0)`: the frame that laid them out and drew them
-- is done); it says the first after an open's rows as `first_paint`. Off,
-- as it is for everyone but a developer asking, this does nothing at all.

local M = {}

local TRACING = ui.shared("forge.trace.open_chat", false):peek() == true

-- (A field, so a fixture can hear it told.)
function M.painted()
	pcall(ui.invoke, "chat.trace.painted")
end

if TRACING then
	local messages = ui.shared("chat.messages", {} :: { any })
	ui.effect(function()
		if #messages:get() > 0 then
			-- (A timer made in an effect belongs to its run: rows changing
			-- again before the frame is the same wait, for the newer rows.)
			ui.after(0, function()
				M.painted()
			end)
		end
	end)
end

return M
