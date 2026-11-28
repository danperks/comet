-- Forge: the pills over the composer's left end, saying what the chat is
-- tied to: its pull request (the GitHub plugin's, plugins-builtin/github
-- composer_pill.luau), the Slack threads it links to
-- (screens/chat/forge_pills). The Forge patches `composer-pills` and
-- `slack-pills`, ported from the GPUI app (crates/ui composer_pills.rs,
-- where they sat in a row with the todo and queue pills: here those two are
-- the deck's folded pill, ds/composer_dock, centred over the composer, and
-- these float at the same height from its left edge).
--
--   Pills.Row { Pills.Pill { icon = …, text = "PR #42 · Merged", … }, … }
--
-- Each a link: the "Scroll to end" pill's glass and height (ds/transcript),
-- a glyph and a few words, firming under the pointer. The row is out of the
-- layout (the conversation shows under it), takes no pointer between its
-- pills, and keeps to the left of what floats over the composer's middle
-- (`keep`: how wide that is), its pills' words cut short for it.

local glass = require("@self/glass")
local control = require("@self/control")
local dock = require("@self/composer_dock")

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

function M.Pill(props: PillProps): Node
	local p = glass.style({
		id = props.id,
		class = if props.class then `forge-composer-pill {props.class}` else "forge-composer-pill",
		role = "link",
		label = props.label or props.text,
		h = dock.PILL_H,
		px = ui.raw(10, "the Scroll to end pill's inset, a step in: a glyph leads it"),
		gap = "$zeron.space.tight",
		items = "center",
		-- (Narrow, its words go first: never its glyph.)
		shrink = 1,
		min_w = dock.PILL_H,
		rounded = ui.raw(dock.PILL_H / 2, "a capsule, as the deck's pill"),
		cursor = "pointer",
		pointer_events = "auto",
		color = "$text.primary",
		text_size = "$font.size.sm",
		weight = "$font.weight.medium",
		hover = { bg = "$zeron.menu.solid" },
		active = { bg = "$zeron.menu.solid" },
		focus = control.ring,
		tooltip = props.tooltip,
		tooltip_placement = { side = "top", align = "start", offset = 8 },
		context_menu = props.context_menu,
		on_click = props.on_click,
	}, "menu")
	p.shadow = "$shadow.md"
	p[1] = ui.div { w = 14, h = 14, shrink = 0, items = "center", justify = "center", props.icon }
	p[2] = ui.text { props.text, shrink = 1, min_w = 0, max_w = M.TEXT_MAX, truncate = true }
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
