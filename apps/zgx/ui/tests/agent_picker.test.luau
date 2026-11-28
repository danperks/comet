-- Forge: the icon and colour picker for a Zeron Agent's tile
-- (ds/agent_picker), on ui/agent_picker_fixture.luau: a row of colours and
-- a grid of icons, "none" first in each; the one chosen is marked; a click
-- says the choice and keeps nothing itself.

local function settle(app: any)
	app:frames(20)
end

local function open(...: string): any
	local app = mount("agent_picker_fixture.luau")
	app:resize(400, 400)
	settle(app)
	for _, command in { ... } do
		app:command(command)
	end
	settle(app)
	return app
end

-- Whether a radio found by `selector` is on.
local function on(app: any, selector: string): boolean
	local tree = app:tree(selector)
	return string.find(tree, " checked", 1, true) ~= nil and string.find(tree, "unchecked", 1, true) == nil
end

-- A node's box, by its id: left, top, width, height.
local function box(app: any, id: string): (number, number, number, number)
	local first = string.match(app:tree(id), "[^\n]+") or ""
	local x, y, w, h = first:match(" (%-?%d+),(%-?%d+) (%d+)x(%d+)")
	return tonumber(x) :: number, tonumber(y) :: number, tonumber(w) :: number, tonumber(h) :: number
end

test("the Agent picker offers no colour and each tint, no icon and each icon, in the host's order", function()
	local app = open()
	expect(app:count("#picker >> .forge-agent-tint")).to_be(4)
	expect(app:count("#picker >> .forge-agent-icon")).to_be(6)
	expect(app:has('role:radiogroup "Colour" >> role:radio "No colour"')).to_be(true)
	expect(app:has('role:radiogroup "Colour" >> role:radio "Green"')).to_be(true)
	expect(app:has('role:radiogroup "Icon" >> role:radio "No icon"')).to_be(true)
	expect(app:has('role:radiogroup "Icon" >> role:radio "Icon rocket"')).to_be(true)
	-- "None" leads each, then the rest as they were given.
	local none_x = box(app, "#picker-tint-none")
	local red_x = box(app, "#picker-tint-red")
	local blue_x = box(app, "#picker-tint-blue")
	expect(none_x < red_x and red_x < blue_x).to_be(true)
	local no_icon_x = box(app, "#picker-icon-none")
	local bot_x = box(app, "#picker-icon-bot")
	local bolt_x = box(app, "#picker-icon-bolt")
	expect(no_icon_x < bot_x and bot_x < bolt_x).to_be(true)
end)

test("the Agent picker starts on none of either, and marks what's chosen", function()
	local app = open()
	expect(on(app, "#picker-tint-none")).to_be(true)
	expect(on(app, "#picker-icon-none")).to_be(true)
	expect(on(app, "#picker-tint-blue")).to_be(false)
	app = open("chosen")
	expect(on(app, "#picker-tint-blue")).to_be(true)
	expect(on(app, "#picker-icon-rocket")).to_be(true)
	expect(on(app, "#picker-tint-none")).to_be(false)
	expect(on(app, "#picker-icon-none")).to_be(false)
end)

test("a click in the Agent picker says the choice; none takes it back", function()
	local app = open()
	app:click("#picker-tint-green")
	app:click("#picker-icon-bug")
	settle(app)
	expect(app:state("tint")).to_be("green")
	expect(app:state("icon")).to_be("bug")
	expect(on(app, "#picker-tint-green")).to_be(true)
	expect(on(app, "#picker-icon-bug")).to_be(true)
	-- One of each at a time.
	app:click("#picker-tint-red")
	app:click("#picker-icon-code")
	settle(app)
	expect(on(app, "#picker-tint-green")).to_be(false)
	expect(on(app, "#picker-icon-bug")).to_be(false)
	expect(app:state("tint")).to_be("red")
	expect(app:state("icon")).to_be("code")
	app:click("#picker-tint-none")
	app:click("#picker-icon-none")
	settle(app)
	expect(app:state("tint")).to_be_nil()
	expect(app:state("icon")).to_be_nil()
end)

test("the Agent picker's grid is as tall as its icons, up to three rows; the rest scroll", function()
	local app = open()
	local _, _, _, few = box(app, "#picker-icons")
	-- Six cells fit one row of 30.
	expect(few).to_be(30)
	app = open("many")
	expect(app:count("#picker >> .forge-agent-icon")).to_be(39)
	local _, _, _, many = box(app, "#picker-icons")
	-- Three cells of 30 and the two gaps of 2 between them.
	expect(many).to_be(94)
end)
