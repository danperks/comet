-- Forge (`subagent-wait`): what a live turn's foot says while it only waits
-- on the subagents it spawned: "Waiting for 2 subagents…", quiet, in its
-- working word's place: no flavour word, spinner or clock, since the agent
-- itself is not working.
--
-- The host counts them (src/forge_subagent_wait.rs: the reply ends on a
-- spawn or its narration, no other tool runs, and that many subagents still
-- do) and puts the count on the reply's row as `forge_waiting`. This is the
-- line for it, said by screens/chat/turn_glue once the turn's own state
-- (screens/chat/turn_state: its host gone, its machine asleep) has nothing to
-- say.
--
--   SubagentWait.line(m, sending) → nil (its working word) | { text = "Waiting for 1 subagent…" }
--
-- Pure: a test requires it alone, in a VM with no `ui`, and reads the English.

local M = {}

local function say(n: number): string
	if (ui :: any) == nil then
		return if n == 1 then "Waiting for 1 subagent…" else `Waiting for {n} subagents…`
	end
	return ui.t("chat.turn_state.waiting_subagents", { n = n }):get()
end

-- (`sending`: a prompt whose reply hasn't begun: nothing is waited on yet.)
function M.line(m: any, sending: boolean): { text: string }?
	if sending or m == nil or m.streaming ~= true then
		return nil
	end
	local n = m.forge_waiting
	if type(n) ~= "number" or n < 1 then
		return nil
	end
	return { text = say(n) }
end

return M
