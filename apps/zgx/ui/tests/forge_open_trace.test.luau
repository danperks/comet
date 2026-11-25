-- Forge (open-chat-trace): `ZERON_TRACE_OPEN_CHAT`'s `first_paint`, the
-- scripts' half (screens/chat/forge_open_trace): with the knob on, the host
-- is told a frame after the open chat's rows change, and never for a chat
-- with none; off, never at all. (The phases' lines and their milliseconds
-- are the host's: src/chat/open_trace.rs.) On ui/forge_open_trace_stub.luau's
-- two fixtures.

local function painted(app: any): number
	return app:state("forge_open_trace_painted") :: number
end

local function rows(n: number): { any }
	local out = {}
	for i = 1, n do
		out[i] = { id = `m{i}`, text = `row {i}` }
	end
	return out
end

test("open-chat trace: the host is told once the open chat's rows have been drawn", function()
	local app = mount("forge_open_trace_fixture.luau")
	app:frames(5)
	-- No rows: nothing drawn to tell of.
	expect(painted(app)).to_be(0)
	app:set_state("chat.messages", rows(3))
	app:frames(5)
	expect(app:tree("#rows")).to_contain("row 3")
	expect(painted(app)).to_be(1)
	-- Frames with nothing new tell nothing.
	app:frames(10)
	expect(painted(app)).to_be(1)
	-- Another chat's rows (the host says only the first after an open).
	app:set_state("chat.messages", {})
	app:frames(5)
	expect(painted(app)).to_be(1)
	app:set_state("chat.messages", rows(2))
	app:frames(5)
	expect(painted(app)).to_be(2)
end)

test("open-chat trace: off, the scripts tell the host nothing", function()
	local app = mount("forge_open_trace_off_fixture.luau")
	app:frames(5)
	app:set_state("chat.messages", rows(3))
	app:frames(10)
	expect(app:tree("#rows")).to_contain("row 3")
	expect(painted(app)).to_be(0)
end)
