-- `open_url` (ui/agent_tools_fixture.luau, the host stubbed): a page an
-- agent asks to show opens once, in the open chat's browser tab or the
-- system browser, by the agent's target or else "Open links in".

local function settle(app: any)
	app:frames(30)
end

local function open(id: string?): any
	local app = mount("agent_tools_fixture.luau")
	app:resize(900, 700)
	-- Links as the shell sets them: the panel's tab notes what it's sent.
	app:command("set_links")
	if id then
		app:command(`go_{id}`)
	end
	settle(app)
	return app
end

local function ask(app: any, request: any)
	app:set_state("fork.open_url", request)
	settle(app)
end

local function outside(app: any): { string }
	local out = {}
	for _, c in (app:state("agent_tools_stub_calls") :: any) or {} do
		if string.sub(c, 1, 9) == "open_url:" then
			table.insert(out, string.sub(c, 10))
		end
	end
	return out
end

local function count(text: string, what: string): number
	local _, n = string.gsub(text, what, "")
	return n
end

test("open url: with Open links in Zeron, it opens in the chat's browser tab, once", function()
	local app = open("s2")
	ask(app, { seq = 1, url = "https://example.com/a", chat = "s2" })
	expect(count(app:state("calls"), "panel:https://example.com/a")).to_be(1)
	expect(#outside(app)).to_be(0)
	-- The same request seen again (another window's turn, a reload) opens
	-- nothing; the same page asked for again does.
	ask(app, { seq = 1, url = "https://example.com/a", chat = "s2", again = true })
	expect(count(app:state("calls"), "panel:https://example.com/a")).to_be(1)
	ask(app, { seq = 2, url = "https://example.com/a", chat = "s2" })
	expect(count(app:state("calls"), "panel:https://example.com/a")).to_be(2)
end)

test("open url: with Open links in the browser, it opens outside", function()
	local app = open("s2")
	app:set_state("test_open_links", "external")
	ask(app, { seq = 1, url = "https://example.com/b" })
	expect(outside(app)[1]).to_be("https://example.com/b")
	expect(app:state("calls")).never.to_contain("panel:https://example.com/b")
end)

test("open url: the agent's own target wins over the setting", function()
	local app = open("s2")
	ask(app, { seq = 1, url = "https://example.com/out", target = "external" })
	expect(outside(app)[1]).to_be("https://example.com/out")
	expect(app:state("calls")).never.to_contain("panel:https://example.com/out")
	app:set_state("test_open_links", "external")
	ask(app, { seq = 2, url = "https://example.com/in", target = "internal" })
	expect(app:state("calls")).to_contain("panel:https://example.com/in")
	expect(#outside(app)).to_be(1)
end)

test("open url: with no chat to hold the tab, it opens outside", function()
	local app = open("s2")
	app:command("no_panel")
	ask(app, { seq = 1, url = "https://example.com/c", target = "internal" })
	expect(outside(app)[1]).to_be("https://example.com/c")
end)
