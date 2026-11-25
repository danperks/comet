-- New chats typed and left live in the session list (Forge's draft chats,
-- the shipping fork's crates/ui shell/draft_chats.rs and
-- composer/parked_drafts.rs). Leaving the new-chat page with something on
-- it (words, attachments, appshots) parks it as a row among the sessions,
-- where a chat sent at that moment would stand: in the project it was
-- written for, newest first. The row opens the new-chat page with it again,
-- in that project and on that device; its corner discards it. Several can
-- be parked. A blank page parks nothing. Parked drafts outlast the app, as
-- the new chat's own draft does (screens/chat/shared's `chat_new_draft`,
-- which a parked one has left): the shipping fork's didn't, but there a
-- draft left on its page never did either.
--
-- "Left" is: a session or a plugin's page opened from it, or a new chat
-- asked for there (⌘N, a project's or device's "+", the palette), which
-- then starts blank. Settings is a page over the chats: the draft stays
-- where it is under it. What only shows the page as it stands (an appshot
-- landing on it, a project added for it: the route's `carry`) parks nothing.
--
-- A parked draft is the new chat's own (screens/chat/shared's drafts, kept
-- under "") moved under a key of its own there (`forge-draft:<n>`), so what
-- it carries stays whole: its chips, their numbers, the passages quoted in
-- it. What this keeps beside it is where it was written for.
--
--   drafts.is(id)        whether a row's id is a parked draft's
--   drafts.title(text)   a draft's words as its row's title ("" for none)
--   drafts.rows()        the parked drafts, newest first (tracked):
--                        { id, title, at, project?, device? }
--   drafts.park()        the new chat's draft parked, its page blank: its
--                        row's id, nil when it held nothing
--   drafts.open(id)      a parked draft back on the new-chat page (what the
--                        page held parked first); whether `id` was one
--   drafts.discard(id)   a parked draft dropped; whether `id` was one
--   drafts.menu(id)      its row's menu
--
-- It reaches the rest through two of the route's hooks (`forge_row`,
-- `forge_new_chat`: every way a row is opened or a new chat asked for goes
-- through the route) and the sidebar's list (screens/shell/sidebar: its
-- rows, their menu, and its archive, which discards one).

local AttachmentMentions = require("@ds/attachment_mentions")

local M = {}

M.PREFIX = "forge-draft:"
-- The most of a draft's first line a row is given (the row fades what
-- doesn't fit; this only keeps a pasted page out of it).
local TITLE_MAX = 200

