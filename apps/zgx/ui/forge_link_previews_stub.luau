-- Forge: Link previews (account/forge_link_previews,
-- src/forge_link_previews.rs), asked and answered here as the host would
-- with nothing fetched. The chat's fixture requires it
-- (tests/forge_link_previews.test.luau).
--
-- What was asked for a title, in order, is `forge_link_previews_stub_calls`
-- (each address); each chip asked to be drawn, `forge_link_previews_stub_chips`
-- (its words); and what the host was last told of the setting is
-- `forge_link_previews_stub_enabled`.
--   forge_link_previews_stub.on      Link previews turned on
--   forge_link_previews_stub.off     and off
--   forge_link_previews_stub.draft   a draft naming three addresses: one
--                                    whose page has a title, one that can't
--                                    be read, and one in code
-- and a state says what a page answers:
--   forge_link_previews_stub.answers   by address: its chip's words; an
--                                      address not there can't be read
--
-- A chip's picture and an address made short are the host's where there is
-- one that draws (the visual audit's); with none, a plain box as wide as
-- its words, and the address less its scheme.

local links = require("@account/forge_link_previews")
local previews = require("@app/screens/settings/forge_link_previews")
local shared = require("@app/screens/chat/shared")

local M = {}

M.TITLED = "https://example.com/docs/intro"
M.UNREAD = "https://b.dev/x"
M.IN_CODE = "https://in.code/y"

local calls = ui.state("forge_link_previews_stub_calls", {} :: { string })
local chips = ui.state("forge_link_previews_stub_chips", {} :: { string })
local enabled = ui.state("forge_link_previews_stub_enabled", false)
local answers = ui.state("forge_link_previews_stub.answers", {
	[M.TITLED] = "Introduction · Example Docs",
} :: { [string]: string })

local stub = links :: any
local host_call, host_call_sync = stub.call, stub.call_sync

local function plain(look: any): any
	local w = 24 + 7 * utf8.len(look.label)
	local code = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} 20" width="{w}" height="20"><rect x="0" y="1" width="{w}" height="18" rx="5" fill="#8884"/></svg>`
	return { code = code, w = w / 14, h = 20 / 14, descent = 5 / 14 }
end

stub.invoke = function(name: string, arg: any)
	if name == "forge.link.enable" then
		enabled:set(arg == true)
	end
end

stub.call_sync = function(name: string, url: string): any
	local ok, said = pcall(host_call_sync, name, url)
	if ok and type(said) == "string" and said ~= "" then
		return said
	end
	return (string.gsub(string.gsub(url, "^https?://", ""), "^www%.", ""))
end

stub.call = function(name: string, arg: any): any
	local p = {}
	if name == "forge.link.want" then
		calls:push(arg)
		function p.after(_self: any, ok: ((any) -> ())?, _bad: ((any) -> ())?)
			-- (The host's: each address whose title is known, said again
			-- when one arrives.)
			local said = answers:peek()[arg]
			local now = links.titles:peek()
			if said and now[arg] ~= said then
				local next = table.clone(now)
				next[arg] = said
				links.titles:set(next)
			end
			if ok then
				ok(nil)
			end
		end
		return p
	end
	-- `forge.link.chip`.
	chips:push(arg.label)
	function p.after(_self: any, ok: ((any) -> ())?, _bad: ((any) -> ())?)
		local answer = function(drawn: any)
			if ok then
				ok(drawn)
			end
		end
		local asked, call = pcall(host_call, name, arg)
		if asked and call then
			call:after(answer, function()
				answer(plain(arg))
			end)
		else
			answer(plain(arg))
		end
	end
	return p
end

ui.command {
	id = "forge_link_previews_stub.on",
	title = "Forge: Link previews on",
	run = function()
		previews.on:set(true)
	end,
}
ui.command {
	id = "forge_link_previews_stub.off",
	title = "Forge: Link previews off",
	run = function()
		previews.on:set(false)
	end,
}
ui.command {
	id = "forge_link_previews_stub.draft",
	title = "Forge: a draft naming three addresses",
	run = function()
		shared.text:set(`see {M.TITLED} and {M.UNREAD} then \`curl {M.IN_CODE}\` done`)
	end,
}

return M
