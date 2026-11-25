-- Forge (cancelled-send-marker): a message Stop cancelled before it ran.
-- The engine takes a send or a steer held for the stopped turn out of the
-- queue and writes it into the transcript as it was (src/chat/not_sent.rs:
-- `not_sent` on its row). Without a mark it would read as said and ignored,
-- so its words are dimmed and a line under them says why, with a way to
-- send it again. Ported from the GPUI app (crates/ui `transcript.rs`
-- `NOT_SENT_CAPTION`, `TranscriptEvent::Resend`).
--
--   UserMessage { …, opacity = NotSent.dim(row) }
--   NotSent.line(row, on_again)     under the bubble

local locale = require("@self/locale")

local M = {}

-- Whether `m`, a transcript's message, is one.
function M.is(m: any): boolean
	return m ~= nil and m.role == "user" and m.not_sent == true
end

-- Its words' opacity: dimmed while it's marked (the GPUI app's 0.55).
function M.dim(row: State<any>): () -> number
	return function(): number
		return if M.is(row:get()) then 0.55 else 1
	end
end

-- Under its words: why they're dimmed, and "Send again" (`on_again`, the
-- message's id: its words go as a new message).
function M.line(row: State<any>, on_again: ((id: string) -> ())?): Node
	return ui.show(function(): boolean
		return M.is(row:get())
	end, ui.row {
		class = "message-not-sent",
		w_full = true,
		justify = "end",
		items = "center",
		gap = "$space.2",
		mt = "$space.1",
		selectable = false,
		ui.text {
			locale.t("ds.transcript.forge_not_sent"),
			text_size = "$font.size.xs",
			color = "$text.tertiary",
		},
		if on_again
			then ui.button {
				label = locale.t("ds.transcript.forge_send_again"),
				p = 0,
				bg = "#00000000",
				active = { bg = "#00000000" },
				hover = { bg = "#00000000", underline = true },
				cursor = "pointer",
				selectable = false,
				text_size = "$font.size.xs",
				color = "$text.secondary",
				on_click = function()
					on_again(row:peek().id)
				end,
				on_press = function() end,
				on_release = function() end,
				locale.t("ds.transcript.forge_send_again"),
			}
			else nil,
	})
end

return M
