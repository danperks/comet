-- `notify_user` (ui/agent_tools_fixture.luau, the host stubbed): the banner
-- is the host's (src/agent_tools/notify_user.rs); the window rings the
-- "request" chime for a high-urgency ping, once, and not for a normal one.

local function settle(app: any)
	app:frames(30)
end

local function open(): any
	local app = mount("agent_tools_fixture.luau")
	app:resize(900, 700)
	settle(app)
	return app
end

local function ping(app: any, p: any)
	app:set_state("fork.notify_user", p)
	settle(app)
end

local function chimes(app: any): number
	local n = 0
	for _, c in (app:state("settings_stub_calls") :: any) or {} do
		if c == "sound.play:request" then
			n += 1
		end
	end
	return n
end

test("notify user: an urgent ping rings once, a normal one doesn't", function()
	local app = open()
	ping(app, { seq = 1, urgency = "normal", chat = "s2" })
	expect(chimes(app)).to_be(0)
	ping(app, { seq = 2, urgency = "high", chat = "s2" })
	expect(chimes(app)).to_be(1)
	-- The same ping seen again (another window, a reload) is not rung again.
	ping(app, { seq = 2, urgency = "high", chat = "s2", again = true })
	expect(chimes(app)).to_be(1)
	ping(app, { seq = 3, urgency = "high" })
	expect(chimes(app)).to_be(2)
end)
