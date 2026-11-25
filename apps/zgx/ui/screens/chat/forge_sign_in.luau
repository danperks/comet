-- Forge (cursor-auth-errors): a run refused because its agent is signed out
-- shows a sign-in card in the transcript instead of the raw error: the
-- agent's mark, where the login is missing, and a Sign in that runs the
-- login right there (on the chat's device, its page opening in this Mac's
-- browser) and waits until it lands (account/forge_sign_in,
-- src/forge_sign_in.rs). The GPUI app's
-- crates/ui/src/transcript/sign_in_card.rs.
--
-- Registered with the transcript (ds/forge_blocks), which hands it each
-- block the host marked `forge_sign_in`; nil (a chat the engine hasn't
-- listed, a transcript outside a chat) leaves the error as its words. One
-- sign-in a chat: every card in it shows the same one. A login that asks
-- for a pasted code goes to Settings → Providers, which has its field.

local ds = require("@ds")
local forge_blocks = require("@ds/forge_blocks")
local sessions = require("@account/sessions")
local sign_in = require("@account/forge_sign_in")
local route = require("@app/screens/shell/route")

local KIND = "forge_sign_in"

local function t(key: string, args: { [string]: any }?): string
	return ui.t(`chat.forge_sign_in.{key}`, args):get()
end

-- Where the login is missing, in words.
local function place_of(subject: sign_in.Subject): string
	if subject.place == "here" then
		return t("this_device")
	elseif subject.place == "cloud" then
		return t("cloud")
	end
	for _, d in sessions.devices:get() do
		if d.id == subject.device then
			return d.name
		end
	end
	return t("its_machine")
end

local WHY: { [string]: string } = {
	start = "failed_start",
	lost = "failed_lost",
	offline = "failed_offline",
	timeout = "failed_timeout",
}

local function card(chat: string, subject: sign_in.Subject, message: string): Node
	local function flow(): sign_in.Flow?
		return sign_in.flow(chat)
	end
	local function step(): string
		local f = flow()
		return if f then f.step else "idle"
	end
	local function start()
		sign_in.start(chat):after(function(how: any)
			if how == "settings" then
				route.settings("providers")
			end
		end, function() end)
	end
	local function title(): string
		return t("title", { name = subject.name })
	end
	local function subtitle(): string
		local f = flow()
		local where = { name = subject.name, place = place_of(subject) }
		if not f then
			return t("needs", where)
		elseif f.step == "waiting" then
			return t("waiting")
		elseif f.step == "done" then
			return t("done", where)
		end
		return t(WHY[f.why or ""] or "failed", where)
	end
	local function code(): string?
		local f = flow()
		return if f and f.step == "waiting" then f.code else nil
	end
	return ui.row {
		class = "forge-sign-in-card",
		role = "group",
		label = title,
		w_full = true,
		gap = "$space.3",
		items = "center",
		px = "$space.4",
		py = "$space.3",
		rounded = "$radius.xl",
		border = 1,
		border_color = "$zeron.tone.neutral.edge",
		bg = "$zeron.tone.neutral.wash",
		-- (What the agent said, as it came.)
		tooltip = message,
		ui.div { shrink = 0, ds.AgentMark.Mark { label = subject.name, mark = subject.mark, seed = subject.harness, size = 32 } },
		ui.column {
			grow = 1,
			min_w = 0,
			gap = "$zeron.space.hair",
			ui.text {
				title,
				text_size = "$font.size.md",
				line_height = "$font.line.md",
				weight = "$font.weight.medium",
				color = "$text.primary",
				wrap = true,
			},
			ui.text {
				subtitle,
				text_size = "$font.size.md",
				line_height = "$font.line.md",
				color = "$text.secondary",
				wrap = true,
			},
			ui.show(
				function(): boolean
					return code() ~= nil
				end,
				ui.row {
					gap = "$space.2",
					items = "center",
					pt = "$space.1",
					ui.text { ui.t("chat.forge_sign_in.code"), text_size = "$font.size.md", line_height = "$font.line.md", color = "$text.secondary" },
					ui.text {
						function(): string
							return code() or ""
						end,
						font = "$font.mono",
						text_size = "$font.size.md",
						line_height = "$font.line.md",
						weight = "$font.weight.medium",
						color = "$text.primary",
						selectable = true,
					},
				}
			),
		},
		ui.row {
			shrink = 0,
			gap = "$space.2",
			items = "center",
			ui.show(function(): boolean
				return step() == "idle"
			end, ds.Button { ui.t("chat.forge_sign_in.sign_in"), tone = "primary", size = "sm", on_click = start }),
			ui.show(
				function(): boolean
					local f = flow()
					return f ~= nil and f.step == "waiting" and f.page
				end,
				ds.Button {
					ui.t("chat.forge_sign_in.open_again"),
					tone = "ghost",
					size = "sm",
					on_click = function()
						sign_in.reopen(chat)
					end,
				}
			),
			ui.show(
				function(): boolean
					return step() == "waiting"
				end,
				ds.Button {
					ui.t("chat.forge_sign_in.cancel"),
					tone = "ghost",
					size = "sm",
					on_click = function()
						sign_in.cancel(chat)
					end,
				}
			),
			ui.show(function(): boolean
				return step() == "done"
			end, ui.div { color = "$zeron.tone.success.ink", ds.Icon { name = "check-circle", size = 18 } }),
			ui.show(function(): boolean
				return step() == "failed"
			end, ds.Button { ui.t("chat.forge_sign_in.try_again"), tone = "primary", size = "sm", on_click = start }),
		},
	}
end

-- The chat a block's transcript shows: its page provides a state of it, a
-- lane its id.
local function chat_here(): string?
	local given: any = ui.use_context("session", nil)
	if type(given) == "string" then
		return given
	elseif given ~= nil then
		local now = given:peek()
		return if type(now) == "string" then now else nil
	end
	return nil
end

forge_blocks.register(KIND, function(block: any): Node?
	local chat = chat_here()
	local subject = if chat then sign_in.subject(chat) else nil
	if not (chat and subject) then
		return nil
	end
	return card(chat, subject, block.text or "")
end)

return {}
