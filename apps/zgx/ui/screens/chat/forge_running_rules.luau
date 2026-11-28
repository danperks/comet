-- Forge (`running-subagents-card`): which of a chat's side chats its
-- running card lists, in what order, and what each row says. The GPUI app's
-- `running_children.rs`, over the rows `sessions` publishes
-- (account/sessions: `now.chats`, `now.children`, `now.devices`; a working
-- child carries `forge_running`, src/forge_running_children.rs).
--
--   Rules.rows(now, parent, busy)   the rows, newest turn first; none for a
--                                   side chat, an archived or unlisted chat,
--                                   or one whose own turn is on
--   Rules.heading(n)                "1 running", "3 running"
--   Rules.elapsed(secs)             "<1m", "12m", "3h", "2d"
--   Rules.subline(activity, secs)   its activity, else "Starting…" for its
--                                   first minute, else nothing
--
-- Pure: a test requires it alone, in a VM with no `ui`, and reads the English.

local M = {}

-- A child this young with nothing to show yet reads "Starting…"; an older
-- quiet one has no subline at all.
M.STARTING_SECS = 60

export type Row = {
	id: string,
	-- Its title whole, as the lanes' lists have it: what opening it names.
	name: string,
	-- `start_worker`'s `t-NN`, apart from its title so titles fit.
	tag: string?,
	title: string,
	-- Its device's name, when it runs on another one.
	device: string?,
	-- When its turn began (Unix seconds), where its session says.
	started: number?,
	-- What it is doing, one line; "" with nothing to show yet.
	activity: string,
}

local function say(key: string, english: string, args: { [string]: any }?): string
	if (ui :: any) == nil then
		return english
	end
	return ui.t(key, args):get()
end

function M.heading(n: number): string
	return say("chat.forge_running.heading", `{n} running`, { n = n })
end

-- Coarse, for a row's trailing slot.
function M.elapsed(secs: number): string
	secs = math.max(0, math.floor(secs))
	if secs < 60 then
		return say("chat.forge_running.under_minute", "<1m")
	elseif secs < 3600 then
		return say("time.short.minutes", `{secs // 60}m`, { n = secs // 60 })
	elseif secs < 48 * 3600 then
		return say("time.short.hours", `{secs // 3600}h`, { n = secs // 3600 })
	end
	return say("time.short.days", `{secs // 86400}d`, { n = secs // 86400 })
end

function M.subline(activity: string, secs: number?): string?
	if activity ~= "" then
		return activity
	end
	if secs == nil or secs < M.STARTING_SECS then
		return say("chat.forge_running.starting", "Starting…")
	end
	return nil
end

-- `now`: sessions' value. `parent`: the chat shown. `busy`: its own turn is
-- on in this window (a prompt on its way included), whatever its row says
-- yet. A working parent shows its own working line instead: the card is for
-- the wait after it.
function M.rows(now: any, parent: string?, busy: boolean): { Row }
	if parent == nil or busy or type(now) ~= "table" then
		return {}
	end
	-- (`chats`: the top-level ones that aren't archived. A side chat isn't
	-- among them, so the card never nests.)
	local top: any = nil
	for _, c in now.chats or {} do
		if c.id == parent then
			top = c
			break
		end
	end
	if top == nil or top.status == "working" then
		return {}
	end
	local names: { [string]: string } = {}
	for _, d in now.devices or {} do
		names[d.id] = d.name
	end
	local rows: { Row } = {}
	-- (Its children: direct, and not archived.)
	for _, c in (now.children or {})[parent] or {} do
		if c.status == "working" then
			local r = c.forge_running or {}
			table.insert(rows, {
				id = c.id,
				name = c.title,
				tag = r.tag,
				title = r.title or c.title,
				device = if c.device ~= now.here then names[c.device] else nil,
				started = r.started,
				activity = r.activity or "",
			})
		end
	end
	table.sort(rows, function(a: Row, b: Row): boolean
		-- Newest turn first; one whose start isn't known, last.
		local sa, sb = a.started or -math.huge, b.started or -math.huge
		if sa ~= sb then
			return sa > sb
		end
		return a.id < b.id
	end)
	return rows
end

return M
