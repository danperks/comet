--!strict
-- Letting a chat control this Mac (`computer_use`): which chat, why it
-- asks, plainly what it will be able to do, and Approve or Deny. Its window
-- is its own (ui/computer_use_consent.luau): no plugin and no template runs
-- there, and only that window can approve (`fork.computer_use.decide`), so
-- nothing standing in for Zeron's screens, and no agent, can say yes on
-- your behalf.
--
-- The host publishes what to show as `fork.computer_use.consent`:
--   { request = { id, chat, title, reason }?, busy = boolean, error = string? }
-- and answers `fork.computer_use.decide { allow }` for that request (which
-- one is the host's to know: nothing here names it). The window closes once
-- the engine has the answer, or when the request stops waiting.

local ds = require("@ds")

local M = {}

local consent = ui.shared("fork.computer_use.consent", { busy = false } :: any)

local function decide(allow: boolean)
	ui.invoke("fork.computer_use.decide", { allow = allow })
end

-- A line of facts: its glyph, its words, and the words under them.
local function fact(icon: string, title: string | Message, detail: string | Message, literal: boolean?): Node
	return ui.row {
		w_full = true,
		gap = "$space.3",
		items = "start",
		ui.div {
			pt = "$zeron.space.hair",
			color = "$text.secondary",
			ds.Icon { name = icon :: any, size = 16 },
		},
		ui.column {
			grow = 1,
			min_w = 0,
			gap = "$zeron.space.hair",
			ui.text { title, text_size = "$font.size.md", line_height = "$font.line.md", color = "$text.primary", wrap = true },
			ui.text { detail, literal = literal, text_size = "$font.size.sm", line_height = "$font.line.sm", color = "$text.secondary", wrap = true },
		},
	}
end

local function body(key: string): Node
	if key == "none" then
		return ds.EmptyState { icon = "check-circle", title = ui.t("chat.agent_tools.computer_use.consent.nothing"), size = "sm" }
	end
	local request = consent:peek().request
	return ui.column {
		w_full = true,
		h_full = true,
		gap = "$space.5",
		ui.row {
			w_full = true,
			gap = "$space.3",
			items = "center",
			ui.div { color = "$text.primary", ds.Icon { name = "cursor", size = 24 } },
			ui.column {
				grow = 1,
				min_w = 0,
				gap = "$space.1",
				ui.text {
					ui.t("chat.agent_tools.computer_use.consent.title"),
					heading = 1,
					text_size = "$font.size.lg",
					line_height = "$font.line.lg",
					weight = "$font.weight.semibold",
					color = "$text.primary",
					wrap = true,
				},
				ui.text {
					if request.title ~= "" then request.title else ui.t("chat.agent_tools.computer_use.consent.untitled"),
					id = "computer-use-consent-chat",
					literal = request.title ~= "",
					text_size = "$font.size.sm",
					line_height = "$font.line.sm",
					color = "$text.secondary",
					truncate = true,
				},
			},
		},
		ui.column {
			id = "computer-use-consent-facts",
			w_full = true,
			gap = "$space.3",
			fact("chat-round-line", ui.t("chat.agent_tools.computer_use.consent.asks"), request.reason, true),
			fact("monitor", ui.t("chat.agent_tools.computer_use.consent.can"), ui.t("chat.agent_tools.computer_use.consent.can_body")),
		},
		ui.div { grow = 1 },
		ui.column {
			w_full = true,
			gap = "$space.2",
			ui.show(function(): boolean
				return consent:get().error ~= nil
			end, ui.text {
				ui.t("chat.agent_tools.computer_use.not_here"),
				id = "computer-use-consent-error",
				text_size = "$font.size.sm",
				color = "$zeron.tone.danger.ink",
				wrap = true,
			}),
			ui.row {
				w_full = true,
				gap = "$space.2",
				items = "center",
				ui.div { grow = 1 },
				ds.Button {
					id = "computer-use-consent-deny",
					tone = "secondary",
					size = "md",
					disabled = function(): boolean
						return consent:get().busy == true
					end,
					on_click = function()
						decide(false)
					end,
					ui.t("chat.agent_tools.computer_use.deny"),
				},
				ds.Button {
					id = "computer-use-consent-approve",
					tone = "primary",
					size = "md",
					disabled = function(): boolean
						return consent:get().busy == true
					end,
					on_click = function()
						decide(true)
					end,
					ui.t("chat.agent_tools.computer_use.consent.approve"),
				},
			},
		},
	}
end

function M.View(): Node
	return ui.column {
		id = "computer-use-consent",
		w_full = true,
		h_full = true,
		p = "$space.6",
		-- (Its window's title bar, with the window's buttons, above.)
		pt = "$space.7",
		-- One request's sheet, swapped for the next one's (or none): keyed
		-- by which request, so it's built again only when there's something
		-- new to read. (A decision is made on what was shown.)
		ui.presence(function(): string
			local request = consent:get().request
			return if request then `{request.id}@{request.chat}` else "none"
		end, body, { w_full = true, h_full = true, enter = { opacity = { 0, 1 }, duration = 120 }, exit = { opacity = 0, duration = 60 }, mode = "wait" }),
	}
end

return M
