-- (Forge: `turn-recovery`.) The composer's recovery notices' host half
-- (src/chat/turn_recovery.rs), one place, so a fixture stands in for it.
--
--   api.turn:get()        the open chat's: `{ id, stopped?, silent? }`, nil
--                         with no chat open. `stopped`: the id of the reply a
--                         Stop cut short, while no turn runs. `silent`:
--                         `{ message, text }`, a prompt sent from this window
--                         whose turn ended having shown nothing, said until
--                         taken.
--   api.taken(id, message)  `silent` was taken: put back in the composer, or
--                         let go for what's there now.

local M = {}

M.turn = ui.shared("forge.turn", nil :: any)

function M.taken(id: string, message: string)
	pcall(ui.invoke, "forge.turn.taken", { id = id, message = message })
end

return M