function M.is(id: string?): boolean
	return type(id) == "string" and string.sub(id, 1, #M.PREFIX) == M.PREFIX
end

-- A draft's words as its row's title: its first line that says anything,
-- trimmed, its attachments by their names ("Image 1", "notes.md"), not
-- their links. "" when it has no words (it carries something: the row
-- says so).
function M.title(text: string): string
	for line in string.gmatch(AttachmentMentions.prompt(text), "[^\r\n]+") do
		-- (A file mentioned, a link: by its words.)
		local words = string.gsub(line, "%[([^%]]+)%]%([^%)]*%)", "%1")
		local trimmed = string.match(words, "^%s*(.-)%s*$") or ""
		if trimmed ~= "" then
			local n = utf8.len(trimmed)
			if n and n > TITLE_MAX then
				return string.sub(trimmed, 1, utf8.offset(trimmed, TITLE_MAX + 1) - 1)
			end
			return trimmed
		end
	end
	return ""
end

-- Whether a draft holds nothing worth a row: no words but blanks, and
-- nothing carried.
function M.blank(text: string, carried: number): boolean
	return carried == 0 and string.find(text, "%S") == nil
end

-- (No interface: a test reading its rules alone, as screens/shell/keys.)
if ui == nil then
	return M
end

local locale = require("@ds/locale")
local route = require("@app/screens/shell/route")
local boundary = require("@app/screens/shell/boundary")

-- The composer's draft (screens/chat/shared, by the names it keeps them
-- under, as the host reads them: src/plugins/mod.rs): the one out, whose it
-- is ("" a new chat's), and the others put away, by key.
local text = ui.shared("chat.composer.text", "")
local cargo = ui.shared("chat.composer.cargo", {} :: { any })
local quotes = ui.shared("chat.composer.quotes", {} :: { [string]: string })
local chosen = ui.shared("chat.composer.chosen", {} :: { [string]: boolean })
local kept = ui.shared("chat.composer.drafts", {} :: { [string]: any })
local here = ui.shared("chat.composer.here", "")

-- Where each parked draft was written for (the new-chat page's project and
-- device as it was left), when it was parked, and its number: by its key.
type Parked = { project: string?, device: string?, at: number, n: number }
local parked = ui.shared("forge.draft_chats", {} :: { [string]: Parked })
local made = ui.shared("forge.draft_chats.made", 0)

type Draft = { text: string, cargo: { any }, quotes: { [string]: string }, chosen: { [string]: boolean } }
local function whole(d: any): Draft
	return {
		text = if type(d.text) == "string" then d.text else "",
		cargo = if type(d.cargo) == "table" then d.cargo else {},
		quotes = if type(d.quotes) == "table" then d.quotes else {},
		chosen = if type(d.chosen) == "table" then d.chosen else {},
	}
end

-- Kept across launches: each parked draft whole, and where it was written
-- for. (Written as one is parked, opened or discarded, never as one is
-- typed: a parked draft isn't the one out.)
local saved = ui.persist("forge_draft_chats_saved", nil :: any)
-- (The composer's chips made so far, screens/chat/shared: a chip made from
-- here never takes the id of one a parked draft brought back.)
local chips_made = ui.shared("chat.composer.chips_made", 0)
-- A launch (none parked or made this run; a reload of the scripts keeps
-- both): those the last one left.
do
	local was = saved:peek()
	if type(was) == "table" and made:peek() == 0 and next(parked:peek()) == nil then
		ui.batch(function()
			local all = table.clone(kept:peek())
			local places: { [string]: Parked } = {}
			local top, chips = 0, chips_made:peek()
			for _, d in was do
				local n = if type(d) == "table" then tonumber(d.n) else nil
				local draft = if n then whole(d) else nil
				if n and draft and not M.blank(draft.text, #draft.cargo) then
					local id = `{M.PREFIX}{n}`
					all[id] = draft
					places[id] = {
						project = if type(d.project) == "string" then d.project else nil,
						device = if type(d.device) == "string" then d.device else nil,
						at = tonumber(d.at) or os.time(),
						n = n,
					}
					top = math.max(top, n)
					for _, c in draft.cargo do
						local chip = tonumber(string.match(tostring(c.id or ""), "(%d+)$"))
						if chip and chip > chips then
							chips = chip
						end
					end
				end
			end
			kept:set(all)
			parked:set(places)
			made:set(top)
			if chips ~= chips_made:peek() then
				chips_made:set(chips)
			end
		end)
	end
end
ui.effect(function()
	local places = parked:get()
	local all = kept:peek()
	local list: { any } = {}
	for id, place in places do
		if all[id] then
			local draft = whole(all[id])
			table.insert(list, {
				n = place.n,
				at = place.at,
				project = place.project,
				device = place.device,
				text = draft.text,
				cargo = draft.cargo,
				quotes = draft.quotes,
				chosen = draft.chosen,
			})
		end
	end
	table.sort(list, function(a: any, b: any): boolean
		return a.n < b.n
	end)
	if #list > 0 or saved:peek() ~= nil then
		saved:set(if #list > 0 then list else nil)
	end
end)

function M.park(): string?
	-- The new chat's draft: out in the composer, or put away for it (a
	-- session showing).
	local out = here:peek() == ""
	local draft: Draft
	if out then
		draft = { text = text:peek(), cargo = cargo:peek(), quotes = quotes:peek(), chosen = chosen:peek() }
	else
		local put = kept:peek()[""]
		if not put then
			return nil
		end
		draft = whole(put)
	end
	if draft.text == "" and #draft.cargo == 0 then
		return nil
	end
	local key: string? = nil
	ui.batch(function()
		if out then
			text:set("")
			cargo:set({})
			quotes:set({})
			chosen:set({})
		else
			kept:set_key("", nil)
		end
		-- (Blanks alone: the page is cleared, and nothing parked.)
		if not M.blank(draft.text, #draft.cargo) then
			local n = made:peek() + 1
			made:set(n)
			local id = `{M.PREFIX}{n}`
			key = id
			kept:set_key(id, draft)
			-- (Where the new chat's page stands, as its composer says it.)
			parked:set_key(id, { project = route.new_chat_project:peek(), device = route.forge_new_chat_device:peek(), at = os.time(), n = n })
		end
	end)
	return key
end

-- A parked draft, taken out: what it held (nil: none there) and where it
-- was written for.
local function take(id: string): (Draft?, Parked?)
	local place = parked:peek()[id]
	local draft = kept:peek()[id]
	ui.batch(function()
		if place then
			parked:set_key(id, nil)
		end
		if draft then
			kept:set_key(id, nil)
		end
	end)
	return if draft then whole(draft) else nil, place
end

function M.discard(id: string): boolean
	if not M.is(id) then
		return false
	end
	take(id)
	return true
end

function M.open(id: string): boolean
	if not M.is(id) then
		return false
	end
	ui.batch(function()
		-- What the new chat holds now is parked first (wherever the window
		-- is: one a launch brought back too), never written over.
		M.park()
		local draft, place = take(id)
		if not draft or not place then
			-- (Gone already: a row pressed twice.)
			return
		end
		-- The new chat, where this one was written for, as it was picked
		-- there. (Picked here and not by the route's `new_chat`, which would
		-- place a project and device asked for together again: the project's
		-- namesake on the device, never the pick as it was.)
		route.new_chat(place.project, nil, true)
		route.choose_project(place.project)
		route.project_pick:set({ project = place.project })
		route.device_pick:set(if place.device then { device = place.device } else nil)
		-- Onto the new chat's draft, blank now: out in the composer, or put
		-- away for it (a session showing until the route's move is followed).
		if here:peek() == "" then
			text:set(draft.text)
			cargo:set(draft.cargo)
			quotes:set(draft.quotes)
			chosen:set(draft.chosen)
		else
			kept:set_key("", draft)
		end
	end)
	-- (The composer takes the keys, as a new chat asked for does: ⌘N.)
	local shared: any = boundary.load("@app/screens/chat/shared")
	if shared and shared.focus then
		shared.focus:add(1)
	end
	return true
end

export type Row = { id: string, title: string, at: number, project: string?, device: string? }
local rows = ui.computed(function(): { Row }
	local places, all = parked:get(), kept:get()
	local order: { { key: string, place: Parked } } = {}
	for key, place in places do
		if all[key] then
			table.insert(order, { key = key, place = place })
		end
	end
	table.sort(order, function(a: { key: string, place: Parked }, b: { key: string, place: Parked }): boolean
		return a.place.n > b.place.n
	end)
	local out: { Row } = {}
	for _, o in order do
		local title = M.title(whole(all[o.key]).text)
		table.insert(out, {
			id = o.key,
			title = if title ~= "" then title else locale.s("shell.forge_draft_chats.attachments"),
			at = o.place.at,
			project = o.place.project,
			device = o.place.device,
		})
	end
	return out
end)
function M.rows(): { Row }
	return rows:get()
end

function M.menu(id: string): { any }
	return {
		{
			label = locale.s("shell.forge_draft_chats.open"),
			icon = "pen",
			on_select = function()
				M.open(id)
			end,
		},
		{
			label = locale.s("shell.forge_draft_chats.discard"),
			icon = "trash-bin-minimalistic",
			danger = true,
			on_select = function()
				M.discard(id)
			end,
		},
	}
end

-- A row opened (a click, ⌘1–9, the next and previous session, the row an
-- archive lands on) goes through the route; so does a new chat asked for,
-- which starts blank when it's asked for from the new-chat page.
route.forge_row = M.open
route.forge_new_chat = function()
	if route.chat:peek().name == "home" then
		M.park()
	end
end

-- The new-chat page left for a session or a plugin's page: what it held is
-- parked. (As it's left, not whenever a draft is put away for it: one a
-- launch brought back, the window opening on a session, waits on its page
-- as it always did.)
local on_page = route.chat:peek().name == "home"
ui.effect(function()
	local now = route.chat:get().name == "home"
	if on_page and not now then
		M.park()
	end
	on_page = now
end)

return M
