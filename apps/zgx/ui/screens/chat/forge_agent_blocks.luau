-- Forge: what a Zeron Agent's coordinator shows in its reply in place of a
-- tool row (docs/agents.md; the host says which parts, src/forge_agents.rs),
-- registered with the transcript (ds/forge_blocks):
--
--   forge_ask      `ask_human`: a card of the question and a button for each
--                  option, "Other…" for a typed answer. A press answers the
--                  Agent's prompt on its host and wakes its coordinator. The
--                  card follows the prompt as its host has it: waiting (the
--                  call still running, or the host not read yet), open,
--                  answered (the one picked marked; a typed answer said under
--                  it), or closed and why (the user wrote in the chat instead,
--                  a newer question replaced it).
--   forge_started  a chat a call started (`start_worker`, `create_chat`,
--                  `create_chats`): a line naming it as it's listed now, a
--                  click opening it beside this chat.
--
-- Which Agent a card is of comes from the chat its transcript shows (the
-- `session` its page or lane provides): a chat that coordinates none (a
-- coordinator replaced by Refresh) has no prompt to answer, and its cards
-- read closed.

local ds = require("@ds")
local agents = require("@account/forge_agents")
local forge_blocks = require("@ds/forge_blocks")
local locale = require("@ds/locale")

local M = {}

-- The chat a block's transcript shows: its page provides a state of it, a
-- lane its id.
local function chat_here(): () -> string?
	local given: any = ui.use_context("session", nil)
	return function(): string?
		if type(given) == "string" then
			return given
		elseif given ~= nil then
			local now = given:get()
			return if type(now) == "string" then now else nil
		end
		return nil
	end
end

-- Why the host refused an answer, in words.
local function refusal(why: any): string
	if why == "offline" then
		return locale.s("forge.agents.offline")
	end
	return if type(why) == "string" and why ~= "" then why else locale.s("forge.agents.ask.failed")
end

