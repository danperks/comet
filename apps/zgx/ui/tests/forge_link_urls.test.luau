-- Forge (link-previews): which parts of a draft are addresses that show as
-- chips, and the editor's atoms for them (ds/forge_link_urls), as the GPUI
-- app's composer/link_chips.rs stated them (its five tests, by name), and
-- what keeps a chip's two atoms one thing to the keys.

local Urls = require("@ds/forge_link_urls")

local function urls(raw: string, a: number?, b: number?): { string }
	local out = {}
	for _, span in Urls.spans(raw, a, b) do
		table.insert(out, string.sub(raw, span.from + 1, span.to))
	end
	return out
end

test("Link previews: finds bare urls and trims prose punctuation", function()
	expect(urls("see https://example.com/a, and (https://x.dev/b).")).to_equal({ "https://example.com/a", "https://x.dev/b" })
	expect(urls("https://en.wikipedia.org/wiki/Rust_(language) ok")).to_equal({ "https://en.wikipedia.org/wiki/Rust_(language)" })
	expect(urls("xhttps://glued.example not a url")).to_equal({})
	expect(urls("https:// nothing")).to_equal({})
	-- (A scheme after a letter of any script is glued too; a no-break
	-- space ends an address as a space does.)
	expect(urls("éhttps://glued.example")).to_equal({})
	expect(urls("https://a.dev/x\u{00A0}next")).to_equal({ "https://a.dev/x" })
end)

test("Link previews: skips code and markdown link syntax", function()
	expect(urls("run `curl https://example.com` now")).to_equal({})
	expect(urls("[site](https://example.com) and <https://a.dev>")).to_equal({})
	expect(urls("```\nhttps://in.fence\n```\n")).to_equal({})
	expect(urls("```\ncode\n```\nhttps://after.fence")).to_equal({ "https://after.fence" })
end)

test("Link previews: the line being edited waits for a finished url", function()
	local raw = "https://done.dev\nhttps://typing.dev"
	expect(urls(raw, #raw, #raw)).to_equal({ "https://done.dev" })
	expect(urls(raw .. " ", #raw + 1, #raw + 1)).to_equal({ "https://done.dev", "https://typing.dev" })
	expect(#urls(raw)).to_be(2)
	-- (Windows' line ends: the address stops before one.)
	expect(urls("https://a.dev\r\nnext")).to_equal({ "https://a.dev" })
end)

test("Link previews: chips carry the url and skip taken ranges", function()
	local raw = "see https://example.com/docs/intro now and https://b.dev/x ok"
	local taken = Urls.chips(raw)
	expect(#taken).to_be(2)
	expect(taken[1].url).to_be("https://example.com/docs/intro")
	expect(string.sub(raw, taken[1].from + 1, taken[1].to)).to_be(taken[1].url)
	local rest = Urls.chips(raw, nil, nil, { taken[1] })
	expect(#rest).to_be(1)
	expect(rest[1].url).to_be("https://b.dev/x")
end)

local PICTURE = { code = "<svg/>", w = 6, h = 1.4, descent = 0.4 }
local function drawn(_url: string): any
	return PICTURE
end

test("Link previews: a chip is two atoms, in characters: its picture over the address's first, nothing over the rest", function()
	-- (Two characters of three bytes before the address.)
	local raw = "日本 https://b.dev/x ok"
	local chips = Urls.chips(raw)
	local atoms, shown = Urls.atoms(raw, chips, drawn)
	expect(#atoms).to_be(2)
	expect(#shown).to_be(1)
	local head, tail = atoms[1], atoms[2]
	expect({ head.id, head.from, head.to }).to_equal({ "1:h", 3, 4 })
	expect({ tail.id, tail.from, tail.to }).to_equal({ "1:t", 4, 18 })
	expect(head.data.url).to_be("https://b.dev/x")
	expect(head.style.svg.code).to_be("<svg/>")
	expect(head.style.svg.width).to_be(6)
	-- (Next to none: a width of none reads as its line's end to a click.)
	expect(tail.style.svg.width > 0 and tail.style.svg.width < 0.05).to_be(true)
	expect(Urls.same(atoms, (Urls.atoms(raw, chips, drawn)))).to_be(true)
end)

test("Link previews: an address whose chip isn't drawn yet stays the address it is", function()
	local raw = "see https://a.dev/1 and https://b.dev/2 ok"
	local atoms, shown = Urls.atoms(raw, Urls.chips(raw), function(url: string): any
		return if url == "https://b.dev/2" then PICTURE else nil
	end)
	expect(#atoms).to_be(2)
	expect(atoms[1].id).to_be("2:h")
	expect(atoms[1].from).to_be(24)
	expect(shown[1].url).to_be("https://b.dev/2")
	-- A picture arriving, or another one: not the same atoms.
	local all = Urls.atoms(raw, Urls.chips(raw), drawn)
	expect(Urls.same(atoms, all)).to_be(false)
	expect(Urls.same({}, nil)).to_be(true)
end)

test("Link previews: a key that takes half a chip takes the other half too; an undo or a set takes nothing", function()
	local raw = "see https://b.dev/x ok"
	local atoms = Urls.atoms(raw, Urls.chips(raw), drawn)
	local head, tail = atoms[1], atoms[2]
	-- Backspace after the chip: its tail went, its head is left.
	expect(Urls.orphans({ reason = "edit", atoms = { head }, added = {}, removed = { tail } })).to_equal({ { from = 4, to = 5, text = "h" } })
	-- Delete before it: its head went.
	expect(Urls.orphans({ reason = "edit", atoms = { tail }, added = {}, removed = { head } })).to_equal({ { from = 5, to = 19, text = "ttps://b.dev/x" } })
	-- Both went (a selection over it): nothing left to take.
	expect(Urls.orphans({ reason = "edit", atoms = {}, added = {}, removed = { head, tail } })).to_equal({})
	expect(Urls.orphans({ reason = "undo", atoms = { head }, added = {}, removed = { tail } })).to_equal({})
	expect(Urls.orphans({ reason = "set", atoms = { head }, added = {}, removed = { tail } })).to_equal({})
end)

test("Link previews: a caret never rests between a chip's halves: it goes on the way it was going", function()
	local raw = "see https://b.dev/x ok"
	local chips = Urls.chips(raw)
	-- → from before it: after it. ← from after it: before it.
	expect(Urls.settle(chips, 4, 5)).to_be(19)
	expect(Urls.settle(chips, 19, 5)).to_be(4)
	expect(Urls.settle(chips, nil, 5)).to_be(19)
	-- Anywhere else it stays.
	expect(Urls.settle(chips, 3, 4)).to_be_nil()
	expect(Urls.settle(chips, 20, 19)).to_be_nil()
	expect(Urls.settle(chips, 0, 21)).to_be_nil()
end)
