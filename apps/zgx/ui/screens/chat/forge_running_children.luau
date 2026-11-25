-- Forge (`running-subagents-card`): the card under a chat's latest message
-- that lists its side chats at work, while the chat itself is at rest:
--
--   2 running
--   ◌ t-12  Fix the flaky test          Build box   3m
--     cargo test · 412 of 900
--   ◌ t-11  Port the settings page                  <1m
--     Starting…
--
-- A coordinator that handed its work out and ended its turn would otherwise
-- look finished. Each row opens its chat beside this one. Which chats, their
-- order and their words are screens/chat/forge_running_rules (the GPUI app's
-- `running_children.rs`); what each says of itself is the host's
-- (src/forge_running_children.rs, on `sessions`' child rows).
--
--   RunningChildren.tail(chat, busy)   for ds/Transcript's `tail`: `chat`
--       the chat shown, `busy` whether its own turn is on in this window

local sessions = require("@account/sessions")
local lanes = require("@app/screens/chat/lanes")
local Rules = require("@app/screens/chat/forge_running_rules")
local ds = require("@ds")
local control = require("@ds/control")

local M = {}

-- The clock the rows' elapsed times read: Unix seconds, moved twice a
-- minute while a card shows (they're coarse: `<1m`, `12m`).
local CLOCK = ui.state("forge_running_clock", 0)

local function row(session: string, made: Rules.Row, now: State<Rules.Row>): Node
	local function secs(): number?
		local started = now:get().started
		return if started then math.max(0, CLOCK:get() - started) else nil
	end
	local function subline(): string?
		return Rules.subline(now:get().activity, secs())
	end
	local faint = "$text.tertiary"
	return ui.button {
		class = "forge-running-child",
		label = function(): string
			return ui.t("chat.forge_running.open", { title = now:get().name }):get()
		end,
		w_full = true,
		h = "auto" :: any,
		justify = "start",
		items = "center",
		gap = "$space.2",
		px = ui.raw(6, "Zeron's running row"),
		py = ui.raw(5, "Zeron's running row"),
		rounded = "$radius.md",
		bg = "#00000000",
		hover = { bg = "$hover" },
		active = { bg = "$pressed" },
		focus = control.ring,
		cursor = "pointer",
		on_click = function()
			lanes.open(session, { kind = "side_chat", id = made.id, title = now:peek().name })
		end,
		ui.row { w = 14, h = 14, shrink = 0, items = "center", justify = "center", aria_hidden = true, ds.StatusIcon { kind = "working", size = 14 } },
		ui.column {
			grow = 1,
			min_w = 0,
			items = "stretch",
			ui.row {
				items = "center",
				gap = ui.raw(6, "Zeron's running row"),
				min_w = 0,
				ui.show(function(): boolean
					return now:get().tag ~= nil
				end, ui.text {
					function(): string
						return now:get().tag or ""
					end,
					literal = true,
					shrink = 0,
					text_size = "$font.size.xs",
					color = faint,
				}),
				ui.text {
					function(): string
						return now:get().title
					end,
					literal = true,
					truncate = true,
					min_w = 0,
					text_size = "$font.size.sm",
					color = "$text.primary",
				},
				ui.show(function(): boolean
					return now:get().device ~= nil
				end, ui.text {
					function(): string
						return now:get().device or ""
					end,
					literal = true,
					shrink = 0,
					text_size = "$font.size.xs",
					color = faint,
				}),
				ui.div { grow = 1 },
				ui.text {
					function(): string
						local s = secs()
						return if s then Rules.elapsed(s) else ""
					end,
					shrink = 0,
					text_size = "$font.size.xs",
					color = "$text.secondary",
				},
			},
			ui.show(function(): boolean
				return subline() ~= nil
			end, ui.text {
				function(): string
					return subline() or ""
				end,
				literal = true,
				truncate = true,
				text_size = "$font.size.xs",
				color = faint,
			}),
		},
	}
end

function M.tail(chat: () -> string?, busy: () -> boolean): () -> Node
	return function(): Node
		local rows = ui.computed(function(): { Rules.Row }
			return Rules.rows(sessions.now:get(), chat(), busy())
		end)
		return ui.presence(function(): string?
			return if #rows:get() > 0 then "card" else nil
		end, function(): Node
			CLOCK:set(os.time())
			ui.every(30000, function()
				CLOCK:set(os.time())
			end)
			return ui.column {
				id = "forge-running-children",
				role = "group",
				label = function(): string
					return Rules.heading(#rows:get())
				end,
				w_full = true,
				rounded = "$radius.lg",
				border = 1,
				border_color = "$border.subtle",
				bg = "$surface.raised",
				px = ui.raw(6, "Zeron's running card"),
				py = "$space.2",
				selectable = false,
				ui.text {
					function(): string
						return Rules.heading(#rows:get())
					end,
					px = ui.raw(6, "Zeron's running card"),
					pb = "$space.1",
					text_size = "$font.size.xs",
					color = "$text.secondary",
				},
				ui.each(rows, function(made: Rules.Row, _i: number, now: State<Rules.Row>): Node
					return row(chat() or "", made, now)
				end, {
					key = function(r: Rules.Row): string
						return r.id
					end,
					w_full = true,
				}),
			}
		end, { w_full = true })
	end
end

return M
