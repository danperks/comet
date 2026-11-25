-- Forge (turn-recovery): the composer's two recovery rules, with nothing of
-- the interface in them (tests/forge_turn_recovery requires this). The
-- host's half is src/chat/turn_recovery.rs: it says when a prompt's turn
-- showed nothing (`silent`) and when a reply was cut short (`stopped`);
-- what's in the composer is the script's to weigh. Ported from the GPUI app
-- (crates/ui `composer/turn_recovery.rs`: `settle_action`'s empty box,
-- `continue_offered`, the caption's `edited`).

local M = {}

-- What Continue sends. A stopped turn is over (there is no unpause), so
-- continuing is a fresh turn on the same session, which reads this with its
-- half-written answer still in context. (The host knows the prompt by these
-- words, and doesn't watch its turn: they aren't the person's.)
M.RESUME_PROMPT = "Continue where you left off."

-- Whether a prompt whose turn showed nothing goes back in the composer:
-- only into an empty one. What's typed or attached there now outranks it.
function M.hands_back(text: string, cargo: number): boolean
	return text == "" and cargo == 0
end

-- A prompt handed back: where, and its words.
export type Handed = { chat: string, draft: string }

-- Whether its line still shows: in its chat, until its words are edited.
function M.handed_shows(handed: Handed?, chat: string?, text: string): boolean
	return handed ~= nil and handed.chat == chat and handed.draft == text
end

export type Offer = {
	-- The reply a Stop cut short, as the host says it (nil: none).
	stopped: string?,
	running: boolean,
	-- How many messages wait in the queue.
	queued: number,
	text: string,
	cargo: number,
	-- The composer is on something else: a queued message being edited, a
	-- question or an approval showing.
	busy: boolean,
}

-- Whether Continue is offered: a stopped turn with a partial answer, no
-- turn running, nothing queued to run instead, and nothing typed or
-- attached to replace it.
function M.continue_offered(o: Offer): boolean
	return o.stopped ~= nil and not o.running and o.queued == 0 and not o.busy and o.cargo == 0 and string.match(o.text, "^%s*$") ~= nil
end

return M
