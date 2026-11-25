-- A chat asleep (`sleep`): its agent handed Zeron a wake-up time and ended
-- its turn, so nothing runs and nothing streams. This line says so, when it
-- wakes and what it's waiting for, and Wake now brings the wake forward
-- (account/agent_tools `wake`). It goes when the sleep leaves the list: the
-- wake itself arrives in the transcript.
--
--   Sleep(chat, sleep)   the line for `chat`'s sleep (a row of the tray's
--                    list): `sleep()` is it as it stands, followed (a new
--                    wake time, a new reason)
--   Sleep.gap(ms)    a wait in words, as the engine says it to the agent
--                    (zeron_proto::sleep::describe_gap): "45 seconds",
--                    "12 minutes", "2 hours 5 minutes", "3 days"

local ds = require("@ds")
local tools = require("@account/agent_tools")

local M = {}

local function unit(key: string, n: number): string
	return ui.t(`chat.agent_tools.sleep.gap.{key}`, { n = n }):get()
end

function M.gap(ms: number): string
	local seconds = math.floor(math.abs(ms) / 1000)
	if seconds < 90 then
		return unit("seconds", seconds)
	end
	local minutes = seconds // 60
	if minutes < 60 then
		return unit("minutes", minutes)
	end
	local hours = minutes // 60
	if hours < 36 then
		local rest = minutes % 60
		if rest == 0 then
			return unit("hours", hours)
		end
		return ui.t("chat.agent_tools.sleep.gap.hours_minutes", { hours = unit("hours", hours), minutes = unit("minutes", rest) }):get()
	end
	return unit("days", hours // 24)
end

local function Sleep(chat: string, sleep: () -> tools.Sleep): Node
	-- The clock the countdown reads: once a second while the line shows
	-- (its words turn on a second, a minute or an hour).
	local now = ui.use_state(ui.now())
	ui.every(1000, function()
		now:set(ui.now())
	end)
	local busy = ui.use_state(false)
	local failed = ui.use_state(false)

	local function wake()
		if busy:peek() then
			return
		end
		busy:set(true)
		failed:set(false)
		tools.wake(sleep()):after(function()
			busy:set(false)
		end, function()
			busy:set(false)
			failed:set(true)
		end)
	end

	return ds.Surface {
		id = `tool-sleep-{chat}`,
		kind = "raised",
		w_full = true,
		px = "$space.3",
		py = "$space.2",
		ui.row {
			w_full = true,
			gap = "$space.2",
			items = "center",
			ds.Icon { name = "moon", size = 14 },
			ds.Text {
				function(): string
					-- Past its time and still listed: the timer has fired
					-- and the prompt is on its way.
					local left = sleep().wake_at - now:get()
					if left <= 0 then
						return ui.t("chat.agent_tools.sleep.waking"):get()
					end
					return ui.t("chat.agent_tools.sleep.sleeping", { gap = M.gap(left) }):get()
				end,
				style = "caption",
				tone = "secondary",
				shrink = 0,
			},
			ds.Text {
				function(): string
					return if failed:get() then ui.t("chat.agent_tools.sleep.wake_failed"):get() else sleep().reason
				end,
				literal = true,
				style = "caption",
				tone = "tertiary",
				grow = 1,
				min_w = 0,
				truncate = true,
			},
			ds.Button {
				ui.t("chat.agent_tools.sleep.wake_now"),
				tone = "secondary",
				size = "xs",
				shrink = 0,
				busy = function(): boolean
					return busy:get()
				end,
				on_click = wake,
			},
		},
	}
end

return setmetatable(M, {
	__call = function(_self: any, chat: string, sleep: () -> tools.Sleep): Node
		return Sleep(chat, sleep)
	end,
}) :: any