local Ask = ui.component(function(props: { block: any, row: State<any> }): Node
	local b = props.block
	local row = props.row
	local chat = chat_here()
	local function agent(): agents.Agent?
		return agents.for_chat(chat())
	end
	-- Its Agent's prompts are followed while the card shows (the host counts
	-- who follows, src/forge_agents.rs).
	local followed: string? = nil
	ui.effect(function()
		local a = agent()
		local id = if a then a.id else nil
		if id ~= followed then
			if followed then
				agents.unfollow(followed)
			end
			followed = id
			if id then
				agents.follow(id)
			end
		end
	end)
	ui.on_cleanup(function()
		if followed then
			agents.unfollow(followed)
			followed = nil
		end
	end)
	-- The answer on its way, why the last one was refused, and the typed one.
	local sending = ui.use_state(nil :: string?)
	local failed = ui.use_state(nil :: string?)
	local typing = ui.use_state(false)
	local typed = ui.use_state("")
	local function card(): agents.Card
		local now = row:get()
		local a = agent()
		if a == nil then
			-- (Its call still running, in a chat that has lost its Agent:
			-- nothing to wait for.)
			return { state = if now.pending and agents.now:get().ready == false then "waiting" else "closed" }
		end
		return agents.card(a.id, now.item, now.question or "", now.pending == true)
	end
	local function state(): string
		return card().state
	end
	local function open(): boolean
		return state() == "open" and sending:get() == nil
	end
	local function answer(text: string)
		local c = card()
		local a = agent()
		local words = string.match(text, "^%s*(.-)%s*$") or ""
		if c.state ~= "open" or not c.item or not a or words == "" or sending:peek() then
			return
		end
		sending:set(words)
		failed:set(nil)
		agents.answer(a.id, c.item, words):after(function()
			ui.batch(function()
				sending:set(nil)
				typing:set(false)
				typed:set("")
			end)
		end, function(why: any)
			ui.batch(function()
				sending:set(nil)
				failed:set(refusal(why))
			end)
		end)
	end
	-- The answer it shows as picked: the one sent, then the host's.
	local function picked(): string?
		return sending:get() or (if state() == "answered" then card().answer else nil)
	end
	local function is_option(text: string?): boolean
		for _, o in row:get().options or {} do
			if o == text then
				return true
			end
		end
		return false
	end
	-- The line under it.
	local function footer(): string?
		if sending:get() then
			return locale.s("forge.agents.ask.sending")
		end
		local why = failed:get()
		if why then
			return why
		end
		local c = card()
		if c.state == "waiting" then
			return if c.unreachable then locale.s("forge.agents.ask.unreachable") else nil
		elseif c.state == "answered" then
			return if c.answer and not is_option(c.answer) then locale.s("forge.agents.ask.answered", { answer = c.answer }) else nil
		elseif c.state == "closed" then
			if c.why == "message" then
				return locale.s("forge.agents.ask.closed_message")
			elseif c.why == "question" then
				return locale.s("forge.agents.ask.closed_question")
			end
			return locale.s("forge.agents.ask.closed")
		end
		return nil
	end
	local function options(): { string }
		return row:get().options or {}
	end
	return ui.column {
		id = `forge-ask-{b.id}`,
		class = "forge-ask",
		role = "group",
		label = function(): string
			return row:get().question or ""
		end,
		w_full = true,
		gap = "$space.3",
		p = "$space.4",
		rounded = "$radius.xl",
		border = 1,
		-- (Waiting on the user: the warning's wash and edge, as a notice's.)
		border_color = function(): string
			return if state() == "open" then "$zeron.tone.warning.edge" else "$border"
		end,
		bg = function(): string
			return if state() == "open" then "$zeron.tone.warning.wash" else "$zeron.secondary.bg"
		end,
		ui.row {
			w_full = true,
			gap = "$space.2",
			items = "start",
			ui.div {
				shrink = 0,
				aria_hidden = true,
				pt = "$zeron.space.hair",
				color = function(): string
					local s = state()
					return if s == "open" then "$zeron.tone.warning.ink" elseif s == "answered" then "$zeron.tone.success.ink" else "$text.tertiary"
				end,
				ui.show(function(): boolean
					return state() == "answered"
				end, ds.Icon { name = "check-circle", size = 16 }, ds.Icon { name = "chat-round-line", size = 16 }),
			},
			ui.text {
				function(): string
					return row:get().question or ""
				end,
				class = "forge-ask-question",
				literal = true,
				wrap = true,
				grow = 1,
				min_w = 0,
				text_size = "$font.size.md",
				line_height = "$font.line.md",
				weight = "$font.weight.medium",
				color = function(): string
					return if state() == "closed" then "$text.secondary" else "$text.primary"
				end,
			},
		},
		ui.row {
			w_full = true,
			flex_wrap = true,
			gap = "$space.2",
			-- (Its buttons the row's own items: they wrap with "Other…".)
			ui.each(ui.computed(options), function(option: string, i: number): Node
				return ds.Button {
					option,
					id = `forge-ask-{b.id}-option-{i}`,
					class = "forge-ask-option",
					size = "sm",
					tone = "secondary",
					-- (One of a choice: the one picked says so.)
					checked = function(): boolean
						return picked() == option
					end,
					border = 1,
					border_color = function(): string
						return if picked() == option then "$zeron.focus.ring" else "#00000000"
					end,
					disabled = function(): boolean
						return not open()
					end,
					on_click = function()
						answer(option)
					end,
				}
			end, {
				key = function(option: string): string
					return option
				end,
				display = "contents",
			}),
			ui.show(function(): boolean
				return open() and not typing:get()
			end, ds.Button {
				locale.t("forge.agents.ask.other"),
				id = `forge-ask-{b.id}-other`,
				class = "forge-ask-other",
				size = "sm",
				tone = "ghost",
				on_click = function()
					typing:set(true)
				end,
			}),
		},
		ui.show(
			function(): boolean
				return typing:get() and state() == "open"
			end,
			ui.row {
				w_full = true,
				gap = "$space.2",
				items = "center",
				ds.TextField {
					id = `forge-ask-{b.id}-answer`,
					value = typed,
					name = locale.t("forge.agents.ask.placeholder"),
					placeholder = locale.t("forge.agents.ask.placeholder"),
					size = "sm",
					grow = 1,
					autofocus = true,
					disabled = function(): boolean
						return sending:get() ~= nil
					end,
					on_commit = answer,
					on_key = function(e: any): boolean?
						if e.key == "Escape" then
							typing:set(false)
							return true
						end
						return nil
					end,
				},
				ds.Button {
					locale.t("forge.agents.ask.send"),
					id = `forge-ask-{b.id}-send`,
					size = "sm",
					tone = "primary",
					disabled = function(): boolean
						return sending:get() ~= nil or (string.match(typed:get(), "%S") == nil)
					end,
					on_click = function()
						answer(typed:peek())
					end,
				},
			}
		),
		ui.show(function(): boolean
			return footer() ~= nil
		end, ui.text {
			function(): string
				return footer() or ""
			end,
			class = "forge-ask-footer",
			literal = true,
			wrap = true,
			text_size = "$font.size.sm",
			color = function(): string
				return if failed:get() and not sending:get() then "$zeron.tone.danger.ink" else "$text.tertiary"
			end,
		}),
	}
end)

