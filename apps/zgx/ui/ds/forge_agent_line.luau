-- Forge (`agent-message-lines`): a message another chat sent, or a reply
-- Zeron delivered when that chat's turn ended, in the transcript: one quiet
-- line on the prompt's side in place of a prompt's bubble,
--
--   Reply from [mark] Chat ⌄        Message from [mark] Chat ⌄
--   Message from Agent [tile] Name ⌄      (its sender an Agent's coordinator)
--   Webhook from [bolt] Channel ⌄         (a webhook channel woke its Agent)
--
-- The line folds and shows the message under it (folded until asked for:
-- agents' traffic is there to open, not to read past); the sender's name
-- opens that chat, when it's one this workspace lists. A webhook's channel
-- is no chat to open: its whole line folds. The GPUI app's
-- `transcript/agent_line.rs`.
--
--   AgentLine.line { id, sender, chat_of, open }   the line
--   AgentLine.body(id, build, gap?)  what `build` makes, while the line is open
--   AgentLine.is_open(id)        tracked
--   AgentLine.lead(reply, agent) which lead a sender reads with (pure)
--   AgentLine.is_webhook(sender) a webhook channel's, not a chat's (pure)
--
-- Which lines are open is one map by message id (`forge_agent_lines_open`),
-- holding only those: a row scrolled away and back is as it was left.

local Icon = require("@self/icon")
local Mark = require("@self/mark")
local control = require("@self/control")
local locale = require("@self/locale")

local M = {}

-- Who sent it, as the host says (src/chat.rs `message`). A chat: its id
-- (`chat`), its title when it was sent, and whether this is its turn's
-- reply. A webhook channel (`kind = "webhook"`): its id (`channel`) and its
-- name when it fired, with no chat.
export type Sender = { title: string, chat: string?, reply: boolean?, kind: string?, channel: string? }
-- The Agent a chat coordinates (account/forge_agents): its name, and its
-- tile when the app has one to draw (ds/agent_tile, at 14).
export type Agent = { name: string, tile: (() -> Node)? }
-- The sending chat as it's listed now. Nil for one that isn't.
export type Listed = { title: string, mark: Mark.Name?, status: string?, detail: string?, agent: Agent? }
export type Props = {
	-- The message's id: what its open state is kept by.
	id: string,
	sender: Sender,
	chat_of: ((id: string) -> Listed?)?,
	-- Opens the sending chat (beside this one).
	open: ((chat: string, title: string) -> ())?,
}

local OPEN = ui.state("forge_agent_lines_open", {} :: { [string]: boolean })
-- The line under the pointer (its message's id): one state, not one a line.
local OVER = ui.state("forge_agent_line_over", "")

function M.is_open(id: string): boolean
	return OPEN:get()[id] == true
end

function M.toggle(id: string)
	local all = table.clone(OPEN:peek())
	all[id] = if all[id] then nil else true
	OPEN:set(all)
end

-- The line's lead: an Agent's word is a message whichever way it came.
function M.lead(reply: boolean?, agent: boolean): "message_from_agent" | "reply_from" | "message_from"
	return if agent then "message_from_agent" elseif reply then "reply_from" else "message_from"
end

function M.is_webhook(sender: Sender): boolean
	return sender.kind == "webhook"
end

function M.line(props: Props): Node
	local from = props.sender
	local webhook = M.is_webhook(from)
	local chat = if webhook then nil else from.chat
	local function now(): Listed?
		return if chat and props.chat_of then (props.chat_of(chat) :: any) else nil
	end
	local function lead(): string
		if webhook then
			return locale.s("ds.transcript.webhook_from")
		end
		local c = now()
		local which = M.lead(from.reply, c ~= nil and c.agent ~= nil)
		if which == "message_from_agent" then
			return locale.s("ds.transcript.message_from_agent")
		elseif which == "reply_from" then
			return locale.s("ds.transcript.reply_from")
		end
		return locale.s("ds.transcript.message_from")
	end
	local function title(): string
		local c = now()
		if c and c.agent then
			return c.agent.name
		end
		return if c then c.title else from.title
	end
	local function open(): boolean
		return M.is_open(props.id)
	end
	-- The sender: its mark and name. Listed, it opens the chat (and the
	-- press stays its own: the line doesn't fold under it).
	local function name(kind: string): Node
		if kind == "webhook" then
			-- (No chat behind it: a press anywhere folds the line.)
			return ui.row {
				gap = ui.raw(5, "Zeron's caption mark-to-name gap"),
				items = "center",
				min_w = 0,
				ui.div { aria_hidden = true, shrink = 0, Icon { name = "fast-tier", size = 14 } },
				ui.text { title, literal = true, truncate = true, weight = "$font.weight.medium" },
			}
		end
		local c = now()
		local mark = if c then c.mark else nil
		local tile = if c and c.agent then c.agent.tile else nil
		local it: { [any]: any } = {
			gap = ui.raw(5, "Zeron's caption mark-to-name gap"),
			items = "center",
			min_w = 0,
			ui.div {
				aria_hidden = true,
				shrink = 0,
				if tile then tile() elseif mark then Mark { name = mark, size = 14, bare = true } else Icon { name = "chat-round-line", size = 14 },
			},
			ui.text { title, literal = true, truncate = true, weight = "$font.weight.medium" },
		}
		if kind ~= "unknown" and chat then
			local to = chat
			it.role = "link"
			it.label = function(): string
				return `{lead()} {title()}`
			end
			it.cursor = "pointer"
			it.hover = { color = "$text.primary" }
			it.on_click = function()
				if props.open then
					props.open(to, title())
				end
			end
		end
		return ui.row(it)
	end
	return ui.row {
		w_full = true,
		min_w = 0,
		justify = "end",
		ui.button {
			class = "forge-agent-line",
			label = function(): string
				return locale.s(if open() then "ds.transcript.hide_message" else "ds.transcript.show_message")
			end,
			expanded = open,
			-- (A line of text that folds, not a control: no box of its own.)
			h = "auto" :: any,
			px = 0,
			py = 0,
			bg = "#00000000",
			gap = ui.raw(6, "Zeron's caption gap"),
			items = "center",
			min_w = 0,
			max_w = "80%",
			text_size = "$font.size.md",
			color = "$text.secondary",
			selectable = false,
			cursor = "pointer",
			hover = { bg = "#00000000" },
			active = { bg = "#00000000" },
			focus = control.ring,
			on_hover = function(inside: boolean)
				if inside then
					OVER:set(props.id)
				elseif OVER:peek() == props.id then
					OVER:set("")
				end
			end,
			on_click = function()
				M.toggle(props.id)
			end,
			ui.text { lead, shrink = 0 },
			-- (Made again when the chat is listed or isn't, its mark or its
			-- Agent changes; its title follows in place.)
			ui.presence(function(): string
				if webhook then
					return "webhook"
				end
				local c = now()
				if not c then
					return "unknown"
				end
				return `known:{c.mark or ""}:{if c.agent then "agent" else ""}`
			end, name, { min_w = 0 }),
			ui.div {
				aria_hidden = true,
				shrink = 0,
				-- (Faint, and the ink under the pointer: what says the line
				-- is pressed.)
				color = function(): string
					return if OVER:get() == props.id then "$text.primary" else "$text.tertiary"
				end,
				Icon {
					name = function(): string
						return if open() then "alt-arrow-up" else "alt-arrow-down"
					end,
					size = 11,
				},
			},
		},
	}
end

-- What the line shows when opened: `build`'s node, made when first asked
-- for, `gap` under what's over it (the message: 6 under its line, Zeron's
-- BODY_GAP).
function M.body(id: string, build: () -> Node, gap: number?): Node
	return ui.presence(function(): string?
		return if M.is_open(id) then "open" else nil
	end, function(): Node
		return ui.column { w_full = true, pt = ui.raw(gap or 6, "Zeron's gap between the line and its message"), build() }
	end, { w_full = true })
end

return M
