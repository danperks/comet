-- Forge: the pills over the composer's left end, saying what the chat is
-- tied to: its pull request (the GitHub plugin's, plugins-builtin/github
-- composer_pill.luau), the Slack threads it links to, behind one "Links"
-- pill (screens/chat/forge_pills). The Forge patches `composer-pills` and
-- `slack-pills`, ported from the GPUI app (crates/ui composer_pills.rs,
-- where they sat in a row with the todo and queue pills: here those two are
-- the deck's folded pill, ds/composer_dock, centred over the composer, and
-- these float at the same height from its left edge).
--
--   Pills.Row {
--     Pills.Pill { icon = …, text = "PR #42 · Merged", … },
--     Pills.MenuPill { icon = …, text = "Links", count = …, open = …, … },
--   }
--
-- Each the "Scroll to end" pill's glass and height (ds/transcript), a glyph
-- and a few words, firming under the pointer: a link (`Pill`), or a button
-- that opens a list (`MenuPill`: its count and a chevron after its words,
-- as the deck's pill's). The row is out of the layout (the conversation
-- shows under it), takes no pointer between its pills, and keeps to the
-- left of what floats over the composer's middle (`keep`: how wide that
-- is), its links' words cut short for it.

local glass = require("@self/glass")
local control = require("@self/control")
local dock = require("@self/composer_dock")
local Icon = require("@self/icon")
local RollText = require("@self/roll_text")

local M = {}

-- Between two pills ("Scroll to end" and the deck's, side by side): its
-- points, and as a node's `gap` (or the padding one brings after it).
M.GAP = dock.PILL_PAIR_GAP
M.gap = ui.raw(M.GAP, "the gap between the two pills over the composer's middle")
-- A pill's words at their widest: a channel's name, not a sentence.
M.TEXT_MAX = 180

export type PillProps = {
	id: string?,
	class: string?,
	-- Its glyph: a node 14 across (an Icon in its own colour, a mark).
	icon: Node,
	text: string | () -> string,
	-- What it is, said (a screen reader's; `text` when there's none).
	label: (string | () -> string)?,
	-- A string, or a node (ds/tooltip's, a card).
	tooltip: any?,
	on_click: () -> (),
	context_menu: ((e: PointerEvent) -> { Node }?)?,
}

-- A pill's glass, height and touch, added to `p`: a link's and a menu's
-- alike.
local function capsule(p: { [any]: any }): { [any]: any }
	p.h = dock.PILL_H
	p.gap = "$zeron.space.tight"
	p.items = "center"
	p.rounded = ui.raw(dock.PILL_H / 2, "a capsule, as the deck's pill")
	p.cursor = "pointer"
	p.pointer_events = "auto"
	p.color = "$text.primary"
	p.text_size = "$font.size.sm"
	p.weight = "$font.weight.medium"
	p.hover = { bg = "$zeron.menu.solid" }
	p.active = { bg = "$zeron.menu.solid" }
	p.focus = control.ring
	glass.style(p, "menu")
	p.shadow = "$shadow.md"
	return p
end

-- A pill's glyph, in its box.
local function glyph(icon: Node): Node
	return ui.div { w = 14, h = 14, shrink = 0, items = "center", justify = "center", icon }
end

function M.Pill(props: PillProps): Node
	local p = capsule({
		id = props.id,
		class = if props.class then `forge-composer-pill {props.class}` else "forge-composer-pill",
		role = "link",
		label = props.label or props.text,
		px = ui.raw(10, "the Scroll to end pill's inset, a step in: a glyph leads it"),
		-- (Narrow, its words go first: never its glyph.)
		shrink = 1,
		min_w = dock.PILL_H,
		tooltip = props.tooltip,
		tooltip_placement = { side = "top", align = "start", offset = 8 },
		context_menu = props.context_menu,
		on_click = props.on_click,
	})
	p[1] = glyph(props.icon)
	p[2] = ui.text { props.text, shrink = 1, min_w = 0, max_w = M.TEXT_MAX, truncate = true }
	return ui.button(p)
end

export type MenuPillProps = {
	id: string?,
	class: string?,
	-- Its glyph, as a `Pill`'s.
	icon: Node,
	text: string | Message | () -> string,
	-- How many it lists: after its words, quieter (the deck's pill's count).
	count: (() -> string)?,
	-- What it is, said (`text` when there's none).
	label: (string | Message | () -> string)?,
	-- Whether what it opens is open: its chevron points down then.
	open: () -> boolean,
	on_click: () -> (),
}

-- A pill that opens a list over it (a `ui.popover` it anchors, the
-- caller's): its glyph, its words and count, a chevron. Its words are few
-- and whole at any width: it's never cut short for the row.
function M.MenuPill(props: MenuPillProps): Node
	local p = capsule({
		id = props.id,
		class = if props.class then `forge-composer-pill {props.class}` else "forge-composer-pill",
		label = props.label or props.text,
		expanded = props.open,
		pl = ui.raw(10, "the Scroll to end pill's inset, a step in: a glyph leads it"),
		pr = "$space.2",
		shrink = 0,
		on_click = props.on_click,
	})
	table.insert(p, glyph(props.icon))
	table.insert(p, ui.text { props.text, shrink = 0 })
	if props.count then
		table.insert(p, RollText { props.count, shrink = 0, tabular = true, color = "$text.secondary" })
	end
	table.insert(p, ui.div {
		shrink = 0,
		color = "$text.tertiary",
		Icon {
			name = function(): Icon.Name
				return if props.open() then "alt-arrow-down" else "alt-arrow-up"
			end,
			size = 14,
		},
	})
	return ui.button(p)
end

export type RowProps = {
	-- How wide what floats over the composer's middle is (the deck's pill
	-- and "Scroll to end", with the gap between them), nil or 0 with
	-- neither: the row ends short of it.
	keep: (() -> number?)?,
	[number]: Node?,
}

function M.Row(props: RowProps): Node
	-- (The composer's width, as laid out: a ref's size is followed.)
	local span = ui.ref()
	local row: { [any]: any } = {
		class = "forge-composer-pills",
		items = "center",
		min_w = 0,
		max_w = function(): number
			local w = span.width
			if not w or w <= 0 then
				return 4096
			end
			local middle = if props.keep then props.keep() else nil
			if not middle or middle <= 0 then
				return w
			end
			return math.max(0, (w - middle) / 2 - M.GAP)
		end,
		pointer_events = "none",
	}
	for i, child in ipairs(props :: any) do
		row[i] = child
	end
	return ui.row {
		ref = span,
		absolute = true,
		left = 0,
		right = 0,
		top = ui.raw(-(dock.PILL_H + dock.PILL_GAP), "the deck's pill's place: its height and its gap over the composer"),
		h = dock.PILL_H,
		pointer_events = "none",
		ui.row(row),
	}
end

return M
