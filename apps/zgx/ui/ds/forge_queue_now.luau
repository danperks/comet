-- Forge (queue-send-now): which queued message an empty Enter sends now,
-- stopping the turn that runs. Dan's rule (2026-11-20): Enter queues, and
-- Enter on an empty composer sends the next queued message now, so a message
-- typed and entered twice is queued, then sent at once.
--
-- The next one is the top of the queue, the one that would run when the turn
-- ends (crates/ui `queue_pop.rs` `pop_target` in the GPUI app): not the
-- newest, and not one behind a row that can't go. A row can go where the
-- host said so (`now`, apps/zgx/src/chat/queue_now.rs: its engine sends a
-- queued row on request and nothing holds it) and it isn't in the composer
-- being edited, held elsewhere, or kept back.

local M = {}

export type Row = {
	id: string,
	now: boolean?,
	editing: boolean?,
	locked: string?,
	waiting: string?,
}

-- Whether `row` can be sent now.
function M.sendable(row: Row?): boolean
	return row ~= nil and row.now == true and row.editing ~= true and row.locked == nil and row.waiting == nil
end

-- The row an empty Enter sends: the queue's first, if it can go.
function M.head(queue: { Row }?): string?
	local first = if queue then queue[1] else nil
	return if first and M.sendable(first) then first.id else nil
end

return M
