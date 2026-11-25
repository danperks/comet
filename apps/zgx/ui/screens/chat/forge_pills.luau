-- Forge: what the chat is tied to, as pills over its composer's left end
-- (ds/forge_composer_pills): its pull request, placed by the GitHub plugin
-- in the `zeron.composer.pills` slot (plugins-builtin/github
-- composer_pill.luau; any plugin may add its own there, the chat's
-- `session` above it), then the Slack threads it links to, three at most.
-- The Forge patches `composer-pills` and `slack-pills`.
--
-- A Slack thread's pill is the Slack mark and its channel ("#help", or
-- "Slack thread" until the engine names it, and when no Slack server you
-- connected can read it), the thread's first message and its address under
-- the pointer; a click opens it outside, where Slack is (the browser, or
-- Slack's app: never the panel's browser tab, which isn't signed in to
-- it). The host finds the threads in the chat's words and asks the engine
-- about each once (account/forge_slack, src/chat/forge_slack_threads.rs).
--
-- They keep to the left of what floats over the composer's middle: the
-- deck's folded pill and the transcript's "Jump to latest"
-- (screens/chat/shared's pair).
--
-- `ds.Composer { forge_pills = ForgePills(session_id) }`

local Pills = require("@ds/forge_composer_pills")
local HoverCard = require("@ds/hover_card")
local Links = require("@ds/links")
local shared = require("@app/screens/chat/shared")
local slack = require("@account/forge_slack")

local function t(key: string, args: { [string]: any }?): string
	return ui.t(`chat.forge_slack.{key}`, args):get()
end

-- How wide the pair over the composer's middle is now (0 with neither).
local function middle(): number
	local jump = shared.pill_width_of("jump", shared.at_foot:get()):get() or 0
	local waiting = shared.pill_width_of("waiting", "window"):get() or 0
	return jump + waiting + (if jump > 0 and waiting > 0 then Pills.GAP else 0)
end

-- A thread's address as it's read: no scheme, no query (a reply's link
-- names its parent there).
local function shown(url: string): string
	local bare = string.gsub(url, "^https?://", "")
	return (string.gsub(bare, "[?#].*$", ""))
end

local function slack_pill(url: string): Node
	slack.ask(url)
	local function channel(): string?
		local p = slack.preview(url)
		return p and p.channel
	end
	local function message(): string?
		local p = slack.preview(url)
		return p and p.message
	end
	return Pills.Pill {
		class = "forge-slack-pill",
		-- (Slack's own mark, in its own colours.)
		icon = ui.svg { src = "assets/icons/slack-mark.svg", w = 14, h = 14, shrink = 0, aria_hidden = true },
		text = function(): string
			return channel() or t("thread")
		end,
		label = function(): string
			local name = channel()
			return if name then t("open_in", { channel = name }) else t("open")
		end,
		tooltip = HoverCard.Tip {
			px = "$space.2",
			py = "$space.1",
			max_w = 320,
			ui.show(function(): boolean
				return message() ~= nil
			end, ui.text {
				function(): string
					return message() or ""
				end,
				text_size = "$font.size.xs",
				color = "$text.primary",
				wrap = true,
			}),
			ui.text { shown(url), text_size = "$font.size.xs", color = "$text.tertiary", truncate = true },
		},
		on_click = function()
			Links.outside(url)
		end,
		context_menu = Links.outside_menu(function(): string?
			return url
		end),
	}
end

return function(session: State<string?>): Node
	return Pills.Row {
		keep = middle,
		-- (No gap of its own: empty, it takes no room; what's placed in it
		-- brings its gap to what follows.)
		ui.slot("zeron.composer.pills", { direction = "row", items = "center", shrink = 0 }),
		-- The chat's Slack threads: made again as they change (a chat
		-- opened, a thread first linked).
		ui.presence(function(): string?
			local urls = slack.urls(session:get())
			return if #urls > 0 then table.concat(urls, "\n") else nil
		end, function(): Node
			local row: { [any]: any } = { class = "forge-slack-pills", items = "center", gap = Pills.gap, min_w = 0, shrink = 1 }
			for i, url in slack.urls(session:peek()) do
				row[i] = slack_pill(url)
			end
			return ui.row(row)
		end, { shrink = 1, min_w = 0 }),
	}
end
