-- Forge: the rules of a Zeron Agent's forms, as the old desktop held them
-- (crates/ui agents.rs): which projects may join a new Agent's scope, where
-- it would live, why its form can't be sent yet, a limit's bounds, what a
-- tile not made yet shows. Rules only: no host and no state behind them
-- (account/forge_agents gives them out, the tests read them directly).

local M = {}

export type Glyph = { kind: "icon" | "text" | "initial", value: string }
-- A project, as far as these read one (account/sessions' `Project`).
export type Project = { id: string, device: string, [string]: any }

-- The longest name an Agent takes (`zeron_proto::agents::MAX_AGENT_NAME_CHARS`).
M.MAX_NAME = 60

local function trim(s: string): string
	return string.match(s, "^%s*(.-)%s*$") or ""
end

-- What a tile shows for a look not saved yet (the sheet's, as it's typed):
-- the icon picked, else the name's initial (`look::glyph`; nothing typed,
-- the blank tile).
function M.glyph_of(icon: string?, name: string): Glyph
	if icon and icon ~= "" then
		return { kind = "icon", value = icon }
	end
	local trimmed = trim(name)
	local at = utf8.offset(trimmed, 2)
	local first = if at then string.sub(trimmed, 1, at - 1) else trimmed
	return { kind = "initial", value = string.upper(first) }
end

-- Whether `candidate` may join the picked projects: an Agent runs on one
-- host, so once a project is picked only that device's qualify.
function M.project_selectable(projects: { Project }, picked: { string }, candidate: Project): boolean
	local first = picked[1]
	if first == nil then
		return true
	end
	for _, p in projects do
		if p.id == first then
			return p.device == candidate.device
		end
	end
	return true
end

-- `picked` with `id` toggled; a project on another device than the first
-- pick's is refused (the same list back).
function M.toggle_project(projects: { Project }, picked: { string }, id: string): { string }
	local out = table.clone(picked)
	local at = table.find(out, id)
	if at then
		table.remove(out, at)
		return out
	end
	for _, p in projects do
		if p.id == id then
			if M.project_selectable(projects, picked, p) then
				table.insert(out, id)
			end
			break
		end
	end
	return out
end

-- The device a new Agent would live on: its projects' device, else this one.
function M.draft_host(projects: { Project }, picked: { string }, here: string?): string?
	local first = picked[1]
	if first then
		for _, p in projects do
			if p.id == first then
				return p.device
			end
		end
	end
	return here
end

-- Why the form can't be sent yet: "empty" or "long" (its name), "harness"
-- (none to run the coordinator on); nil when it can.
function M.draft_problem(name: string, harness: string?): string?
	local trimmed = trim(name)
	if trimmed == "" then
		return "empty"
	end
	if (utf8.len(trimmed) or #trimmed) > M.MAX_NAME then
		return "long"
	end
	if harness == nil or harness == "" then
		return "harness"
	end
	return nil
end

-- A limit stepper's next value, kept within 1..max.
function M.step_limit(value: number, by: number, max: number): number
	return math.clamp(value + by, 1, max)
end

-- An Agent's row while its coordinator sleeps (agent-row-sleep; the old
-- `AgentStatus::row_line` and `shows_sleep`): the sleep's countdown, the
-- transcript's own words, takes the place of Idle and Paused. Needs you, a
-- turn running, an error and a reply not seen yet still win: those are why
-- the row is not just waiting. `kind` is the row's status
-- (account/forge_agents' `Status.kind`), `sleep` the countdown ("" or nil,
-- not asleep).
function M.shows_sleep(kind: string, sleep: string?): boolean
	return (kind == "paused" or kind == "idle") and sleep ~= nil and sleep ~= ""
end

-- The row's subline: `label` (its status in words), or the countdown.
function M.row_line(kind: string, label: string, sleep: string?): string
	return if M.shows_sleep(kind, sleep) then sleep :: string else label
end

-- How long (ms) until a countdown with `left` ms to go reads differently
-- (screens/chat/tools/sleep `gap`: seconds under a minute and a half, then
-- whole minutes), so a row's clock moves only then; none once it's due
-- ("Waking up…" until the sleep leaves the list).
function M.sleep_turns_in(left: number): number?
	if left <= 0 then
		return nil
	end
	if left < 90000 then
		-- (To the next second, and to "Waking up…" at none left.)
		return left % 1000 + 1
	end
	-- The next minute down, or a minute and a half's turn to seconds.
	return math.min(left % 60000, left - 90000) + 1
end

-- Agents in the sidebar's order: those named in `saved` first, in that order
-- (skipping stale or archived ids and duplicates), followed by any unseen
-- agents in their default registry order (oldest first).
function M.ordered_agents<T>(list: { T }, saved: { string }?): { T }
	if saved == nil or #saved == 0 then
		return table.clone(list)
	end
	local by_id: { [string]: T } = {}
	for _, a in list do
		by_id[(a :: any).id] = a
	end
	local out: { T } = {}
	local seen: { [string]: boolean } = {}
	for _, id in saved do
		local a = by_id[id]
		if a ~= nil and not seen[id] then
			seen[id] = true
			table.insert(out, a)
		end
	end
	for _, a in list do
		local id = (a :: any).id
		if not seen[id] then
			seen[id] = true
			table.insert(out, a)
		end
	end
	return out
end

-- `ids` with `dragged_id` moved to `target_id`'s index; a new list, or a copy
-- unchanged when either id is absent or already there.
function M.move_agent(ids: { string }, dragged_id: string, target_id: string): { string }
	local out = table.clone(ids)
	local from = table.find(out, dragged_id)
	local to = table.find(out, target_id)
	if not from or not to or from == to then
		return out
	end
	table.remove(out, from)
	table.insert(out, to, dragged_id)
	return out
end

return M
