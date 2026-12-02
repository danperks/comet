-- What's made on a Cursor account from the window (src/cursor_cloud.rs, through
-- account/cursor_cloud): a Grok Bot, a project, a Cloud Agent. Each is a dialog
-- of its own, asked for from the sidebar's Bots "+" and a Cursor project's
-- menu, and from Settings → Cloud, so the window has one of each
-- (`cursor_create.Dialogs()`, placed with the sidebar's).
--
--   cursor_create.new_bot(slot?)       the New Bot dialog, opened
--   cursor_create.new_project(slot?)   the New Cursor Project dialog
--   cursor_create.new_agent(slot?)     the New Cloud Agent dialog
--   cursor_create.Dialogs()            the three (a list of nodes), closed until asked for
--
-- With more than one account a dialog asks which; with one, it's that one.
-- A bot or agent made opens its chat; a refusal (a key Cursor turned down, the
-- edge offline) is said under the fields and the dialog stays.

local ds = require("@ds")
local cc = require("@account/cursor_cloud")
local route = require("@app/screens/shell/route")

local M = {}

local bot_open = ui.state("cursor_create_bot_open", false)
local project_open = ui.state("cursor_create_project_open", false)
local agent_open = ui.state("cursor_create_agent_open", false)

local name = ui.state("cursor_create_name", "")
local text = ui.state("cursor_create_text", "")
local slot = ui.state("cursor_create_slot", "" :: any)
local busy = ui.state("cursor_create_busy", false)
local failure = ui.state("cursor_create_failure", nil :: string?)

local function trimmed(s: string): string
	return string.match(s, "^%s*(.-)%s*$") or ""
end

-- The account chosen: asked for, else the first (none connected: "", which
-- the host answers with why).
local function begin(asked: string?)
	local first = cc.now:peek().accounts[1]
	name:set("")
	text:set("")
	busy:set(false)
	failure:set(nil)
	slot:set(asked or (if first then first.slot else ""))
end

function M.new_bot(asked: string?)
	begin(asked)
	bot_open:set(true)
end

function M.new_project(asked: string?)
	begin(asked)
	project_open:set(true)
end

function M.new_agent(asked: string?)
	begin(asked)
	agent_open:set(true)
end

-- Which account, as a Select, only when there are several.
local function account_choice(): Node
	return ui.show(
		function(): boolean
			return #cc.now:get().accounts > 1
		end,
		ds.Select {
			value = slot,
			label = ui.t("cursor_cloud.create.account"),
			options = function(): { any }
				local out = {}
				for _, a in cc.now:get().accounts do
					table.insert(out, { value = a.slot, label = a.name })
				end
				return out
			end,
		}
	)
end

local function failure_line(): Node
	return ui.show(
		function(): boolean
			return failure:get() ~= nil
		end,
		ui.text {
			function(): string
				return failure:get() or ""
			end,
			id = "cursor-create-failure",
			w_full = true,
			wrap = true,
			text_size = "$font.size.sm",
			line_height = "$font.line.sm",
			color = "$zeron.tone.danger.ink",
		}
	)
end

-- Runs `make` (a call answered with `(made, why)`), keeping the dialog open
-- while it's out and when it's refused.
local function submit(open: State<boolean>, make: (done: (any?, string?) -> ()) -> ())
	if busy:peek() then
		return
	end
	busy:set(true)
	failure:set(nil)
	make(function(made: any?, why: string?)
		busy:set(false)
		if why ~= nil then
			failure:set(cc.says(why))
			return
		end
		open:set(false)
		-- (Its chat: a bot's, an agent's, a project's coordinator.)
		local chat = if type(made) == "table" then (made.chat or made.id) else nil
		if type(chat) == "string" and chat ~= "" then
			route.open_session(chat)
		end
	end)
end

local function made(call: () -> any): (done: (any?, string?) -> ()) -> ()
	return function(done)
		call():after(function(answer: any)
			cc.load()
			done(answer or {}, nil)
		end, function(e: any)
			done(nil, if type(e) == "table" and type(e.message) == "string" then e.message else "failed")
		end)
	end
end

local function chosen(): string?
	local s = slot:peek()
	return if type(s) == "string" and s ~= "" then s else nil
end

local function bot_dialog(): Node
	return ds.Dialog {
		open = bot_open,
		title = ui.t("cursor_cloud.new_bot.title") :: any,
		size = "sm",
		confirm = {
			label = ui.t("cursor_cloud.create.confirm") :: any,
			keep_open = true,
			busy = function(): boolean
				return busy:get()
			end,
			disabled = function(): boolean
				return trimmed(name:get()) == ""
			end,
			on_click = function()
				submit(bot_open, function(done)
					cc.create_bot(trimmed(name:peek()), if trimmed(text:peek()) == "" then nil else trimmed(text:peek()), chosen(), function(bot: any?, why: string?)
						-- (A bot's id is its chat's.)
						done(bot, why)
					end)
				end)
			end,
		},
		ui.column {
			w_full = true,
			gap = "$space.3",
			ds.TextField {
				value = name,
				label = ui.t("cursor_cloud.new_bot.name"),
				placeholder = ui.t("cursor_cloud.new_bot.name_placeholder"),
				w_full = true,
				autofocus = true,
			},
			ds.TextField {
				value = text,
				label = ui.t("cursor_cloud.new_bot.description"),
				placeholder = ui.t("cursor_cloud.new_bot.description_placeholder"),
				w_full = true,
			},
			account_choice(),
			failure_line(),
		},
	}
end

local function project_dialog(): Node
	return ds.Dialog {
		open = project_open,
		title = ui.t("cursor_cloud.new_project.title") :: any,
		size = "sm",
		confirm = {
			label = ui.t("cursor_cloud.create.confirm") :: any,
			keep_open = true,
			busy = function(): boolean
				return busy:get()
			end,
			disabled = function(): boolean
				return trimmed(name:get()) == ""
			end,
			on_click = function()
				submit(
					project_open,
					made(function(): any
						return cc.create_project {
							slot = chosen(),
							name = trimmed(name:peek()),
							prompt = if trimmed(text:peek()) == "" then nil else trimmed(text:peek()),
						}
					end)
				)
			end,
		},
		ui.column {
			w_full = true,
			gap = "$space.3",
			ds.TextField {
				value = name,
				label = ui.t("cursor_cloud.new_project.name"),
				placeholder = ui.t("cursor_cloud.new_project.name_placeholder"),
				w_full = true,
				autofocus = true,
			},
			ds.TextField {
				value = text,
				label = ui.t("cursor_cloud.new_project.prompt"),
				placeholder = ui.t("cursor_cloud.new_project.prompt_placeholder"),
				w_full = true,
			},
			account_choice(),
			failure_line(),
		},
	}
end

local function agent_dialog(): Node
	return ds.Dialog {
		open = agent_open,
		title = ui.t("cursor_cloud.new_agent.title") :: any,
		size = "sm",
		confirm = {
			label = ui.t("cursor_cloud.create.confirm") :: any,
			keep_open = true,
			busy = function(): boolean
				return busy:get()
			end,
			disabled = function(): boolean
				return trimmed(text:get()) == ""
			end,
			on_click = function()
				submit(
					agent_open,
					made(function(): any
						return cc.create_agent {
							slot = chosen(),
							name = if trimmed(name:peek()) == "" then nil else trimmed(name:peek()),
							prompt = trimmed(text:peek()),
						}
					end)
				)
			end,
		},
		ui.column {
			w_full = true,
			gap = "$space.3",
			ds.TextField {
				value = text,
				label = ui.t("cursor_cloud.new_agent.prompt"),
				placeholder = ui.t("cursor_cloud.new_agent.prompt_placeholder"),
				w_full = true,
				autofocus = true,
			},
			ds.TextField {
				value = name,
				label = ui.t("cursor_cloud.new_agent.name"),
				placeholder = ui.t("cursor_cloud.new_agent.name_placeholder"),
				w_full = true,
			},
			account_choice(),
			failure_line(),
		},
	}
end

-- (Each a node of its own, placed in the sidebar's holder beside its other
-- dialogs: a dialog takes no room where it stands.)
function M.Dialogs(): { Node }
	return { bot_dialog(), project_dialog(), agent_dialog() }
end

return M
