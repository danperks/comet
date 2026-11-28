-- The computer-use consent sheet (ui/computer_use_consent_fixture.luau):
-- which chat asks and why, plainly what approving allows, and Approve and
-- Deny answering for the request shown and no other (the host knows which:
-- the sheet says only yes or no).

local function open(): any
	local app = mount("computer_use_consent_fixture.luau")
	app:resize(460, 400)
	app:frames(20)
	return app
end

test("computer use consent: it says which chat, why, and what approving allows", function()
	local app = open()
	local tree = app:tree("#computer-use-consent")
	expect(tree).to_contain("Allow this chat to control your Mac?")
	expect(tree).to_contain("Fix the login page")
	expect(tree).to_contain("Check the login page renders after the change.")
	-- (The tree shortens a long line.)
	expect(tree).to_contain("The agent and its subagents will be able to take screenshots")
	expect(app:has("#computer-use-consent-approve")).to_be(true)
	expect(app:has("#computer-use-consent-deny")).to_be(true)
	expect(app:has("#computer-use-consent-error")).to_be(false)
	-- A chat with no title yet still says something.
	app:command("untitled")
	app:frames(20)
	expect(app:tree("#computer-use-consent")).to_contain("Untitled chat")
end)

test("computer use consent: Approve and Deny say only yes or no", function()
	local app = open()
	app:click("#computer-use-consent-approve")
	app:frames(20)
	expect(app:state("calls")).to_be("decide:true")
	expect(app:tree("#computer-use-consent")).to_contain("Nothing is waiting for an answer.")

	app = open()
	app:click("#computer-use-consent-deny")
	app:frames(20)
	expect(app:state("calls")).to_be("decide:false")
end)

test("computer use consent: an answer the engine didn't take says so, and the sheet stays", function()
	local app = open()
	app:command("refuse")
	app:click("#computer-use-consent-approve")
	app:frames(20)
	expect(app:has("#computer-use-consent-error")).to_be(true)
	expect(app:tree("#computer-use-consent")).to_contain("This request is no longer waiting, or this window can't")
	expect(app:has("#computer-use-consent-approve")).to_be(true)
end)
