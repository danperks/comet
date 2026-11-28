-- Forge: the Slack threads a chat links to, as pills over its composer
-- (screens/chat/forge_pills, ds/forge_composer_pills), as the GPUI app's
-- `pill_names_the_channel_and_tooltips_the_message` stated them: one a
-- thread, three at most, each the Slack mark and its channel ("Slack
-- thread" until the engine names it, and when it can't), the thread's
-- first message and address under the pointer, a click opening it
-- outside. On ui/chat_fixture.luau, the host's word and the engine's
-- answers from ui/forge_slack_stub.luau (which threads a transcript links
-- to is the host's to find: src/chat/forge_slack_threads.rs).

local NAMED = "https://cursor.slack.com/archives/C08ABCDEF/p1754924820123456"
local UNNAMED = "https://acme.slack.com/archives/G2/p1700000000000200"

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

-- How many Slack pills show.
local function pills(app: any): number
	local n = 0
	for line in app:tree():gmatch("[^\n]+") do
		if line:find("Open Slack thread", 1, true) and line:find("link", 1, true) then
			n += 1
		end
	end
	return n
end

local function asked(app: any): { string }
	return app:state("forge_slack_stub_calls") or {}
end

test("Slack pills: a chat's threads, each by its channel or its plain name", function()
	local app = mount("chat_fixture.luau")
	app:resize(900, 700)
	open(app, "s2")
	expect(pills(app)).to_be(0)
	expect(#asked(app)).to_be(0)

	app:command("forge_slack_stub.threads")
	settle(app)
	expect(pills(app)).to_be(3)
	-- Named by the engine: its channel. No channel said, or no answer: its
	-- plain name.
	expect(app:has('role:link "Open Slack thread in #help-uo-support" >> "#help-uo-support"')).to_be(true)
	expect(app:count('role:link "Open Slack thread" >> "Slack thread"')).to_be(2)
	-- Over the composer's left end, side by side, first mention first.
	local cx, cy = box(app, "#chat-composer")
	local x, y, _, h = box(app, 'role:link "Open Slack thread in #help-uo-support"')
	expect(math.abs(x - cx) < 1).to_be(true)
	expect(math.abs(h - 30) < 0.5).to_be(true)
	expect(math.abs(cy - (y + h) - 6) < 1).to_be(true)

	-- Each thread asked about once, whatever is drawn again.
	expect(#asked(app)).to_be(3)
	expect(asked(app)[1]).to_be(NAMED)
	open(app, "s1")
	expect(pills(app)).to_be(0)
	open(app, "s2")
	app:command("forge_slack_stub.threads")
	settle(app)
	expect(pills(app)).to_be(3)
	local again = asked(app)
	local named = 0
	for _, url in again do
		if url == NAMED or url == UNNAMED then
			named += 1
		end
	end
	-- (What was answered isn't asked again; what couldn't be read waits.)
	expect(named).to_be(2)
	expect(#again).to_be(3)
end)

test("Slack pills: the first message and address under the pointer, a click opens it outside", function()
	local app = mount("chat_fixture.luau")
	app:resize(900, 700)
	open(app, "s2")
	app:command("forge_slack_stub.one")
	settle(app)
	expect(pills(app)).to_be(1)

	app:hover('role:link "Open Slack thread in #help-uo-support"')
	expect(app:wait('"Dan: can we use the slack mcp"', { timeout_ms = 3000 })).to_be(true)
	expect(app:has('"cursor.slack.com/archives/C08ABCDEF/p1754924820123456"')).to_be(true)

	app:click('role:link "Open Slack thread in #help-uo-support"')
	settle(app)
	expect(app:state("links_last")).to_be(`system:{NAMED}`)

	-- Another chat has none of its own: the host says each chat's.
	open(app, "s1")
	expect(pills(app)).to_be(0)
	-- And none left once the chat links to none.
	open(app, "s2")
	app:command("forge_slack_stub.one")
	settle(app)
	expect(pills(app)).to_be(1)
	app:command("forge_slack_stub.none")
	settle(app)
	expect(pills(app)).to_be(0)
end)

test("Slack pills: a thread the engine can't read keeps its plain name and its address", function()
	local app = mount("chat_fixture.luau")
	app:resize(900, 700)
	open(app, "s2")
	app:set_state("forge_slack_stub.answers", { [NAMED] = "offline" })
	app:command("forge_slack_stub.one")
	settle(app)
	expect(app:has('role:link "Open Slack thread" >> "Slack thread"')).to_be(true)
	app:hover('role:link "Open Slack thread"')
	expect(app:wait('"cursor.slack.com/archives/C08ABCDEF/p1754924820123456"', { timeout_ms = 3000 })).to_be(true)
	expect(app:has('"Dan: can we use the slack mcp"')).to_be(false)
	app:click('role:link "Open Slack thread"')
	settle(app)
	expect(app:state("links_last")).to_be(`system:{NAMED}`)
end)
