-- Forge (sidebar fold): a place taller than the list shows, folding with
-- sessions in a state far down it. While it folds, its rows past what
-- shows stand in as one row (ds/sidebar's `finish`); a session in a state
-- stays listed (`keep_active`) and so parts them, and each stretch needs a
-- row of its own. They once shared a key, and the list stopped on the
-- fold's first frame ("duplicate virtual list child key"), every click
-- after it failing the same way. On the shell in ui/shell_fixture.luau,
-- its sessions from ui/forge_sidebar_stub.luau (`tall`): a Last updated
-- bucket, which shows every session it holds, and a project's group with
-- its "Show N more" open.

local SIDE = "#shell-sidebar"
local KEY = "screens/shell/sidebar.luau::"
local ORGANIZE = `{KEY}shell_sidebar_organize`
local KEEP = `{KEY}shell_sidebar_keep_active`

local function settle(app: any)
	app:frames(40)
end

local function open(organize: { string }): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 900)
	settle(app)
	app:command("forge_sidebar_stub.days")
	app:command("forge_sidebar_stub.tall")
	app:set_state(KEEP, true)
	app:set_state(ORGANIZE, organize)
	settle(app)
	return app
end

-- The sidebar's rows, top to bottom: each button's label.
local function rows(app: any): { string }
	local found: { { y: number, label: string } } = {}
	for line in app:tree(SIDE):gmatch("[^\n]+") do
		local label = line:match(' button "([^"]*)"')
		local y = line:match(" %-?%d+,(%-?%d+) ")
		if label and y and not line:find(" hidden", 1, true) then
			table.insert(found, { y = tonumber(y) :: number, label = label })
		end
	end
	table.sort(found, function(a, b): boolean
		return a.y < b.y
	end)
	local out: { string } = {}
	for _, f in found do
		table.insert(out, f.label)
	end
	return out
end
-- Those of `names` among the rows, in the order they stand.
local function standing(app: any, names: { string }): string
	local out: { string } = {}
	for _, label in rows(app) do
		if table.find(names, label) then
			table.insert(out, label)
		end
	end
	return table.concat(out, ",")
end

-- `header` pressed, then the fold's frames one at a time: the list laid
-- out on each (a row there to be read), through the fold and past it.
local function fold(app: any, header: string)
	app:click(`{SIDE} >> role:button "{header}"`)
	for i = 1, 45 do
		app:frames(1)
		expect(`frame {i}: {table.find(rows(app), header) ~= nil}`).to_be(`frame {i}: true`)
	end
end

-- Among them: the place's first sessions, those asking far down it (past
-- what the list shows), and those at rest around them.
local SOME = { "Fix the build", "Tall 1", "Tall 2", "Tall 39", "Tall 40", "Tall 41", "Tall 50", "Tall 51", "Tall 60" }

test("Forge sidebar fold: a tall Last updated bucket folds and opens, the sessions asking far down it kept", function()
	local app = open({ "updated" })
	-- Open: its first sessions; those asking are past what shows.
	expect(standing(app, { "Today", "Fix the build", "Tall 1", "Tall 2" })).to_be("Today,Fix the build,Tall 1,Tall 2")
	expect(table.find(rows(app), "Tall 40")).to_be(nil)
	-- Folded: those in a state alone, under its header.
	fold(app, "Today")
	expect(standing(app, SOME)).to_be("Fix the build,Tall 40,Tall 50")
	-- And open again, then folded once more: the list still answers.
	fold(app, "Today")
	expect(standing(app, { "Today", "Fix the build", "Tall 1", "Tall 2" })).to_be("Today,Fix the build,Tall 1,Tall 2")
	expect(table.find(rows(app), "Tall 40")).to_be(nil)
	fold(app, "Today")
	expect(standing(app, SOME)).to_be("Fix the build,Tall 40,Tall 50")
end)

test("Forge sidebar fold: a tall project folds and opens with its Show more open, the sessions asking far down it kept", function()
	local app = open({ "project" })
	-- Its first five, and those in a state past them; then all of them.
	expect(standing(app, SOME)).to_be("Fix the build,Tall 1,Tall 2,Tall 40,Tall 50")
	local pager: string? = nil
	for _, label in rows(app) do
		if label:match("^Show %d+ more$") then
			pager = label
			break
		end
	end
	expect(pager).never.to_be_nil()
	app:click(`{SIDE} >> role:button "{pager}"`)
	settle(app)
	expect(table.find(rows(app), "Tall 40")).to_be(nil)
	fold(app, "Atlas")
	expect(standing(app, SOME)).to_be("Fix the build,Tall 40,Tall 50")
	fold(app, "Atlas")
	expect(standing(app, { "Atlas", "Fix the build", "Tall 1", "Tall 2" })).to_be("Atlas,Fix the build,Tall 1,Tall 2")
	expect(table.find(rows(app), "Tall 40")).to_be(nil)
	fold(app, "Atlas")
	expect(standing(app, SOME)).to_be("Fix the build,Tall 40,Tall 50")
end)
