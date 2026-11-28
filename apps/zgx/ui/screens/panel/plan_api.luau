-- (Forge: `plan-view`.) The Plan tab's host half (src/chat/plan_view.rs),
-- one place, so a fixture stands in for it.
--
--   api.plan:get()        the open chat's plan, as the host reads it from the
--                         transcript: `{ id, whole, markdown?, awaiting,
--                         todos }`, nil with no chat open. `markdown`: its
--                         newest write-up (none: no plan yet). `awaiting`:
--                         nothing was written to the tree since, so it waits
--                         to be built. `whole`: the whole transcript was read
--                         (a chat opens on its newest entries; until the rest
--                         come, "no plan" isn't known).
--   api.build(id, pick?)  leaves plan mode and sends the build prompt (a
--                         promise). `pick`: the composer's unsent choices
--                         for the chat (`{ model?, harness?, effort?, fast?,
--                         options? }`), which go with the message as they
--                         would with one typed. Nothing happens while a turn
--                         runs. A refusal's `message`: "missing" (no plan, no
--                         such chat), "offline", "failed", or "unsupported"
--                         from a host without the call.

local M = {}

M.plan = ui.shared("forge.plan", nil :: any)

function M.build(id: string, pick: { [string]: any }?): any
	local arg: { [string]: any } = if pick then table.clone(pick) else {}
	arg.id = id
	local ok, promise = pcall(ui.call, "forge.plan.build", arg)
	if ok then
		return promise
	end
	return {
		after = function(_self: any, _done: any, failed: ((any) -> ())?)
			if failed then
				failed({ message = "unsupported" })
			end
		end,
	}
end

return M
