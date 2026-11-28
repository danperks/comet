-- Forge (`sidebar-rail`): the sidebar's Projects row and its panel. One row
-- at the list's top ("Projects", or the project the list is narrowed to);
-- a click opens a panel in place under it, in the sidebar's flow: each
-- machine with the projects checked out on it, the most recently active
-- first, as icon chips. A chip narrows the list to its project (the
-- sidebar's own filter; the chip again shows them all), a machine's name
-- opens it on the Machines page, and the row's search button opens the
-- searchable project menu, the panel left as it was. The panel stays open
-- until the row is clicked again. The GPUI app's
-- crates/ui/src/shell/projects_flyout.rs; the rules are
-- screens/shell/forge_projects_rail_rules.
--
--   Rail.Drawer { filter, pick, menu }
--     filter()     the project the list is narrowed to (its id), or nil
--     pick(id?)    narrows it to one, or to none
--     menu(trigger)  the caller's searchable menu, hung from `trigger`
--                  (ds.Dropdown's `trigger`)
--   Rail.open      whether the panel is open (a state)

local ds = require("@ds")
local sessions = require("@account/sessions")
local route = require("@app/screens/shell/route")
local rules = require("@app/screens/shell/forge_projects_rail_rules")

local M = {}

M.open = ui.state("forge_projects_rail_open", false)

-- A machine away is drawn at half strength, its chips with it.
local AWAY = 0.5
local DOT = 6
-- The panel's inset, and its rows' height.
local INSET = 3
local ROW = 26

export type Props = {
	filter: () -> string?,
	pick: (id: string?) -> (),
	menu: (trigger: (menu: any) -> Node) -> Node,
}

local function t(key: string, args: { [string]: any }?): string
	return ui.t(key, args):get()
end

local function look_of(id: string): { hue: string?, src: string?, emoji: string? }
	return route.look(id) or { hue = route.hue(id) }
end

-- A project's tile, filling a chip's square.
local function tile(id: string, label: string, size: number): Node
	return ds.Tile {
		label = label,
		hue = function(): string?
			return look_of(id).hue
		end,
		src = function(): string?
			return look_of(id).src
		end,
		emoji = function(): string?
			return look_of(id).emoji
		end,
		project = id,
		size = size,
	}
end

local function chip(c: rules.Chip, online: boolean, pick: (id: string?) -> ()): Node
	return ui.row {
		id = `projects-chip-{c.id}`,
		class = "projects-chip",
		role = "button",
		label = c.label,
		pressed = c.selected,
		focusable = true,
		cursor = "pointer",
		shrink = 0,
		w = rules.CHIP,
		h = rules.CHIP,
		items = "center",
		justify = "center",
		rounded = "$radius.md",
		opacity = if online then 1 else AWAY,
		-- (The project the list is narrowed to: ringed.)
		outline = if c.selected then 1.5 else 0,
		outline_color = "$text.primary",
		outline_offset = 1,
		hover = { opacity = 1 },
		focus = { outline = "$zeron.focus.width", outline_color = "$zeron.focus.ring", outline_offset = 1 },
		tooltip = c.label,
		on_click = function()
			-- (The chip again: every project.)
			pick(if c.selected then nil else c.key)
		end,
		tile(c.key, c.label, rules.CHIP),
	}
end

local function open_machine(id: string)
	local c = route.current:peek()
	if c.name == "machines" and c.device == id then
		route.leave_settings()
	else
		route.machines(id)
	end
end

local function machine(row: rules.Row, capacity: () -> number, pick: (id: string?) -> ()): Node
	local words = row.name
	if row.badge then
		words ..= ` · {t(`forge.machines.this.{row.badge}`)}`
	end
	if not row.online then
		words ..= ` · {t("forge.projects_rail.offline")}`
	end
	return ui.row {
		id = `projects-machine-{row.id}-row`,
		class = "projects-machine-row",
		w_full = true,
		h = ROW,
		items = "center",
		-- Its name: the machine, on the Machines page.
		ui.row {
			id = `projects-machine-{row.id}`,
			class = "projects-machine",
			role = "button",
			label = t("forge.projects_rail.open_machine", { name = row.name }),
			focusable = true,
			cursor = "pointer",
			shrink = 0,
			w = rules.NAME,
			h = ROW,
			px = ui.raw(rules.PAD, "counted in how many chips fit"),
			gap = "$space.2",
			items = "center",
			rounded = "$radius.md",
			opacity = if row.online then 1 else AWAY,
			bg = if row.selected then "$zeron.selected.flat.bg" else "#00000000",
			color = "$text.secondary",
			hover = { bg = "$hover", color = "$text.primary" },
			focus = { outline = "$zeron.focus.width", outline_color = "$zeron.focus.ring", outline_offset = -2 },
			tooltip = words,
			on_click = function()
				open_machine(row.id)
			end,
			ui.div {
				relative = true,
				shrink = 0,
				w = 16,
				h = 16,
				ds.Icon { name = row.icon :: any, size = 16 },
				ui.div {
					absolute = true,
					right = -2,
					bottom = -1,
					w = DOT,
					h = DOT,
					rounded = "$radius.full",
					bg = if row.online then "$success" else "$text.disabled",
				},
			},
			ds.FadeText { row.name, literal = true, grow = 1, min_w = 0, text_size = "$font.size.sm", weight = "$font.weight.medium" },
		},
		-- Its projects, as many as fit, the rest behind a count.
		ui.presence(function(): number
			return capacity()
		end, function(n: number): Node
			local shown, hidden = rules.visible(row.projects, n)
			local chips: { Node } = {}
			for _, c in shown do
				table.insert(chips, chip(c, row.online, pick))
			end
			if hidden > 0 then
				table.insert(
					chips,
					ui.row {
						id = `projects-machine-more-{row.id}`,
						class = "projects-more",
						role = "button",
						label = t("forge.projects_rail.more", { n = hidden, name = row.name }),
						focusable = true,
						cursor = "pointer",
						shrink = 0,
						w = rules.CHIP,
						h = rules.CHIP,
						items = "center",
						justify = "center",
						rounded = "$radius.md",
						text_size = "$font.size.xs",
						color = "$text.tertiary",
						hover = { bg = "$hover", color = "$text.primary" },
						focus = { outline = "$zeron.focus.width", outline_color = "$zeron.focus.ring", outline_offset = -2 },
						tooltip = t("forge.projects_rail.more", { n = hidden, name = row.name }),
						on_click = function()
							open_machine(row.id)
						end,
						ui.text { `+{hidden}`, literal = true, tabular = true },
					}
				)
			end
			return ui.row { grow = 1, min_w = 0, items = "center", gap = ui.raw(rules.GAP, "counted in how many chips fit"), table.unpack(chips) }
		end, { grow = 1, min_w = 0, direction = "row", items = "center" }),
	}
end

function M.Drawer(props: Props): Node
	local rows = ui.computed(function(): { rules.Row }
		local now = sessions.now:get()
		local c = route.current:get()
		return rules.rows(now.devices :: any, now.projects :: any, now.chats :: any, props.filter(), if c.name == "machines" then c.device else nil)
	end)
	local function panel_open(): boolean
		return M.open:get() and #rows:get() > 0
	end
	-- The project the list is narrowed to: the row says its name.
	local function narrowed(): any
		local id = props.filter()
		if not id then
			return nil
		end
		for _, p in sessions.projects:get() do
			if p.id == id then
				return p
			end
		end
		return nil
	end
	local box = ui.ref()
	local function capacity(): number
		return rules.capacity((box.width or 264) - 2 * (INSET + 1))
	end
	return ui.column {
		id = "projects-rail",
		ref = box,
		w_full = true,
		shrink = 0,
		-- (Open, the row and its machines stand in one drawer.)
		rounded = "$radius.lg",
		bg = function(): string
			return if panel_open() then "$zeron.secondary.bg" else "#00000000"
		end,
		ui.row {
			w_full = true,
			items = "center",
			gap = "$zeron.list.gap",
			ui.row {
				id = "projects-rail-row",
				role = "button",
				label = function(): string
					local p = narrowed()
					return if p then p.name else t("forge.projects_rail.projects")
				end,
				expanded = panel_open,
				focusable = true,
				cursor = "pointer",
				grow = 1,
				min_w = 0,
				h = ROW,
				px = "$space.2",
				gap = "$space.2",
				items = "center",
				rounded = "$radius.md",
				bg = function(): string
					return if panel_open() then "#00000000" else "$zeron.secondary.bg"
				end,
				color = "$text.secondary",
				hover = { bg = "$zeron.secondary.hover", color = "$text.primary" },
				active = { bg = "$zeron.secondary.active" },
				focus = { outline = "$zeron.focus.width", outline_color = "$zeron.focus.ring", outline_offset = -2 },
				on_click = function()
					M.open:set(not M.open:peek())
				end,
				ui.presence(function(): string
					local p = narrowed()
					return if p then p.id else ""
				end, function(id: string): Node
					if id == "" then
						return ds.Icon { name = "folder", size = 14 }
					end
					local p = narrowed()
					return tile(id, if p then p.name else "", 14)
				end, { shrink = 0, items = "center" }),
				ds.FadeText {
					function(): string
						local p = narrowed()
						return if p then p.name else t("forge.projects_rail.projects")
					end,
					grow = 1,
					min_w = 0,
					text_size = "$font.size.sm",
					weight = "$font.weight.medium",
					color = "$text.primary",
				},
				ui.div {
					shrink = 0,
					rotate = function(): number
						return if panel_open() then 180 else 0
					end,
					ds.Icon { name = "alt-arrow-down", size = 12 },
				},
			},
			-- The searchable menu, hung from its own button: opening it leaves
			-- the panel as it was.
			props.menu(function(menu: any): Node
				return ds.IconButton {
					id = "projects-rail-search",
					icon = "search",
					size = "sm",
					tone = "quiet",
					label = ui.t("forge.projects_rail.search"),
					on_click = menu.toggle,
				}
			end),
		},
		ui.show(panel_open, function(): Node
			return ui.each(rows, function(row: rules.Row): Node
				return machine(row, capacity, props.pick)
			end, {
				-- (A row is made again for anything of it that changes.)
				key = function(row: rules.Row): string
					local parts = { row.id, row.name, row.icon, tostring(row.online), tostring(row.selected), row.badge or "" }
					for _, c in row.projects do
						table.insert(parts, `{c.id}:{c.key}:{c.label}:{tostring(c.selected)}`)
					end
					return table.concat(parts, "|")
				end,
				id = "projects-flyout",
				w_full = true,
				p = ui.raw(INSET, "counted in how many chips fit"),
				gap = "$zeron.list.gap",
			})
		end),
	}
end

return M
