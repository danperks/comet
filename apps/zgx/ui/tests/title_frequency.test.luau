-- Settings → General → Thread naming's "Rename threads": the engine's own
-- setting (crates/engine/src/title_frequency.rs), read with
-- `GetTitleFrequency` and changed with `SetTitleFrequency`; the row says
-- what each choice does, and a refused change goes back as it was. On the
-- shell in ui/shell_fixture.luau.

local PAGE = "#settings-page"
local SELECT = `{PAGE} >> role:button "Rename threads"`

local function shows(app: any, text: string): boolean
	return app:tree(PAGE):find(text, 1, true) ~= nil
end

local function asked(app: any, entry: string): boolean
	for _, c in (app:state("settings_stub_calls") :: any) or {} do
		if c == entry then
			return true
		end
	end
	return false
end

local function open(): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 900)
	app:frames(30)
	app:command("settings_stub.sign_in")
	app:command("shell.settings")
	app:frames(20)
	return app
end

local function pick(app: any, label: string)
	app:click(SELECT)
	app:frames(10)
	app:click(`role:menuitem "{label}"`)
	app:frames(10)
end

test("Rename threads offers new chats only, every turn and every few turns, as the engine has it", function()
	local app = open()
	expect(asked(app, "settings.engine:GetTitleFrequency")).to_be(true)
	expect(app:state("settings_title_frequency")).to_be("newChat")
	expect(shows(app, "A thread keeps the first title it gets.")).to_be(true)
	app:click(SELECT)
	app:frames(10)
	for _, label in { "New chats only", "Every turn", "Every few turns" } do
		expect(app:has(`role:menuitem "{label}"`)).to_be(true)
	end
end)

test("a choice goes to the engine and the row says what it does; a refused one goes back", function()
	local app = open()
	pick(app, "Every turn")
	expect(asked(app, "settings.engine:SetTitleFrequency")).to_be(true)
	expect(app:state("settings_title_frequency")).to_be("everyTurn")
	expect(shows(app, "Titles follow the thread after every reply.")).to_be(true)
	app:command("settings_stub.refuse_next")
	pick(app, "Every few turns")
	expect(app:state("settings_title_frequency")).to_be("everyTurn")
	expect(shows(app, "Titles follow the thread after every reply.")).to_be(true)
end)
