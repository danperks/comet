-- An agent asking to control this Mac (`computer_use`), in its chat: the
-- request, with Review… (the consent window, where alone it can be
-- approved: account/agent_tools `review_computer_use`) and Deny; and, once
-- approved, a line that says so with Revoke.
--
-- Nothing here can approve: this page's scripts are ones a plugin or a
-- template may stand in for, so they open the window that decides and can
-- only take power away.
--
--   ComputerUse.Request(request)   a waiting request's card
--   ComputerUse.Approved(chat)     the approved line for `chat`

local ds = require("@ds")
local tools = require("@account/agent_tools")

local M = {}

function M.Request(request: tools.ComputerRequest): Node
	local busy = ui.use_state(false)
	local failed = ui.use_state(false)

	local function deny()
		if busy:peek() then
			return
		end
		busy:set(true)
		failed:set(false)
		tools.deny_computer_use(request):after(function()
			busy:set(false)
		end, function()
			busy:set(false)
			failed:set(true)
		end)
	end

	return ds.Surface {
		id = `tool-computer-use-{request.id}`,
		kind = "raised",
		w_full = true,
		p = "$space.4",
		gap = "$space.3",
		ui.row {
			w_full = true,
			gap = "$space.2",
			items = "center",
			ds.Icon { name = "cursor", size = 16 },
			ds.Text { ui.t("chat.agent_tools.computer_use.consent.title"), style = "heading", grow = 1, min_w = 0, truncate = true },
		},
		ds.Text { request.reason, literal = true, style = "body", tone = "secondary", w_full = true, wrap = true },
		ui.row {
			w_full = true,
			gap = "$space.2",
			items = "center",
			ds.Button {
				ui.t("chat.agent_tools.computer_use.review"),
				tone = "primary",
				size = "sm",
				on_click = function()
					tools.review_computer_use(request)
				end,
			},
			ds.Button {
				ui.t("chat.agent_tools.computer_use.deny"),
				tone = "ghost",
				size = "sm",
				busy = function(): boolean
					return busy:get()
				end,
				on_click = deny,
			},
		},
		ui.show(
			function(): boolean
				return failed:get()
			end,
			ds.Text { ui.t("chat.agent_tools.computer_use.not_here"), style = "caption", tone = "danger", w_full = true, wrap = true }
		),
	}
end

function M.Approved(chat: string): Node
	local busy = ui.use_state(false)
	local failed = ui.use_state(false)

	local function revoke()
		if busy:peek() then
			return
		end
		busy:set(true)
		failed:set(false)
		tools.revoke_computer_use(chat):after(function()
			busy:set(false)
		end, function()
			busy:set(false)
			failed:set(true)
		end)
	end

	return ds.Surface {
		id = `tool-computer-use-approved-{chat}`,
		kind = "raised",
		w_full = true,
		px = "$space.3",
		py = "$space.2",
		ui.row {
			w_full = true,
			gap = "$space.2",
			items = "center",
			ds.Icon { name = "cursor", size = 14 },
			ds.Text {
				function(): string
					return ui.t(if failed:get() then "chat.agent_tools.computer_use.revoke_failed" else "chat.agent_tools.computer_use.approved"):get()
				end,
				style = "caption",
				tone = "secondary",
				grow = 1,
				min_w = 0,
				truncate = true,
			},
			ds.Button {
				ui.t("chat.agent_tools.computer_use.revoke"),
				tone = "secondary",
				size = "xs",
				shrink = 0,
				busy = function(): boolean
					return busy:get()
				end,
				on_click = revoke,
			},
		},
	}
end

return M
