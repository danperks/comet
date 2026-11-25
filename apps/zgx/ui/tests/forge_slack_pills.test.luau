-- Forge: the Slack threads a chat links to, behind one "Links" pill over
-- its composer (screens/chat/forge_pills, ds/forge_composer_pills): the
-- Slack mark, "Links", how many, a chevron. Pressed, it opens their list
-- over it, the thread linked last first (the host's order), each row the
-- Slack mark, its channel ("Slack thread" until the engine names it, and
-- when it can't) and under it the thread's first message, else its
-- address; a click opens it outside and shuts the list. (The GPUI app had a
-- pill a thread, three at most: `pill_names_the_channel_and_tooltips_the_message`.)
-- On ui/chat_fixture.luau, the host's word and the engine's answers from
-- ui/forge_slack_stub.luau (which threads a transcript links to, and in
-- what order, is the host's to find: src/chat/forge_slack_threads.rs).

local NAMED = "https://cursor.slack.com/archives/C08ABCDEF/p1754924820123456"
local UNNAMED = "https://acme.slack.com/archives/G2/p1700000000000200"
local NAMED_SHOWN = "cursor.slack.com/archives/C08ABCDEF/p1754924820123456"

local function settle(app: any)
	app:frames(30)
end

local function open(app: any, id: string)
	app:command(`go_{id}`)
	settle(app)
end

-- Where a node is (chat_parity.test.luau's).
local function box(app: any, target: string): (number, number, number, number)
	local line = app:tree(target):match("[^\n]+") or ""
	local x, y, w, h = line:match(" (%-?[%d.]+),(%-?[%d.]+) ([%d.]+)x([%d.]+)")
	expect(x ~= nil).to_be(true)
	return tonumber(x) :: number, tonumber(y) :: number, tonumber(w) :: number, tonumber(h) :: number
end

-- The Links pill, as it's called: nil with none.
local function pill(app: any): string?
	for line in app:tree():gmatch("[^\n]+") do
		local name = line:match(' button "(Slack links %(%d+%))"')
		if name then
			return `role:button "{name}"`
		end
	end
	return nil
end

-- Whether the list shows.
local function listed(app: any): boolean
	for line in app:tree():gmatch("[^\n]+") do
		if line:find(' dialog "Slack links', 1, true) and not line:find(" hidden", 1, true) then
			return true
		end
	end
	return false
end

-- The list's rows that show, top to bottom: each its name and the line
-- under it ("#help|Dan: hello").
local function rows(app: any): { string }
	local out: { string } = {}
	local at: number? = nil
	for line in app:tree():gmatch("[^\n]+") do
		if line:find(' link "Open Slack thread', 1, true) then
			at = nil
			if not line:find(" hidden", 1, true) then
				table.insert(out, "")
				at = #out
			end
		elseif at then
			local words = line:match(' text "(.-)" ')
			if words then
				out[at] = if out[at] == "" then words else `{out[at]}|{words}`
			elseif not line:find(" img ", 1, true) then
				at = nil
			end
		end
	end
	return out
end

local function asked(app: any): { string }
	return app:state("forge_slack_stub_calls") or {}
end

test("Slack links: one pill for a chat's threads, saying how many, each asked about as it's found", function()
	local app = mount("chat_fixture.luau")
	app:resize(900, 700)
	open(app, "s2")
	expect(pill(app)).to_be_nil()
	expect(#asked(app)).to_be(0)

	app:command("forge_slack_stub.threads")
	settle(app)
	-- One pill, however many threads: its words and its count whole.
	expect(pill(app)).to_be('role:button "Slack links (3)"')
	expect(app:count("~\"Slack links (\"")).to_be(1)
	expect(app:has('role:button "Slack links (3)" >> "Links"')).to_be(true)
	expect(app:has('role:button "Slack links (3)" >> "3"')).to_be(true)
	expect(#rows(app)).to_be(0)
	-- Over the composer's left end, at the deck's pill's height.
	local cx, cy = box(app, "#chat-composer")
	local x, y, _, h = box(app, 'role:button "Slack links (3)"')
	expect(math.abs(x - cx) < 1).to_be(true)
	expect(math.abs(h - 30) < 0.5).to_be(true)
	expect(math.abs(cy - (y + h) - 6) < 1).to_be(true)
	-- Each thread asked about already, before the list is opened.
	expect(#asked(app)).to_be(3)
	expect(asked(app)[1]).to_be(NAMED)

	-- The list, in the host's order: named by the engine, its channel and
	-- first message; no channel said, its plain name and first message;
	-- no answer, its plain name and its address.
	app:click('role:button "Slack links (3)"')
	settle(app)
	expect(listed(app)).to_be(true)
	expect(table.concat(rows(app), "\n")).to_be(table.concat({
		"#help-uo-support|Dan: can we use the slack mcp",
		"Slack thread|Ada: the deploy is stuck again",
		"Slack thread|acme.slack.com/archives/C1/p1700000000000100",
	}, "\n"))
	expect(app:has('role:link "Open Slack thread in #help-uo-support"')).to_be(true)
	expect(#asked(app)).to_be(3)

	-- Another chat has none of its own; back, the list is shut, and each
	-- thread was asked about once, whatever is drawn again. (What was
	-- answered isn't asked again; what couldn't be read waits.)
	open(app, "s1")
	expect(pill(app)).to_be_nil()
	expect(listed(app)).to_be(false)
	open(app, "s2")
	app:command("forge_slack_stub.threads")
	settle(app)
	expect(pill(app)).to_be('role:button "Slack links (3)"')
	expect(listed(app)).to_be(false)
	app:click('role:button "Slack links (3)"')
	settle(app)
	expect(#rows(app)).to_be(3)
	local again = asked(app)
	local named = 0
	for _, url in again do
		if url == NAMED or url == UNNAMED then
			named += 1
		end
	end
	expect(named).to_be(2)
	expect(#again).to_be(3)
end)

test("Slack links: the list opens over the pill and shuts; a click opens a thread outside", function()
	local app = mount("chat_fixture.luau")
	app:resize(900, 700)
	open(app, "s2")
	app:command("forge_slack_stub.one")
	settle(app)
	local links = 'role:button "Slack links (1)"'
	expect(pill(app)).to_be(links)
	expect(listed(app)).to_be(false)

	-- Over the pill, from its left edge, wide enough to read.
	app:click(links)
	settle(app)
	expect(listed(app)).to_be(true)
	local px, py = box(app, links)
	local x, y, w, h = box(app, 'role:dialog "Slack links (1)"')
	expect(math.abs(x - px) < 1).to_be(true)
	expect(math.abs(py - (y + h) - 8) < 1).to_be(true)
	expect(w).to_be(300)
	expect(table.concat(rows(app), "\n")).to_be("#help-uo-support|Dan: can we use the slack mcp")

	-- The pill again, Escape, or a press anywhere else shuts it.
	app:click(links)
	settle(app)
	expect(listed(app)).to_be(false)
	app:click(links)
	settle(app)
	expect(listed(app)).to_be(true)
	app:key("Escape")
	settle(app)
	expect(listed(app)).to_be(false)
	app:click(links)
	settle(app)
	expect(listed(app)).to_be(true)
	app:click("#chat-composer")
	settle(app)
	expect(listed(app)).to_be(false)
	expect(app:state("links_last")).to_be("")

	-- A row's click opens its thread outside, and shuts the list.
	app:click(links)
	settle(app)
	app:click('role:link "Open Slack thread in #help-uo-support"')
	settle(app)
	expect(app:state("links_last")).to_be(`system:{NAMED}`)
	expect(listed(app)).to_be(false)

	-- With the keys: the pill opens it, Tab reaches a row, Enter opens it.
	app:set_state("links_last", "")
	app:key("Enter")
	settle(app)
	expect(listed(app)).to_be(true)
	app:key("Tab")
	app:key("Enter")
	settle(app)
	expect(app:state("links_last")).to_be(`system:{NAMED}`)
	expect(listed(app)).to_be(false)

	-- A row's own menu: Open, Copy link.
	app:click(links)
	settle(app)
	app:right_click('role:link "Open Slack thread in #help-uo-support"')
	settle(app)
	expect(app:has('role:menuitem "Open"')).to_be(true)
	app:click('role:menuitem "Copy link"')
	settle(app)
	expect(app:clipboard()).to_be(NAMED)

	-- None left once the chat links to none: the pill and its list go.
	-- (A pick from that menu may have shut the list: where it fell outside it.)
	if not listed(app) then
		app:click(links)
		settle(app)
	end
	expect(listed(app)).to_be(true)
	app:command("forge_slack_stub.none")
	settle(app)
	expect(pill(app)).to_be_nil()
	expect(listed(app)).to_be(false)
end)

test("Slack links: more than a few, the newest first, the list scrolling past six", function()
	local app = mount("chat_fixture.luau")
	app:resize(900, 700)
	open(app, "s2")
	app:command("forge_slack_stub.threads")
	settle(app)
	app:click('role:button "Slack links (3)"')
	settle(app)
	expect(#rows(app)).to_be(3)
	-- More linked while the list is open: it stays, and follows them in
	-- place, as the pill's count does.
	app:command("forge_slack_stub.many")
	settle(app)
	local links = 'role:button "Slack links (8)"'
	expect(pill(app)).to_be(links)
	expect(listed(app)).to_be(true)
	-- (No wider for more of them: one pill.)
	local _, _, w = box(app, links)
	expect(w < 130).to_be(true)
	local all = rows(app)
	expect(#all).to_be(8)
	-- As the host says them: the thread linked last at the top.
	expect(all[1]).to_be("Slack thread|acme.slack.com/archives/C9/p1700000000008000")
	expect(all[5]).to_be("Slack thread|acme.slack.com/archives/C9/p1700000000004000")
	expect(all[6]).to_be("#help-uo-support|Dan: can we use the slack mcp")
	-- Six rows high, the rest under them: inside the window, over the pill.
	local _, ry, _, rh = box(app, 'role:link "Open Slack thread"[1]')
	local _, sy, _, sh = box(app, 'role:dialog "Slack links (8)" >> role:scroll')
	expect(math.abs(sy - ry) < 1).to_be(true)
	expect(math.abs(sh - (rh * 6 + 2 * 5)) < 1).to_be(true)
	local _, y, _, h = box(app, 'role:dialog "Slack links (8)"')
	local _, py = box(app, links)
	expect(y >= 0).to_be(true)
	expect(math.abs(py - (y + h) - 8) < 1).to_be(true)
end)

test("Slack links: a thread the engine can't read keeps its plain name and its address", function()
	local app = mount("chat_fixture.luau")
	app:resize(900, 700)
	open(app, "s2")
	app:set_state("forge_slack_stub.answers", { [NAMED] = "offline" })
	app:command("forge_slack_stub.one")
	settle(app)
	app:click('role:button "Slack links (1)"')
	settle(app)
	expect(table.concat(rows(app), "\n")).to_be(`Slack thread|{NAMED_SHOWN}`)
	expect(app:has('"Dan: can we use the slack mcp"')).to_be(false)
	app:click('role:link "Open Slack thread"')
	settle(app)
	expect(app:state("links_last")).to_be(`system:{NAMED}`)
end)
