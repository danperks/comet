-- Forge (link-previews): what a bare address in the draft shows as while
-- Link previews is on (screens/settings/forge_link_previews, the chips in
-- ds/forge_link_chips). The host fetches a page's title, keeps it and draws
-- the chip (src/forge_link_previews.rs: no cookies, four seconds, three
-- redirects, 256 KiB, nothing private or on this machine; a Slack permalink
-- is the engine's to read). Its calls go through `M.call`, `M.call_sync`
-- and `M.invoke`, so a fixture can answer as the host would
-- (ui/forge_link_previews_stub.luau).
--
--   links.enable(on)     the setting, said to the host: nothing is fetched
--                        while it's off
--   links.label(url)     a chip's words: the page's title once it's known,
--                        until then (and when it can't be read) the
--                        address made short. Reading it asks the host for
--                        the title, once
--   links.picture(url)   the chip drawn in the theme now (`{ code, w, h,
--                        descent }`, sizes in EM of the draft's text), nil
--                        until the host has drawn it
--
-- All followed where they're read.

local M = {}

export type Picture = { code: string, w: number, h: number, descent: number }

function M.call(name: string, arg: any?): any
	return ui.call(name, arg)
end
function M.call_sync(name: string, arg: any?): any
	return ui.call_sync(name, arg)
end
function M.invoke(name: string, arg: any?)
	ui.invoke(name, arg)
end

-- Each address whose title is known, and its chip's words.
M.titles = ui.shared("forge.link.titles", {} :: { [string]: string })

local MOST = 512
local on = false
-- The addresses asked about since it was last turned on.
local asked: { [string]: boolean } = {}
local asked_n = 0
-- An address made short, as the host makes it.
local short: { [string]: string } = {}
local short_n = 0
-- The chips drawn, by what was asked for (`false`: asked, not yet drawn),
-- and a count that moves as one arrives.
local drawn: { [string]: Picture | boolean } = {}
local drawn_n = 0
local arrived = ui.state("forge_link_pictures", 0)

local function nothing() end

function M.enable(now: boolean)
	if now ~= on then
		on = now
		-- (What was refused while off is asked again.)
		asked, asked_n = {}, 0
	end
	-- (No host to tell, a test's bare one.)
	pcall(M.invoke, "forge.link.enable", now)
end

local function want(url: string)
	if not on or asked[url] then
		return
	end
	if asked_n >= MOST then
		asked, asked_n = {}, 0
	end
	asked[url] = true
	asked_n += 1
	-- (Asked here and now: a timer made where a label is read, an effect,
	-- goes when that runs again. No host to ask, a test's bare one:
	-- nothing known.)
	local ok, call = pcall(M.call, "forge.link.want", url)
	if ok and call then
		call:after(nothing, nothing)
	end
end

local function compact(url: string): string
	local kept = short[url]
	if kept then
		return kept
	end
	local ok, said = pcall(M.call_sync, "forge.link.compact", url)
	local label = if ok and type(said) == "string" and said ~= "" then said else url
	if short_n >= MOST then
		short, short_n = {}, 0
	end
	short[url] = label
	short_n += 1
	return label
end

function M.label(url: string): string
	want(url)
	local title = M.titles:get()[url]
	return if type(title) == "string" and title ~= "" then title else compact(url)
end

local function color(token: string, fallback: string): string
	local v = ui.theme.get(token)
	return if type(v) == "string" then v else fallback
end

function M.picture(url: string): Picture?
	local label = M.label(url)
	ui.theme.current:get()
	local size = ui.theme.get("zeron.composer.text")
	local font = ui.theme.get("font.sans")
	local look = {
		label = label,
		size = if type(size) == "number" then size else 14,
		ink = color("text.primary", "#ededefff"),
		wash = color("zeron.chip.bg", "#ffffff17"),
		glyph = color("zeron.chip.glyph", "#a0a0a8ff"),
		font = if type(font) == "string" then font else "",
	}
	local key = `{look.label}\0{look.size}\0{look.ink}\0{look.wash}\0{look.glyph}\0{look.font}`
	arrived:get()
	local kept = drawn[key]
	if kept == nil then
		if drawn_n >= MOST then
			drawn, drawn_n = {}, 0
		end
		drawn[key] = false
		drawn_n += 1
		local ok, call = pcall(M.call, "forge.link.chip", look)
		if ok and call then
			call:after(function(said: any)
				if type(said) == "table" and type(said.code) == "string" and type(said.w) == "number" then
					drawn[key] = { code = said.code, w = said.w, h = said.h, descent = said.descent }
					arrived:set(arrived:peek() + 1)
				end
			end, nothing)
		end
		kept = drawn[key]
	end
	return if type(kept) == "table" then kept else nil
end

return M
