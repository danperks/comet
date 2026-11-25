-- Forge: what the chat is tied to, as pills over its composer's left end
-- (ds/forge_composer_pills): its pull request, placed by the GitHub plugin
-- in the `zeron.composer.pills` slot (plugins-builtin/github
-- composer_pill.luau; any plugin may add its own there, the chat's
-- `session` above it), then the Slack threads it links to, behind one
-- "Links" pill. The Forge patches `composer-pills` and `slack-pills`.
--
-- The Links pill is the Slack mark, "Links" and how many there are, and a
-- chevron; pressed, it opens their list over it, the thread linked last
-- first. A thread's row is the Slack mark, its channel ("#help", or "Slack
-- thread" until the engine names it, and when no Slack server you
-- connected can read it) and under it the thread's first message, else its
-- address, so two threads of one channel are told apart; a click opens it
-- outside, where Slack is (the browser, or Slack's app: never the panel's
-- browser tab, which isn't signed in to it), and closes the list. The host
-- finds the threads in the chat's words and the engine is asked about each
-- once, as they're found (account/forge_slack,
-- src/chat/forge_slack_threads.rs).
--
-- They keep to the left of what floats over the composer's middle: the
-- deck's folded pill and the transcript's "Jump to latest"
-- (screens/chat/shared's pair).
--
-- `ds.Composer { forge_pills = ForgePills(session_id) }`

local Pills = require("@ds/forge_composer_pills")
local Menu = require("@ds/menu")
local FadeText = require("@ds/fade_text")
local Links = require("@ds/links")
local cues = require("@ds/cues")
local shared = require("@app/screens/chat/shared")
local slack = require("@account/forge_slack")

local function t(key: string, args: { [string]: any }?): string
	return ui.t(`chat.forge_slack.{key}`, args):get()
end

-- The list: wide enough for a channel's name and a line of its thread's
-- first message, as tall as its rows up to this many, then it scrolls.
local WIDTH, MOST_ROWS = 300, 6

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

-- (Slack's own mark, in its own colours.)
local function mark(): Node
	return ui.svg { src = "assets/icons/slack-mark.svg", w = 14, h = 14, shrink = 0, aria_hidden = true }
end

-- A row of the list, two lines high: a menu's row with a line under its
-- name (its inset above and below, the name's line, the hair between, the
-- line under it).
local function row_h(): number
	local function token(name: string, default: number): number
		local v = ui.theme.get(name)
		return if type(v) == "number" then v else default
	end
	return token("space.2", 8) * 2 + token("font.line.md", 20) + token("zeron.space.hair", 2) + token("font.line.sm", 16)
end

-- A thread's row: its channel, and what tells it from another of the same
-- channel.
local function link_row(url: string, close: () -> ()): Node
	local function channel(): string?
		local p = slack.preview(url)
		return p and p.channel
	end
	-- Opened outside, the list shut behind it.
	local function go()
		Links.outside(url)
		close()
	end
	local row: { [any]: any } = {
		class = "forge-slack-link",
		role = "link",
		label = function(): string
			local name = channel()
			return if name then t("open_in", { channel = name }) else t("open")
		end,
		h = row_h(),
		shrink = 0,
		items = "center",
		bg = "#00000000",
		-- (The keys' highlight is the pointer's, as a menu's: a ring would
		-- be cut by the list's scroll.)
		focus = { bg = "$hover", outline = 0, border = 0 },
		on_click = go,
		context_menu = Links.outside_menu(function(): string?
			return url
		end, go),
		-- (A menu's glyph box, so its name starts where a menu row's does.)
		ui.div { w = "$zeron.menu.glyph.box", h = "$zeron.menu.glyph.box", shrink = 0, items = "center", justify = "center", mark() },
		ui.column {
			grow = 1,
			min_w = 0,
			gap = "$zeron.space.hair",
			FadeText {
				function(): string
					return channel() or t("thread")
				end,
				w_full = true,
				text_size = "$font.size.md",
				line_height = "$font.line.md",
				color = "$text.primary",
			},
			FadeText {
				function(): string
					local p = slack.preview(url)
					return (p and p.message) or shown(url)
				end,
				w_full = true,
				text_size = "$font.size.sm",
				line_height = "$font.line.sm",
				color = "$text.tertiary",
			},
		},
	}
	Menu.look(row, true)
	cues.hovers(row)
	return ui.button(row)
end

-- The Links pill and the list it opens, while the chat links to any.
local SlackLinks = ui.component(function(props: { session: State<string?> }): Node
	local session = props.session
	local open = ui.use_state(false)
	local urls = ui.computed(function(): { string }
		return slack.urls(session:get())
	end)
	local function close()
		open:set(false)
	end
	-- Each asked about as it's found (once: account/forge_slack), so the
	-- list has its channels and first messages by the time it opens.
	local function ask()
		for _, url in urls:peek() do
			slack.ask(url)
		end
	end
	ui.effect(function()
		local _ = urls:get()
		ask()
	end)
	-- Another chat's threads aren't this list's: it shuts as one opens.
	-- (With none left to list, the pill and its list go: the presence below.)
	ui.effect(function()
		local _ = session:get()
		close()
	end)

	local function count(): string
		return tostring(#urls:get())
	end
	local function name(): string
		return t("links_label", { count = count() })
	end
	local pill = Pills.MenuPill {
		class = "forge-slack-links-pill",
		icon = mark(),
		text = function(): string
			return t("links")
		end,
		count = count,
		label = name,
		open = function(): boolean
			return open:get()
		end,
		-- (zgx runs a popover's own anchor's click once, open or shut: a
		-- toggle shuts it, rather than it shutting and opening again.)
		on_click = function()
			if not open:peek() then
				ask()
			end
			open:toggle()
		end,
	}
	return ui.popover(Menu.panel {
		class = "forge-slack-links",
		open = open,
		anchor = pill,
		-- (Its trigger's name, followed: how many it lists now.)
		label = name,
		placement = { side = "top", align = "start", offset = 8 },
		w = WIDTH,
		build = function(): Node
			return Menu.List {
				lines = ui.each(urls, function(url: string): Node
					return link_row(url, close)
				end, {
					key = function(url: string): string
						return url
					end,
					gap = "$zeron.list.gap",
				}),
				h = function(): number
					local lines: { string } = {}
					for _ = 1, #urls:get() do
						table.insert(lines, "row")
					end
					return Menu.list_height(lines, MOST_ROWS, row_h())
				end,
			}
		end,
	})
end)

return function(session: State<string?>): Node
	return Pills.Row {
		keep = middle,
		-- (No gap of its own: empty, it takes no room; what's placed in it
		-- brings its gap to what follows.)
		ui.slot("zeron.composer.pills", { direction = "row", items = "center", shrink = 0 }),
		-- The chat's Slack threads, behind one pill: there while it links
		-- to any (its count and its list follow them in place).
		ui.presence(function(): string?
			return if #slack.urls(session:get()) > 0 then "links" else nil
		end, function(): Node
			return SlackLinks { session = session }
		end, { shrink = 0 }),
	}
end
