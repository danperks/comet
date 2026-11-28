-- Forge: Cursor's permanent Opus safety downgrade in the model picker, as
-- the GPUI app's `a_locked_chat_shows_and_keeps_opus_4_8` stated it: after
-- the notice lands in a chat's transcript (the host's to find:
-- src/forge_opus_lock.rs) its picker shows Opus 4.8 whatever was picked or
-- its config says, drops a pick of any other model, dims the other rows, and
-- tints its chip under a tooltip saying why. On ui/chat_fixture.luau, the
-- host's word from ui/forge_opus_lock_stub.luau.

local WHY = "Safety filter fallback — this chat is locked to Opus 4.8"

local function settle(app: any)
	app:frames(30)
end

local function open(app: any, id: string)
	app:command(`go_{id}`)
	settle(app)
end

-- The chip's words, as they show (composer_place.test.luau's).
local function chip_text(app: any, name: string): string
	local out = {}
	for line in app:tree(`role:button "{name}"`):gmatch("[^\n]+") do
		if not line:find(" hidden", 1, true) then
			local text = line:match('text "([^"]+)"') or line:match('#[%w%-]+ "([^"]+)"')
			if text then
				table.insert(out, text)
			end
		end
	end
	return table.concat(out, " ")
end

-- A model's row in the open picker, as the tree says it.
local function row(app: any, label: string): string
	for line in app:tree():gmatch("[^\n]+") do
		if line:find(`option "{label}"`, 1, true) then
			return line
		end
	end
	return ""
end

local function configured(app: any, id: string): boolean
	return string.find(app:state("calls") or "", `configure:{id}:`, 1, true) ~= nil
end

test("Opus lock: a locked chat shows Opus 4.8, whatever its config or a pick says", function()
	local app = mount("chat_fixture.luau")
	app:resize(900, 700)
	open(app, "s2")
	expect(chip_text(app, "Model")).to_contain("Sonnet")
	expect(app:has(`"{WHY}"`)).to_be(false)

	app:command("forge_opus_lock_stub.locked")
	settle(app)
	expect(chip_text(app, "Model")).to_contain("Opus 4.8")
	expect(chip_text(app, "Model")).never.to_contain("Sonnet")

	-- A pick left from before the lock (the composer's own, unsent) cannot
	-- put the other model back on the chip.
	app:set_state("chat_model", "sonnet")
	settle(app)
	expect(chip_text(app, "Model")).to_contain("Opus 4.8")
	expect(chip_text(app, "Model")).never.to_contain("Sonnet")
	expect(app:error()).to_be(nil)
end)

test("Opus lock: a pick of another model is dropped, its row out of reach", function()
	local app = mount("chat_fixture.luau")
	app:resize(900, 700)
	open(app, "s2")
	app:command("forge_opus_lock_stub.locked")
	settle(app)
	local held = app:state("chat_model")

	app:click('role:button "Model"')
	settle(app)
	-- Folded on the model it is locked to; opened out, the others are there
	-- (dimmed: ds.Dropdown's `disabled`) and can't be picked.
	app:click(".folded")
	settle(app)
	expect(row(app, "Sonnet")).never.to_be("")
	app:click('role:option ~"Sonnet"')
	settle(app)
	expect(app:state("chat_model")).to_be(held)
	expect(chip_text(app, "Model")).to_contain("Opus 4.8")
	expect(configured(app, "s2")).to_be(false)

	app:key("Escape")
	app:key("Escape")
	settle(app)
	expect(app:error()).to_be(nil)
end)

test("Opus lock: the chip says why, and only while the chat is locked", function()
	local app = mount("chat_fixture.luau")
	app:resize(900, 700)
	open(app, "s2")
	app:hover('role:button "Model" >> "Sonnet"')
	app:wait(`"{WHY}"`, { timeout_ms = 1500 })
	expect(app:has(`"{WHY}"`)).to_be(false)

	app:command("forge_opus_lock_stub.locked")
	settle(app)
	app:hover('role:button "Model" >> "Opus 4.8"')
	app:wait(`"{WHY}"`, { timeout_ms = 3000 })
	expect(app:has(`"{WHY}"`)).to_be(true)
	expect(app:error()).to_be(nil)
end)

test("Opus lock: a chat that isn't locked, and a new chat, pick as ever", function()
	local app = mount("chat_fixture.luau")
	app:resize(900, 700)
	open(app, "s2")
	app:click('role:button "Model"')
	settle(app)
	app:click(".folded")
	settle(app)
	app:click('role:option ~"Opus"')
	settle(app)
	expect(app:state("chat_model")).to_be("opus")
	app:key("Escape")
	settle(app)

	-- The lock is the chat's: a new chat's picker is free.
	app:command("forge_opus_lock_stub.locked")
	settle(app)
	app:command("go_home")
	settle(app)
	app:set_state("chat_model", "sonnet")
	settle(app)
	expect(chip_text(app, "Model")).to_contain("Sonnet")
	expect(app:error()).to_be(nil)
end)
