-- The webhook channels' store (account/webhooks) on its own, its host calls
-- answered by ui/webhooks_stub.luau: what tests/webhooks.test.luau drives.
--
-- A test sets `webhooks_fixture_do` to what to ask of the store
-- ({ op, id?, name?, agent?, on?, text? }) and runs `webhooks_fixture.do`;
-- each answer is a line of `webhooks_fixture_done`: "op:ok" with what came
-- ("create:ok:wh_4", "test:ok:delivered"), or "op:!word" refused. The
-- helpers answer the same way ("masked:ok:…").

local webhooks = require("@account/webhooks")
require("./webhooks_stub")

local ask = ui.state("webhooks_fixture_do", {} :: any)
local done = ui.state("webhooks_fixture_done", {} :: { string })

local function said(op: string, what: string?): (any, string?) -> ()
	return function(value: any, failure: string?)
		if failure then
			done:push(`{op}:!{failure}`)
		else
			done:push(if what then `{op}:ok:{what}` elseif type(value) == "table" and value.id then `{op}:ok:{value.id}` else `{op}:ok`)
		end
	end
end

ui.command {
	id = "webhooks_fixture.do",
	title = "Webhooks: ask the store",
	run = function()
		local a = ask:peek()
		local op = a.op
		if op == "load" then
			webhooks.load()
		elseif op == "create" then
			webhooks.create(a.name, a.agent, said(op))
		elseif op == "rename" then
			webhooks.rename(a.id, a.name, said(op))
		elseif op == "assign" then
			webhooks.assign(a.id, a.agent, said(op))
		elseif op == "set_enabled" then
			webhooks.set_enabled(a.id, a.on, said(op))
		elseif op == "rotate" then
			webhooks.rotate(a.id, said(op))
		elseif op == "delete" then
			webhooks.delete(a.id, said(op))
		elseif op == "test" then
			webhooks.test(a.id, function(sent: webhooks.Sent?, failure: string?)
				said(op, if sent then (if sent.delivered then "delivered" elseif sent.queued then "queued" else "sent") else nil)(sent, failure)
			end)
		elseif op == "forget" then
			webhooks.forget()
		elseif op == "masked" then
			done:push(`masked:ok:{webhooks.masked(a.text)}`)
		elseif op == "curl" then
			done:push(`curl:ok:{webhooks.curl(a.text)}`)
		elseif op == "name_problem" then
			done:push(`name_problem:ok:{webhooks.name_problem(a.text) or "none"}`)
		end
	end,
}

return ui.column {}
