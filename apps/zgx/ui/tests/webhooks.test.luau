-- The webhook channels' store (account/webhooks), on ui/webhooks_fixture.luau:
-- the host's calls answered by ui/webhooks_stub.luau (what was asked is
-- `webhooks_stub_calls`), the store asked through `webhooks_fixture.do` (its
-- answers `webhooks_fixture_done`).
--
-- What it keeps: a channel's secret is masked wherever it shows; what was
-- known stays while it reads again and when it can't; a rename, another
-- Agent and the switch show at once and are put back if refused; a rotate,
-- a delete and a test go one at a time on a channel; and signed out,
-- nothing stays, nor lands after.

local URL = "https://edge.zeron.test/webhooks/zwh_k3Y9k3Y9k3Y9k3Y9k3Y9k3Y9k3Y90001"
local DOTS = string.rep("•", 12)

local function open(with: string?): any
	local app = mount("webhooks_fixture.luau")
	app:frames(2)
	if with then
		app:command(with)
	end
	return app
end

local function ask(app: any, what: { [string]: any })
	app:set_state("webhooks_fixture_do", what)
	app:command("webhooks_fixture.do")
	app:frames(2)
end

-- The store's last answer.
local function last(app: any): string
	local done = (app:state("webhooks_fixture_done") :: any) or {}
	return done[#done] or ""
end

local function now(app: any): any
	return app:state("account_webhooks") :: any
end

local function names(app: any): string
	local out = {}
	for _, c in now(app).channels do
		table.insert(out, c.name)
	end
	return table.concat(out, ", ")
end

local function channel(app: any, id: string): any
	for _, c in now(app).channels do
		if c.id == id then
			return c
		end
	end
	return nil
end

local function asked(app: any): string
	return table.concat((app:state("webhooks_stub_calls") :: any) or {}, " ")
end

local function busy(app: any, id: string): string?
	return ((app:state("account_webhooks_busy") :: any) or {})[id]
end

test("Webhooks store: a channel's URL is masked to where it goes and its secret's last four", function()
	local app = open()
	ask(app, { op = "masked", text = URL })
	expect(last(app)).to_be(`masked:ok:https://edge.zeron.test/webhooks/zwh_{DOTS}0001`)
	-- A secret too short to tell apart by its end shows none of it.
	ask(app, { op = "masked", text = "https://edge.zeron.test/webhooks/zwh_abc12345" })
	expect(last(app)).to_be(`masked:ok:https://edge.zeron.test/webhooks/zwh_{DOTS}`)
	-- No `zwh_` in it: everything past the last slash is hidden.
	ask(app, { op = "masked", text = "https://edge.zeron.test/hooks/secret-thing" })
	expect(last(app)).to_be(`masked:ok:https://edge.zeron.test/hooks/{DOTS}`)
	ask(app, { op = "curl", text = URL })
	expect(last(app)).to_be(`curl:ok:curl -X POST '{URL}' -H 'Content-Type: application/json' -d '\{"message":"Hello from a webhook"}'`)
	expect(app:error()).to_be_nil()
end)

test("Webhooks store: a name is needed, and at most sixty characters", function()
	local app = open()
	for _, case in { { "Deploys", "none" }, { "   ", "empty" }, { "", "empty" }, { string.rep("a", 60), "none" }, { string.rep("a", 61), "long" }, { `  {string.rep("部", 60)}  `, "none" } } do
		ask(app, { op = "name_problem", text = case[1] })
		expect(`{#case[1]}: {last(app)}`).to_be(`{#case[1]}: name_problem:ok:{case[2]}`)
	end
end)

test("Webhooks store: the channels are read, and what was known stays when a re-read fails", function()
	local app = open("webhooks_stub.channels")
	expect(now(app).phase).to_be("unknown")
	ask(app, { op = "load" })
	expect(now(app).phase).to_be("ready")
	expect(names(app)).to_be("Deploys, Nightly, Old form")
	expect(channel(app, "wh_1").url).to_be(URL)
	expect(channel(app, "wh_1").trigger_count).to_be(3)
	-- A re-read that can't: still ready, the channels there, and why said.
	app:set_state("webhooks_stub_list", "offline")
	ask(app, { op = "load" })
	expect(now(app).phase).to_be("ready")
	expect(now(app).failure).to_be("offline")
	expect(names(app)).to_be("Deploys, Nightly, Old form")
	-- Read again, the failure goes.
	app:set_state("webhooks_stub_list", "ok")
	app:command("webhooks_stub.triggered")
	ask(app, { op = "load" })
	expect(now(app).failure).to_be_nil()
	expect(channel(app, "wh_1").trigger_count).to_be(4)
	expect(app:error()).to_be_nil()
end)

test("Webhooks store: a first read that fails says so, and reads while one is out", function()
	local app = open("webhooks_stub.channels")
	app:set_state("webhooks_stub_list", "signed_out")
	ask(app, { op = "load" })
	expect(now(app).phase).to_be("failed")
	expect(now(app).failure).to_be("signed_out")
	app:set_state("webhooks_stub_list", "ok")
	app:command("webhooks_stub.hold")
	ask(app, { op = "load" })
	expect(now(app).phase).to_be("loading")
	app:command("webhooks_stub.release")
	app:frames(2)
	expect(now(app).phase).to_be("ready")
	expect(names(app)).to_be("Deploys, Nightly, Old form")
end)

test("Webhooks store: a new channel joins the list last, and a refused one says why", function()
	local app = open("webhooks_stub.channels")
	ask(app, { op = "load" })
	ask(app, { op = "create", name = "Form", agent = "ada" })
	expect(last(app)).to_be("create:ok:wh_4")
	expect(names(app)).to_be("Deploys, Nightly, Old form, Form")
	expect(channel(app, "wh_4").agent_id).to_be("ada")
	expect(asked(app)).to_contain("create:Form:ada")
	app:set_state("webhooks_stub_refuse", "agent_not_found")
	ask(app, { op = "create", name = "Other", agent = "nobody" })
	expect(last(app)).to_be("create:!agent_not_found")
	expect(names(app)).to_be("Deploys, Nightly, Old form, Form")
	-- The account's limit, in the edge's word.
	ask(app, { op = "create", name = "Five", agent = "ada" })
	ask(app, { op = "create", name = "Six", agent = "ada" })
	expect(last(app)).to_be("create:!limit_reached")
	expect(#now(app).channels).to_be(5)
	expect(app:error()).to_be_nil()
end)

test("Webhooks store: a rename, another Agent and the switch show at once, then take the edge's answer", function()
	local app = open("webhooks_stub.channels")
	ask(app, { op = "load" })
	app:command("webhooks_stub.hold")
	ask(app, { op = "rename", id = "wh_1", name = "Releases" })
	ask(app, { op = "assign", id = "wh_1", agent = "bo" })
	ask(app, { op = "set_enabled", id = "wh_1", on = false })
	-- Shown before any answer.
	local shown = channel(app, "wh_1")
	expect(`{shown.name} {shown.agent_id} {shown.enabled}`).to_be("Releases bo false")
	expect(last(app)).to_be("")
	app:command("webhooks_stub.release")
	app:frames(2)
	local kept = channel(app, "wh_1")
	expect(`{kept.name} {kept.agent_id} {kept.enabled}`).to_be("Releases bo false")
	expect(last(app)).to_be("set_enabled:ok:wh_1")
	expect(asked(app)).to_contain("update:wh_1:name=Releases update:wh_1:agent_id=bo update:wh_1:enabled=false")
	-- Its secret is as it was: a change is no rotation.
	expect(kept.url).to_be(URL)
	expect(app:error()).to_be_nil()
end)

test("Webhooks store: a refused change is put back, with why, and the channels read again", function()
	local app = open("webhooks_stub.channels")
	ask(app, { op = "load" })
	app:command("webhooks_stub.hold")
	app:set_state("webhooks_stub_refuse", "agent_not_found")
	ask(app, { op = "assign", id = "wh_1", agent = "nobody" })
	expect(channel(app, "wh_1").agent_id).to_be("nobody")
	app:command("webhooks_stub.release")
	app:frames(2)
	app:command("webhooks_stub.release")
	app:frames(2)
	expect(last(app)).to_be("assign:!agent_not_found")
	expect(channel(app, "wh_1").agent_id).to_be("ada")
	expect(asked(app)).to_contain("update:wh_1:agent_id=nobody list")
	-- One that isn't there is refused before it's asked.
	ask(app, { op = "rename", id = "wh_9", name = "Ghost" })
	expect(last(app)).to_be("rename:!not_found")
	expect(asked(app)).never.to_contain("update:wh_9")
	expect(app:error()).to_be_nil()
end)

test("Webhooks store: a rotate gives a new URL, one thing at a time on a channel", function()
	local app = open("webhooks_stub.channels")
	ask(app, { op = "load" })
	app:command("webhooks_stub.hold")
	ask(app, { op = "rotate", id = "wh_1" })
	expect(busy(app, "wh_1")).to_be("rotate")
	-- Another while it's out is refused, unasked; another channel's goes.
	ask(app, { op = "delete", id = "wh_1" })
	expect(last(app)).to_be("delete:!busy")
	ask(app, { op = "rotate", id = "wh_2" })
	expect(busy(app, "wh_2")).to_be("rotate")
	app:command("webhooks_stub.release")
	app:frames(2)
	expect(busy(app, "wh_1")).to_be_nil()
	expect(channel(app, "wh_1").url).never.to_be(URL)
	expect(channel(app, "wh_1").url).to_contain("/webhooks/zwh_")
	expect(asked(app)).never.to_contain("delete:wh_1")
	expect(names(app)).to_be("Deploys, Nightly, Old form")
	-- Refused, its URL stays.
	local was = channel(app, "wh_1").url
	app:set_state("webhooks_stub_refuse", "offline")
	ask(app, { op = "rotate", id = "wh_1" })
	expect(last(app)).to_be("rotate:!offline")
	expect(channel(app, "wh_1").url).to_be(was)
	expect(busy(app, "wh_1")).to_be_nil()
	expect(app:error()).to_be_nil()
end)

test("Webhooks store: a deleted channel leaves the list, and one already gone is gone", function()
	local app = open("webhooks_stub.channels")
	ask(app, { op = "load" })
	ask(app, { op = "delete", id = "wh_2" })
	expect(last(app)).to_be("delete:ok")
	expect(names(app)).to_be("Deploys, Old form")
	-- Refused: still there.
	app:set_state("webhooks_stub_refuse", "offline")
	ask(app, { op = "delete", id = "wh_1" })
	expect(last(app)).to_be("delete:!offline")
	expect(names(app)).to_be("Deploys, Old form")
	-- Deleted elsewhere since: the edge's "not_found" drops it here too.
	app:set_state("webhooks_stub_refuse", "not_found")
	ask(app, { op = "delete", id = "wh_3" })
	expect(last(app)).to_be("delete:!not_found")
	expect(names(app)).to_be("Deploys")
	expect(app:error()).to_be_nil()
end)

test("Webhooks store: a test posts to the channel's secret, says where it went, and its count is read again", function()
	local app = open("webhooks_stub.channels")
	ask(app, { op = "load" })
	ask(app, { op = "test", id = "wh_1" })
	expect(last(app)).to_be("test:ok:delivered")
	expect(asked(app)).to_contain("test:zwh_k3Y9k3Y9k3Y9k3Y9k3Y9k3Y9k3Y90001 list")
	expect(channel(app, "wh_1").trigger_count).to_be(4)
	app:set_state("webhooks_stub_test", "queued")
	ask(app, { op = "test", id = "wh_1" })
	expect(last(app)).to_be("test:ok:queued")
	app:set_state("webhooks_stub_test", "agent_paused")
	ask(app, { op = "test", id = "wh_1" })
	expect(last(app)).to_be("test:!agent_paused")
	expect(channel(app, "wh_1").trigger_count).to_be(5)
	-- One that's off is refused in the edge's word.
	ask(app, { op = "test", id = "wh_2" })
	expect(last(app)).to_be("test:!channel_disabled")
	expect(busy(app, "wh_2")).to_be_nil()
	expect(app:error()).to_be_nil()
end)

test("Webhooks store: signed out, nothing stays, and an answer on its way is dropped", function()
	local app = open("webhooks_stub.channels")
	ask(app, { op = "load" })
	app:command("webhooks_stub.hold")
	ask(app, { op = "create", name = "Late", agent = "ada" })
	ask(app, { op = "rotate", id = "wh_1" })
	ask(app, { op = "load" })
	ask(app, { op = "forget" })
	expect(now(app).phase).to_be("unknown")
	expect(#now(app).channels).to_be(0)
	expect(busy(app, "wh_1")).to_be_nil()
	local answers = #((app:state("webhooks_fixture_done") :: any) or {})
	app:command("webhooks_stub.release")
	app:frames(2)
	-- The last account's answers land nowhere.
	expect(#now(app).channels).to_be(0)
	expect(now(app).phase).to_be("unknown")
	expect(#((app:state("webhooks_fixture_done") :: any) or {})).to_be(answers)
	expect(app:error()).to_be_nil()
end)
