-- The sidebar's Bots section: the Grok Bots on the person's Cursor accounts
-- (`sessions.bots`, src/sessions.rs), under Agents.
--
--   cursor_bots.Section()   shown once there's a bot or a Cursor account; its
--                           head has a "+" (the New Bot dialog,
--                           screens/shell/cursor_create); a row is a bot (its
--                           name, what it's doing, and its account's email
--                           once there's more than one account), opening its
--                           chat (`cursor-bot:<slot>:<session>`); its menu
--                           deletes it
--   cursor_bots.dialogs()   the delete confirmation, placed with the sidebar's
--
-- A bot lives on Cursor's side, so the row is no session to pin or archive:
-- deleting is the only change made here.

local ds = require("@ds")
local cc = require("@account/cursor_cloud")
local sessions = require("@account/sessions")
local route = require("@app/screens/shell/route")
local create = require("@app/screens/shell/cursor_create")
local locale = require("@ds/locale")
local status = require("@ds/status")
local ContextMenu = require("@ds/context_menu")
local FadeText = require("@ds/fade_text")
local Surface = require("@ds/surface")

local M = {}

local ROW = 40

local deleting = ui.state("cursor_bots_deleting", nil :: sessions.Bot?)
local delete_open = ui.state("cursor_bots_delete_open", false)

-- What it's doing, as a status mark and its words: Cursor's own status
-- strings, read loosely (an unknown one is idle).
local function kind_of(bot: sessions.Bot): status.Kind
	local s = string.lower(bot.status)
	if s == "running" or s == "active" or s == "working" or s == "creating" then
		return "working"
	elseif s == "error" or s == "failed" then
		return "failed"
	end
	return "done"
end

local function says(bot: sessions.Bot): string
	local kind = kind_of(bot)
	local word = if kind == "working"
		then locale.s("cursor_cloud.bots.status.working")
		elseif kind == "failed" then locale.s("cursor_cloud.bots.status.failed")
		else locale.s("cursor_cloud.bots.status.idle")
	if #cc.now:get().accounts > 1 and bot.account_email then
		return locale.s("cursor_cloud.bots.line", { status = word, email = bot.account_email })
	end
	return word
end

local function menu(bot: sessions.Bot): { any }
	return {
		{
			label = locale.s("cursor_cloud.bots.delete"),
			icon = "trash-bin-minimalistic",
			on_select = function()
				deleting:set(bot)
				delete_open:set(true)
			end,
		},
	}
end

local function row(bot: sessions.Bot, cur: () -> sessions.Bot): Node
	local function selected(): boolean
		return route.chat:get().session == bot.id
	end
	return ContextMenu {
		label = locale.t("cursor_cloud.bots.actions"),
		ring = "$radius.md",
		w_full = true,
		shrink = 0,
		items = function()
			return menu(cur())
		end,
		Surface {
			id = `cursor-bot-{bot.id}`,
			class = "cursor-bot-row",
			provide = { session = bot.id },
			depth = "flat",
			selected = selected,
			label = function(): string
				return locale.s("cursor_cloud.bots.open", { name = cur().name })
			end,
			role = "button",
			w_full = true,
			h = ROW,
			shrink = 0,
			border = 0,
			rounded = "$radius.md",
			overflow = "hidden",
			on_click = function()
				route.open_session(bot.id)
			end,
			ui.row {
				w_full = true,
				h_full = true,
				px = "$space.2",
				gap = "$space.2",
				items = "center",
				ui.div {
					shrink = 0,
					color = "$text.tertiary",
					aria_hidden = true,
					ds.Icon { name = "bot", size = 16 },
				},
				ui.column {
					grow = 1,
					min_w = 0,
					gap = "$zeron.space.hair",
					FadeText {
						function(): string
							return cur().name
						end,
						literal = true,
						w_full = true,
						text_size = "$font.size.md",
						weight = function(): string
							return if selected() then "$font.weight.medium" else "$font.weight.regular"
						end,
						color = function(): string
							return if selected() then "$text.primary" else "$text.secondary"
						end,
					},
					FadeText {
						function(): string
							return says(cur())
						end,
						literal = true,
						class = "cursor-bot-status",
						w_full = true,
						text_size = "$font.size.xs",
						color = "$text.tertiary",
					},
				},
				ui.show(function(): boolean
					return kind_of(cur()) == "working"
				end, ui.div {
					shrink = 0,
					status.StatusIcon { kind = "working", size = 12 },
				}),
			},
		},
	}
end

function M.Section(): Node
	return ui.show(
		function(): boolean
			return #sessions.bots:get() > 0 or cc.connected()
		end,
		ui.column {
			id = "cursor-bots",
			w_full = true,
			shrink = 0,
			gap = "$zeron.list.gap",
			pb = "$space.1",
			ui.row {
				w_full = true,
				h = 24,
				pl = "$space.2",
				pr = "$space.1",
				items = "center",
				ui.text {
					locale.t("cursor_cloud.bots.title"),
					grow = 1,
					min_w = 0,
					text_size = "$font.size.xs",
					weight = "$font.weight.medium",
					color = "$text.tertiary",
				},
				ds.IconButton {
					id = "cursor-bots-new",
					icon = "plus",
					label = locale.t("cursor_cloud.bots.new"),
					tooltip = locale.s("cursor_cloud.bots.new"),
					size = "sm",
					tone = "quiet",
					on_click = function()
						create.new_bot()
					end,
				},
			},
			ui.each(sessions.bots, function(b: sessions.Bot, _i: number, now: State<sessions.Bot>?): Node
				return row(b, function(): sessions.Bot
					return if now then now:get() else b
				end)
			end, {
				key = function(b: sessions.Bot): string
					return b.id
				end,
				w_full = true,
				gap = "$zeron.list.gap",
			}),
		}
	)
end

-- Delete's confirmation (the bot goes from Cursor's side too).
function M.dialogs(): Node
	return ds.Dialog {
		open = delete_open,
		title = function(): string
			local bot = deleting:get()
			return locale.s("cursor_cloud.bots.delete_title", { name = if bot then bot.name else "" })
		end,
		body = ui.t("cursor_cloud.bots.delete_body") :: any,
		tone = "danger",
		size = "sm",
		confirm = {
			label = ui.t("common.delete") :: any,
			on_click = function()
				local bot = deleting:peek()
				deleting:set(nil)
				if not bot then
					return
				end
				if route.chat:peek().session == bot.id then
					route.new_chat()
				end
				cc.delete_bot(bot.account_slot, bot.session_id, function(ok: boolean, why: string?)
					if not ok then
						ds.toast.show {
							title = locale.s("cursor_cloud.bots.delete_failed", { name = bot.name }),
							body = cc.says(why),
							tone = "warning",
						}
					end
				end)
			end,
		},
	}
end

return M
