-- A secret an agent asked for (`secure_input`): what it's for in the
-- agent's words, what the host will do with it, a masked field, and
-- Provide or Decline. The value goes straight to the chat's host
-- (account/agent_tools `provide`); the agent is told only whether it was
-- provided.
--
-- The value lives in this card's own state (`ui.use_state`: nothing shared,
-- nothing saved, nothing a plugin or another script reads), and only until
-- it's sent: the field is emptied as Provide or Decline is pressed, before
-- the host answers, and the card goes with its request. A send that fails
-- says so and asks for the value again rather than keep it.
--
--   SecureInput(request)   one request's card (a row of the tray's list)

local ds = require("@ds")
local tools = require("@account/agent_tools")

-- What went wrong, said: the host's word, or "gone" (the request was
-- answered or withdrawn meanwhile).
local SAID: { [string]: string } = {
	too_long = "chat.agent_tools.secure_input.too_long",
	gone = "chat.agent_tools.secure_input.gone",
	offline = "chat.agent_tools.secure_input.offline",
}

return function(request: tools.SecureInput): Node
	local value = ui.use_state("")
	local busy = ui.use_state(false)
	local problem = ui.use_state("")

	local function send(declined: boolean)
		if busy:peek() then
			return
		end
		local typed = value:peek()
		if not declined and typed == "" then
			return
		end
		ui.batch(function()
			busy:set(true)
			problem:set("")
			-- Forgotten here as it goes.
			value:set("")
		end)
		local sent = if declined then tools.decline(request) else tools.provide(request, typed)
		sent:after(function(accepted: any)
			busy:set(false)
			if accepted ~= true then
				problem:set("gone")
			end
		end, function(err: any)
			busy:set(false)
			problem:set(if type(err) == "table" and err.message then tostring(err.message) else "failed")
		end)
	end

	return ds.Surface {
		id = `tool-secure-input-{request.id}`,
		kind = "raised",
		w_full = true,
		p = "$space.4",
		gap = "$space.3",
		ui.row {
			w_full = true,
			gap = "$space.2",
			items = "center",
			ds.Icon { name = "shield-check", size = 16 },
			ds.Text { request.label, literal = true, style = "heading", grow = 1, min_w = 0, truncate = true },
		},
		ui.column {
			w_full = true,
			gap = "$space.1",
			ds.Text { request.prompt, literal = true, style = "body", tone = "secondary", w_full = true, wrap = true },
			ds.Text {
				if request.actions ~= ""
					then ui.t("chat.agent_tools.secure_input.note", { actions = request.actions })
					else ui.t("chat.agent_tools.secure_input.note_plain"),
				style = "caption",
				tone = "tertiary",
				w_full = true,
				wrap = true,
			},
		},
		ui.row {
			w_full = true,
			gap = "$space.2",
			items = "center",
			ds.TextField {
				value = value,
				password = true,
				grow = 1,
				size = "sm",
				name = ui.t("chat.agent_tools.secure_input.field", { name = request.env }),
				placeholder = request.env,
				autofocus = true,
				disabled = function(): boolean
					return busy:get()
				end,
				-- Enter alone provides. (Not `on_commit`: that also fires as
				-- the field is left changed, and Decline, or a click
				-- anywhere else, would send what was typed.)
				on_key = function(e: any): boolean
					if e.key == "Enter" and not (e.shift or e.cmd or e.alt or e.ctrl) then
						send(false)
						return true
					end
					return false
				end,
			},
			ds.Button {
				ui.t("chat.agent_tools.secure_input.provide"),
				tone = "primary",
				size = "sm",
				busy = function(): boolean
					return busy:get()
				end,
				disabled = function(): boolean
					return value:get() == "" and not busy:get()
				end,
				on_click = function()
					send(false)
				end,
			},
			ds.Button {
				ui.t("chat.agent_tools.secure_input.decline"),
				tone = "ghost",
				size = "sm",
				disabled = function(): boolean
					return busy:get()
				end,
				on_click = function()
					send(true)
				end,
			},
		},
		ui.show(
			function(): boolean
				return problem:get() ~= ""
			end,
			ds.Text {
				function(): string
					return ui.t(SAID[problem:get()] or "chat.agent_tools.secure_input.failed"):get()
				end,
				id = `tool-secure-input-problem-{request.id}`,
				style = "caption",
				tone = "danger",
				w_full = true,
				wrap = true,
			}
		),
	}
end
