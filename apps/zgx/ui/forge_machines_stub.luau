-- Forge: a machine's vitals (account/forge_machines, src/forge_machines.rs),
-- answered here as the host would with no engine. The settings' stub
-- requires it, so the Machines page builds headless
-- (tests/forge_machines.test.luau).
--
-- What was asked, in order, is `forge_machines_stub_calls`
-- ("metrics:device:path" and "history:device:range" each). Each reading is
-- two seconds after the last, from a fixed moment; a history ends there.
-- Each terminal started is `forge_machines_stub_terminals`
-- ("device:space or chat:root" each), then started as the fixture starts
-- one. `ui.command`s change what a machine answers from now on:
--   forge_machines_stub.unsupported   its Zeron has no such call
--   forge_machines_stub.offline       it can't be reached
--   forge_machines_stub.bare          it measures nothing but its processor
--   forge_machines_stub.ok            it answers again, in full

local machines = require("@account/forge_machines")

local M = {}

-- (Asked sooner than a test would wait: thirty frames.)
machines.POLL_MS = 500

local GIB = 1024 * 1024 * 1024
-- The moment the readings start at, in ms.
M.T0 = 1_790_000_000_000
M.STEP = 2000

local calls = ui.state("forge_machines_stub_calls", {} :: { string })
local mode = ui.state("forge_machines_stub.mode", "ok")
-- How many readings have been given.
local ticks = ui.state("forge_machines_stub.ticks", 0)

local function settled(value: any, word: string?): any
	local p = {}
	function p.after(_self: any, ok: ((any) -> ())?, bad: ((any) -> ())?)
		if word then
			if bad then
				bad({ message = word })
			end
		elseif ok then
			ok(value)
		end
	end
	return p
end

-- A machine's processor at reading `n`: a slow wave, its own by its name.
local function cpu_at(device: string, n: number): number
	return 0.3 + 0.2 * math.sin(n / 6 + #device)
end

local function point(device: string, n: number, t: number): any
	local cpu = cpu_at(device, n)
	if mode:peek() == "bare" then
		return { t = t, cpu = cpu }
	end
	return {
		t = t,
		cpu = cpu,
		mem_used = (8 + 2 * math.sin(n / 9)) * GIB,
		mem_total = 16 * GIB,
		disk_used = 200 * GIB,
		disk_total = 500 * GIB,
		rx = 120_000 + 80_000 * math.sin(n / 4),
		tx = 40_000 + 20_000 * math.cos(n / 5),
		load1 = 1.5 + math.sin(n / 7),
	}
end

local answers: { [string]: (arg: any) -> any } = {
	["forge.machines.metrics"] = function(arg: any)
		local n = ticks:peek() + 1
		ticks:set(n)
		local device = arg.device or "here"
		local s = point(device, n, M.T0 + n * M.STEP)
		s.hostname = `{device}.local`
		s.os = if device == "box" then "Ubuntu 24.04" else "macOS 15.5"
		s.arch = if device == "box" then "x86_64" else "arm64"
		s.version = "0.2.140"
		s.cores = 10
		if mode:peek() ~= "bare" then
			s.cpu_user = s.cpu * 0.7
			s.cpu_system = s.cpu * 0.3
			s.load5 = 1.2
			s.load15 = 0.9
			s.uptime = 3 * 86400 + 4 * 3600 + n * 2
			s.processes = 412
			if arg.path then
				s.work_used = 40 * GIB
				s.work_total = 100 * GIB
			end
		end
		return settled(s)
	end,
	["forge.machines.history"] = function(arg: any)
		local step = if arg.range == "24h" then 60_000 elseif arg.range == "1h" then 30_000 else 5_000
		local count = if arg.range == "24h" then 240 elseif arg.range == "1h" then 60 else 30
		local device = arg.device or "here"
		local to = M.T0 + ticks:peek() * M.STEP
		local points = {}
		for i = count, 1, -1 do
			table.insert(points, point(device, -i, to - i * step))
		end
		return settled({ step = step, points = points })
	end,
}

local call = machines.call
machines.call = function(name: string, arg: any?): any
	local answer = answers[name]
	if not answer then
		return call(name, arg)
	end
	local a = arg or {}
	calls:push(
		if name == "forge.machines.metrics" then `metrics:{a.device or ""}:{a.path or ""}` else `history:{a.device or ""}:{a.range or ""}`
	)
	local now = mode:peek()
	if now == "unsupported" or now == "offline" then
		return settled(nil, now)
	end
	return answer(a)
end

-- Where each terminal was asked to start.
local terminals = ui.state("forge_machines_stub_terminals", {} :: { string })
local tapi = require("@app/screens/panel/terminal_api") :: any
local start = tapi.start
tapi.start = function(target: any): any
	local t = if type(target) == "table" then target else {}
	terminals:push(`{t.device or ""}:{t.space or t.chat or ""}:{t.root or ""}`)
	return start(target)
end

for _, name in { "unsupported", "offline", "bare", "ok" } do
	ui.command {
		id = `forge_machines_stub.{name}`,
		title = `Machines answer: {name}`,
		run = function()
			mode:set(name)
		end,
	}
end

return M
