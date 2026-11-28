-- Forge (markdown-chips): a pull request's link in a reply carries its
-- state's glyph (ds/markdown, ds/forge_pr_glyph, account/forge_pr_links),
-- as the GPUI app's markdown/chips.rs stated it: a glyph before a link
-- whose pull request is known, GitHub's and Cursor Origin's alike; none,
-- and no room held, for one that isn't; one glyph for a label in several
-- runs; each address asked about once, whatever is drawn again. On
-- ui/chat_fixture.luau, the host's answers from ui/forge_pr_links_stub.luau
-- (the cache and when to ask again are the host's: src/forge_pr_links.rs).

local PrGlyph = require("@ds/forge_pr_glyph")

local OPEN = "https://github.com/xai-org/backoffice/pull/431"
local DRAFT = "https://github.com/xai-org/backoffice/pull/432"
local ORIGIN = "https://cursor.com/codebase/acme/zeron/pull/7"
local UNREAD = "https://github.com/acme/private/pull/9"
local CLOSED = "https://github.com/xai-org/backoffice/pull/433"

-- The glyph (14) and its gap before a link's words.
local GLYPH = 17

local function chat(answers: { [string]: string }?): any
	local app = mount("chat_fixture.luau")
	app:resize(900, 700)
	app:command("go_s2")
	app:frames(30)
	if answers then
		app:set_state("forge_pr_links_stub.answers", answers)
	end
	app:command("forge_pr_links_stub.turn")
	app:frames(30)
	return app
end

-- How far the link labelled `label` starts after its paragraph's text
-- (chips.test.luau's): the glyph and its gap, or nothing.
local function lead(app: any, label: string): number
	local text_x: number? = nil
	for line in app:tree("#transcript"):gmatch("[^\n]+") do
		local tx = line:match("^%s*@%d+ text .- (%-?%d+),%-?%d+ %d+x%d+")
		if tx then
			text_x = tonumber(tx)
		end
		local lx = line:match(`^%s*@%d+ link "{label}" (%-?%d+),`)
		if lx and text_x then
			return (tonumber(lx) :: number) - text_x
		end
	end
	error(`no link "{label}":\n{app:tree("#transcript")}`)
end

local function asked(app: any): { string }
	return app:state("forge_pr_links_stub_calls") or {}
end

local function times(list: { string }, url: string): number
	local n = 0
	for _, said in list do
		if said == url then
			n += 1
		end
	end
	return n
end

test("a pull request's link has its state's glyph before it, GitHub's and Cursor Origin's alike", function()
	local app = chat()
	expect(lead(app, "#431")).to_be(GLYPH)
	expect(lead(app, "the draft")).to_be(GLYPH)
	expect(lead(app, "Origin 7")).to_be(GLYPH)
	-- An address written bare is its link too.
	expect(lead(app, "https://github.com/xai%-org/backoffice/pull/431")).to_be(GLYPH)
	-- Still links: one opens its pull request.
	expect(app:has('role:link "#431"')).to_be(true)
end)

test("a pull request that can't be read, and a link that's no pull request, are plain links: no room held", function()
	local app = chat()
	expect(lead(app, "#9")).to_be(0)
	expect(lead(app, "the repo")).to_be(0)
	-- The one that can't be read was asked about; the repository never.
	expect(times(asked(app), UNREAD)).to_be(1)
	expect(times(asked(app), "https://github.com/xai-org/backoffice")).to_be(0)
end)

test("a label in two runs is one link: one glyph, before its first words", function()
	local known = chat()
	local unknown = chat({})
	expect(lead(known, "fix")).to_be(GLYPH)
	expect(lead(unknown, "fix")).to_be(0)
	-- Its later words moved by that one glyph, not by two.
	expect(lead(known, " the thing") - lead(unknown, " the thing")).to_be(GLYPH)
end)

test("each address is asked about once, however often it's drawn; again when the host says it's worth it", function()
	local app = chat()
	-- (The open one is linked twice.)
	expect(#asked(app)).to_be(5)
	for _, url in { OPEN, DRAFT, ORIGIN, UNREAD, CLOSED } do
		expect(times(asked(app), url)).to_be(1)
	end
	app:command("go_s1")
	app:frames(30)
	app:command("go_s2")
	app:frames(30)
	app:command("forge_pr_links_stub.turn")
	app:frames(30)
	expect(#asked(app)).to_be(5)

	app:command("forge_pr_links_stub.tick")
	app:frames(30)
	expect(#asked(app)).to_be(10)
	expect(times(asked(app), OPEN)).to_be(2)
end)

test("a pull request heard of after its link showed gets its glyph in place", function()
	local app = chat({})
	expect(lead(app, "#431")).to_be(0)
	expect(lead(app, "Origin 7")).to_be(0)
	app:set_state("forge_pr_links_stub.answers", { [OPEN] = "open", [ORIGIN] = "merged" })
	app:command("forge_pr_links_stub.tick")
	app:frames(30)
	expect(lead(app, "#431")).to_be(GLYPH)
	expect(lead(app, "Origin 7")).to_be(GLYPH)
	expect(lead(app, "the draft")).to_be(0)
end)

test("each state has its own glyph, in its own colour: merged the merge mark, violet's token", function()
	local function says(state: string): string
		local icon = PrGlyph.icon(state) :: any
		return `{icon.src} {icon.tint}`
	end
	expect(says("open")).to_be("assets/icons/ui/pull-request.svg $zeron.pr.open")
	expect(says("draft")).to_be("assets/icons/ui/pull-request-draft.svg $zeron.pr.draft")
	expect(says("merged")).to_be("assets/icons/ui/git-merge.svg $zeron.pr.merged")
	expect(says("closed")).to_be("assets/icons/ui/pull-request-closed.svg $zeron.pr.closed")
	expect(PrGlyph.icon("unknown")).to_be(nil)
	-- One size and gap whatever the state: a link doesn't move as it lands.
	for _, state in { "open", "draft", "merged", "closed" } do
		local icon = PrGlyph.icon(state) :: any
		expect(icon.size + icon.gap).to_be(GLYPH)
	end
end)

test("only a pull request's address is one: GitHub's and Cursor Origin's", function()
	for _, url in {
		OPEN,
		ORIGIN,
		"https://github.com/xai-org/backoffice/pull/431/files",
		"https://github.com/xai-org/backoffice/pull/431#issuecomment-1",
		"http://www.github.com/a/b/pull/1?diff=split",
	} do
		expect(`{url}: {PrGlyph.names(url)}`).to_be(`{url}: true`)
	end
	for _, url in {
		"https://github.com/xai-org/backoffice",
		"https://github.com/xai-org/backoffice/issues/431",
		"https://github.com/xai-org/backoffice/pulls",
		"https://example.com/a/b/pull/1",
		"https://notgithub.com/a/b/pull/1",
		"https://cursor.com/a/b/pull/1",
		"zeron-file:a/pull/1",
		"/work/atlas/pull/1",
	} do
		expect(`{url}: {PrGlyph.names(url)}`).to_be(`{url}: false`)
	end
end)
