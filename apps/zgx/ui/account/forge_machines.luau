-- Forge (`machines`): a machine's vitals, as its own engine says them
-- (src/forge_machines.rs), kept here as the Machines page charts them
-- (screens/machines). The rules are screens/machines/rules: a feed a
-- machine, seeded from the machine's history and extended by each poll.
--
-- A machine is its device's id. The host's calls go through `M.call`, so a
-- fixture can answer as the host would (ui/forge_machines_stub.luau).
--
--   machines.range            the window the charts show ("5m", "1h",
--                             "24h"), a state
--   machines.feed(device)     its feed (tracked): { status, latest, points,
--                             step, range }; `peek(device)`, not followed
--   machines.poll(device, path?)   asks it once: its history first while
--                             the chart has none, then a reading. `path`: a
--                             folder there whose volume is measured too
--   machines.away(device)     it's offline: not asked, and said so
--   machines.set_range(device, range)   another window: the chart starts
--                             over on that machine's history of it
--
-- Nothing here runs on its own: the page polls a machine while it shows it
-- (every `POLL_MS`), and stops as it's hidden.

local rules = require("@app/screens/machines/rules")

local M = {}

function M.call(name: string, arg: any?): any
	return ui.call(name, arg)
end

-- How often the page asks the machine it shows, in ms.
M.POLL_MS = rules.POLL_MS

M.range = ui.state("forge.machines.range", rules.RANGE)

-- By device.
local feeds = ui.state("forge.machines.feeds", {} :: { [string]: rules.Feed })
-- Each machine's history on its way, by the range asked for: asked once.
local asking: { [string]: string } = {}

local function word(err: any): string
	local said = if type(err) == "table" then err.message else err
	return if type(said) == "string" and said ~= "" then said else "failed"
end

local function now_of(device: string): rules.Feed
	return feeds:peek()[device] or rules.feed(M.range:peek())
end

local function put(device: string, feed: rules.Feed)
	if feeds:peek()[device] ~= feed then
		feeds:set_key({ device }, feed)
	end
end

-- Its feed as it stands, not followed.
M.peek = now_of

function M.feed(device: string): rules.Feed
	return feeds:get()[device] or rules.feed(M.range:get())
end

local function load_history(device: string)
	local range = now_of(device).range
	if asking[device] == range then
		return
	end
	asking[device] = range
	M.call("forge.machines.history", { device = device, range = range }):after(function(history: any)
		if asking[device] == range then
			asking[device] = nil
		end
		if type(history) == "table" and type(history.points) == "table" then
			put(device, rules.seed(now_of(device), range, history))
		end
	end, function(err: any)
		if asking[device] == range then
			asking[device] = nil
		end
		put(device, rules.apply_error(now_of(device), word(err)))
	end)
end

function M.poll(device: string, path: string?)
	local feed = now_of(device)
	if feed.range ~= M.range:peek() then
		feed = rules.reset_range(feed, M.range:peek())
		put(device, feed)
	end
	if #feed.points == 0 and feed.status ~= "unsupported" then
		load_history(device)
	end
	M.call("forge.machines.metrics", { device = device, path = path }):after(function(sample: any)
		if type(sample) == "table" and type(sample.t) == "number" then
			put(device, rules.apply_sample(now_of(device), sample))
		end
	end, function(err: any)
		put(device, rules.apply_error(now_of(device), word(err)))
	end)
end

-- A machine known to be away isn't asked: its chart keeps what it had, and
-- one with nothing says it can't be reached.
function M.away(device: string)
	put(device, rules.apply_error(now_of(device), "offline"))
end

function M.set_range(device: string?, range: string)
	if M.range:peek() == range then
		return
	end
	M.range:set(range)
	if device then
		put(device, rules.reset_range(now_of(device), range))
		load_history(device)
	end
end

return M
