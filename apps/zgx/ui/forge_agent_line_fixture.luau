-- Forge: the line over a message another chat sent (ds/forge_agent_line), as
-- each sender reads: a listed chat's message, its turn's reply, a chat no
-- longer listed, an Agent's coordinator, and a webhook channel. For captures and tests
-- (tests/forge_agent_line; `fixture=forge_agent_line_fixture.luau`).

ui.theme.strict("warn")
local ds = require("@ds")
ds.setup()
local AgentLine = require("@ds/forge_agent_line")

-- The chats this workspace lists; `opened`, what a name's press opened.
local LISTED: { [string]: AgentLine.Listed } = {
	layout = { title = "Layout pass", mark = "claude" },
	flake = { title = "t-3: Fix the flake", mark = "openai" },
	lead = { title = "Lead's session", agent = { name = "Zeron" } },
}
local opened = ui.state("fixture_opened", "")

local function line(id: string, sender: AgentLine.Sender, words: string): Node
	return ui.column {
		w_full = true,
		AgentLine.line {
			id = id,
			sender = sender,
			chat_of = function(chat: string): AgentLine.Listed?
				return LISTED[chat]
			end,
			open = function(chat: string, title: string)
				opened:set(`{chat}: {title}`)
			end,
		},
		AgentLine.body(id, function(): Node
			return ui.row { w_full = true, justify = "end", ui.text { words, color = "$text.primary" } }
		end),
	}
end

return ui.column {
	w_full = true,
	h_full = true,
	bg = "$zeron.window",
	p = "$space.5",
	gap = "$space.4",
	line("m1", { chat = "layout", title = "Old title" }, "Go."),
	line("m2", { chat = "flake", title = "t-3: Fix the flake", reply = true }, "Done."),
	line("m3", { chat = "gone", title = "Gone chat", reply = true }, "Nobody home."),
	line("m4", { chat = "lead", title = "Lead's session" }, "Report when done."),
	line("m5", { kind = "webhook", channel = "ch-1", title = "GitHub Deploys" }, '{"event":"deploy","status":"ok"}'),
	ui.text { function(): string
		return `opened {opened:get()}`
	end, color = "$text.tertiary" },
}