-- The words before a started chat's name.
local function started_words(worker: boolean, failed: boolean): string
	if failed then
		return locale.s(if worker then "forge.agents.started.worker_failed" else "forge.agents.started.chat_failed")
	end
	return locale.s(if worker then "forge.agents.started.worker" else "forge.agents.started.chat")
end

local function started(b: any, row: State<any>, ctx: forge_blocks.Ctx): Node
	local function line(c: { chat: string, label: string, worker: boolean }, i: number): Node
		local function title(): string
			local live = if ctx.chat_of and c.chat ~= "" then ctx.chat_of(c.chat) else nil
			return if live then live.title elseif c.label ~= "" then c.label else locale.s("forge.agents.started.untitled")
		end
		local function words(): string
			return started_words(c.worker, row:get().failed == true)
		end
		local opens = c.chat ~= "" and (ctx.open_chat ~= nil or ctx.open_link ~= nil)
		local name: { [any]: any } = {
			id = `forge-started-{b.id}-{i}`,
			class = "forge-started-chat",
			min_w = 0,
			ui.text {
				title,
				literal = true,
				truncate = true,
				weight = "$font.weight.medium",
			},
		}
		if opens then
			name.label = function(): string
				return `{words()} {title()}`
			end
			name.cursor = "pointer"
			-- (A line of text that opens, not a control: no box of its own.)
			name.h, name.px, name.py, name.bg = "auto" :: any, 0, 0, "#00000000"
			name.color = "$text.secondary"
			name.hover = { color = "$text.primary" }
			name.active = { color = "$text.primary" }
			name.on_click = function()
				if ctx.open_chat then
					ctx.open_chat(c.chat, title())
				elseif ctx.open_link then
					ctx.open_link(`zeron-chat:{c.chat}`)
				end
			end
		end
		return ui.row {
			class = "forge-started",
			w_full = true,
			min_w = 0,
			gap = "$space.2",
			items = "center",
			text_size = "$font.size.md",
			color = "$text.tertiary",
			selectable = false,
			-- (Still starting: dimmed, as a tool that's running.)
			opacity = function(): number
				return if row:get().pending then 0.65 else 1
			end,
			ui.div { shrink = 0, aria_hidden = true, ds.Icon { name = if c.worker then "bot" else "chat-round-line", size = 14 } },
			ui.text { words, literal = true, shrink = 0 },
			if opens then ui.button(name) else ui.row(name),
		}
	end
	return ui.each(
		ui.computed(function(): { any }
			return row:get().chats or {}
		end),
		line,
		{
			key = function(c: any): string
				return if c.chat ~= "" then c.chat else c.label
			end,
			w_full = true,
			gap = "$zeron.space.hair",
		}
	)
end

forge_blocks.register("forge_ask", function(b: any, row: State<any>): Node
	return Ask { block = b, row = row }
end)
forge_blocks.register("forge_started", started)

return M
