-- Forge (turn-recovery): what a finished turn left to say, ported from the
-- GPUI app (crates/ui `composer/turn_recovery.rs`).
--
-- A prompt whose turn ended without showing anything goes back in the empty
-- composer, a line under the transcript saying why it reappeared (it goes as
-- the words are edited). A turn stopped part-way through an answer offers
-- "Stopped. Continue", which sends "Continue where you left off." on the
-- same session. Both are said under the conversation's last row (the
-- transcript's `tail`), where the old app's caption sat over its composer.
--
--   TurnRecovery.bind { chat = fn, text = state, cargo = state,
--     queued = fn, running = fn, busy = fn, send = send }     the composer's
--   T.Transcript { tail = TurnRecovery.tail(under) }            the page's
--
-- The host says what the turn left (screens/chat/forge_turn_api); the rules
-- are screens/chat/forge_turn_rules.

local api = require("@app/screens/chat/forge_turn_api")
local Rules = require("@app/screens/chat/forge_turn_rules")

local M = {}

export type Bind = {
	-- The chat the composer writes to (nil: a new one).
	chat: () -> string?,
	-- Its draft: the words, and what it carries.
	text: State<string>,
	cargo: State<{ any }>,
	-- How many messages wait in its queue; whether its turn runs; whether
	-- the composer is on something else (an edit, a question).
	queued: () -> number,
	running: () -> boolean,
	busy: () -> boolean,
	-- Sends words as the composer does (Continue's).
	send: (text: string) -> (),
}

-- What the window's composer has to say under its chat: a prompt handed
-- back ("handed"), or a stopped turn to continue ("stopped").
local said = ui.state("forge_turn_said", nil :: ("handed" | "stopped")?)
-- Continue, as that composer sends it.
local resume: (() -> ())? = nil

function M.bind(b: Bind)
	-- The prompt handed back, while its line shows.
	local handed = ui.state("forge_turn_handed", nil :: Rules.Handed?)

	-- The host says a prompt's turn showed nothing: back in the composer if
	-- it's empty, and taken either way (what's there now outranks it).
	ui.effect(function()
		local turn = api.turn:get()
		local silent = turn and turn.silent
		if not silent or turn.id ~= b.chat() then
			return
		end
		if Rules.hands_back(b.text:peek(), #b.cargo:peek()) then
			ui.batch(function()
				b.text:set(silent.text)
				handed:set { chat = turn.id, draft = silent.text }
			end)
		end
		api.taken(turn.id, silent.message)
	end)
	-- Its words edited, or another chat shown: the line goes for good.
	ui.effect(function()
		local now = handed:get()
		if now and not Rules.handed_shows(now, b.chat(), b.text:get()) then
			handed:set(nil)
		end
	end)

	local function offered(): boolean
		local turn = api.turn:get()
		local chat = b.chat()
		return turn ~= nil
			and chat ~= nil
			and turn.id == chat
			and Rules.continue_offered {
				stopped = turn.stopped,
				running = b.running(),
				queued = b.queued(),
				text = b.text:get(),
				cargo = #b.cargo:get(),
				busy = b.busy(),
			}
	end

	ui.effect(function()
		if Rules.handed_shows(handed:get(), b.chat(), b.text:get()) then
			said:set("handed")
		elseif offered() then
			said:set("stopped")
		else
			said:set(nil)
		end
	end)
	resume = function()
		if offered() then
			b.send(Rules.RESUME_PROMPT)
		end
	end
end

local function caption(key: string): Node
	return ui.text {
		ui.t(key),
		text_size = "$font.size.xs",
		color = "$text.tertiary",
	}
end

-- The transcript's tail: the line, over what else the page says there
-- (`under`). No height while there's nothing to say.
function M.tail(under: (() -> Node)?): () -> Node
	return function(): Node
		return ui.column {
			w_full = true,
			-- Under the prompt that came back, on its side.
			ui.show(function(): boolean
				return said:get() == "handed"
			end, ui.row {
				id = "forge-turn-handed",
				role = "status",
				w_full = true,
				justify = "end",
				mt = "$space.2",
				selectable = false,
				caption("chat.forge_turn.handed_back"),
			}),
			-- Under the reply cut short, on its side.
			ui.show(function(): boolean
				return said:get() == "stopped"
			end, ui.row {
				id = "forge-turn-stopped",
				w_full = true,
				items = "center",
				gap = "$space.2",
				mt = "$space.2",
				selectable = false,
				caption("chat.forge_turn.stopped"),
				ui.button {
					label = ui.t("chat.forge_turn.continue"),
					p = 0,
					bg = "#00000000",
					active = { bg = "#00000000" },
					hover = { bg = "#00000000", underline = true },
					cursor = "pointer",
					selectable = false,
					text_size = "$font.size.xs",
					color = "$text.secondary",
					on_click = function()
						if resume then
							resume()
						end
					end,
					on_press = function() end,
					on_release = function() end,
					ui.t("chat.forge_turn.continue"),
				},
			}),
			if under then under() else nil,
		}
	end
end

return M
