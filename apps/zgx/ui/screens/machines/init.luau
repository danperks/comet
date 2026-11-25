-- Forge (`machines`): the Machines page: the account's desktops, laptops
-- and servers down the left; for the one chosen, who it is, its vitals
-- charted live (screens/machines/vitals), what its sessions and agents are
-- doing, its projects (a click starts a session there) and its sessions;
-- and a tools column bound to it (screens/machines/tools: its screen, its
-- files, a terminal on it). The GPUI app's crates/ui/src/shell/machines.rs.
--
-- It stands where settings do, over the chats (screens/shell/route's
-- `machines` route): the button beside Settings opens it on the machine
-- last shown, and Esc, "Back to chats" and the button again leave it, one
-- step back whichever machines were looked at.
--
-- The machine shown is asked for its vitals every two seconds while the
-- page shows it (account/forge_machines), and not at all once it doesn't.
--
--   Machines.View { inset?, collapsed? }   as screens/shell/settings' View
--   Machines.shown                         the machine's id shown (a
--                                          computed; nil off the page)

local ds = require("@ds")
local sessions = require("@account/sessions")
local machines = require("@account/forge_machines")
local route = require("@app/screens/shell/route")
local rules = require("@app/screens/machines/rules")
local Vitals = require("@app/screens/machines/vitals")
local Tools = require("@app/screens/machines/tools")
local status = require("@ds/status")

local M = {}

-- (As screens/shell/settings: the window's strip over a list that runs its
-- full height.)
local TITLE_H = 38
local BACK = "::back"
-- The page's measure.
local MEASURE = 860

local list = ui.computed(function(): { rules.Device }
	return rules.machines(sessions.devices:get() :: any)
end)

-- The machine the page is on: the route's, or (that one gone, or none
-- named) the first. Nil off the page.
M.shown = ui.computed(function(): string?
	local c = route.current:get()
	if c.name ~= "machines" then
		return nil
	end
	local all = list:get()
	for _, d in all do
		if d.id == c.device then
			return d.id
		end
	end
	return if all[1] then all[1].id else nil
end)

local function device(): rules.Device?
	local id = M.shown:get()
	for _, d in list:get() do
		if d.id == id then
			return d
		end
	end
	return nil
end

-- The machine's oldest project's folder: the volume its work lives on is
-- measured with the rest.
local function work_path(id: string): string?
	local best: sessions.Project? = nil
	for _, p in sessions.projects:peek() do
		if p.device == id and (best == nil or (p.created or 0) < (best.created or 0)) then
			best = p
		end
	end
	return if best then best.path else nil
end

local chats = ui.computed(function(): { rules.Chat }
	local id = M.shown:get()
	return if id then rules.chats_on(sessions.now:get().chats :: any, id) else {}
end)
local projects = ui.computed(function(): { rules.ProjectRow }
	local id = M.shown:get()
	if not id then
		return {}
	end
	return rules.project_rows(rules.projects_on(sessions.projects:get() :: any, id), chats:get())
end)
local recent = ui.computed(function(): { rules.Chat }
	return rules.recent(chats:get())
end)
local counts = ui.computed(function(): rules.Counts
	return rules.count(chats:get())
end)
local mix = ui.computed(function(): { rules.Mix }
	return rules.harness_mix(chats:get())
end)

local function t(key: string, args: { [string]: any }?): string
	return ui.t(key, args):get()
end

-- "macOS · arm64 · v0.2.140 · up 3d 4h", then how it's reached.
local function meta(d: rules.Device, latest: rules.Sample?): string
	local parts: { string } = { rules.platform_name(d.platform) or t("forge.machines.unknown_platform") }
	if latest and latest.arch then
		table.insert(parts, latest.arch)
	end
	local version = d.version or (if latest then latest.version else nil)
	if version then
		table.insert(parts, `v{version}`)
	end
	if latest and latest.uptime and rules.online(d) then
		table.insert(parts, t("forge.machines.up", { time = rules.uptime(latest.uptime) }))
	end
	if not rules.online(d) then
		table.insert(parts, if d.seen then t("forge.machines.last_seen", { ago = ds.Locale.ago(status.since(d.seen)) }) else t("forge.machines.offline"))
	end
	return table.concat(parts, " · ")
end

-- What a session's row shows for what it's doing (a status dot's kind).
local DOT: { [string]: string } = { working = "working", awaiting = "input", errored = "failed", completed = "done" }

local function dot(kind: () -> string?): Node
	return ui.presence(function(): string
		return kind() or ""
	end, function(k: string): Node
		if k == "" then
			return ui.div { w = 9, h = 9, shrink = 0 }
		end
		return ds.StatusDot { kind = k :: any }
	end, { shrink = 0, items = "center" })
end

-- ── the page ───────────────────────────────────────────────────────────────

local function identity(): Node
	local function d(): rules.Device?
		return device()
	end
	local function latest(): rules.Sample?
		local now = d()
		return if now then machines.feed(now.id).latest else nil
	end
	return ui.row {
		id = "machine-identity",
		w_full = true,
		gap = "$space.4",
		items = "start",
		-- Its tile: the platform's glyph, a dot saying whether it's reached.
		ui.div {
			relative = true,
			shrink = 0,
			w = 44,
			h = 44,
			items = "center",
			justify = "center",
			rounded = "$radius.xl",
			bg = "$zeron.secondary.bg",
			color = "$text.secondary",
			ui.presence(function(): string
				local now = d()
				return if now then rules.platform_icon(now.platform) else "monitor"
			end, function(name: string): Node
				return ds.Icon { name = name :: any, size = 22 }
			end),
			ui.div {
				id = "machine-presence",
				absolute = true,
				right = -2,
				bottom = -2,
				w = 10,
				h = 10,
				rounded = "$radius.full",
				border = 2,
				border_color = "$background",
				bg = function(): string
					local now = d()
					return if now and rules.online(now) then "$success" else "$text.disabled"
				end,
			},
		},
		ui.column {
			grow = 1,
			min_w = 0,
			gap = "$space.1",
			ui.row {
				w_full = true,
				gap = "$space.2",
				items = "center",
				ds.FadeText {
					id = "machine-name",
					function(): string
						local now = d()
						return if now then now.name else ""
					end,
					literal = true,
					heading = 1,
					min_w = 0,
					text_size = "$font.size.xl",
					line_height = "$font.line.xl",
					weight = "$font.weight.semibold",
					color = "$text.primary",
				},
				ui.show(
					function(): boolean
						local now = d()
						return now ~= nil and now.here
					end,
					ui.row {
						id = "machine-local-badge",
						shrink = 0,
						ds.Badge {
							function(): string
								local now = d()
								return t(`forge.machines.this.{rules.local_badge(if now then now.platform else "")}`)
							end,
							tone = "neutral",
						},
					}
				),
			},
			ui.text {
				id = "machine-meta",
				function(): string
					local now = d()
					return if now then meta(now, latest()) else ""
				end,
				literal = true,
				text_size = "$font.size.md",
				line_height = "$font.line.md",
				color = "$text.secondary",
				wrap = true,
			},
		},
		ui.column {
			shrink = 0,
			items = "end",
			gap = "$space.2",
			Tools.Thumbnail { device = function(): string?
				return M.shown:get()
			end },
			Tools.Toggle(),
		},
	}
end

-- What its sessions and its agents are doing, and what it is.
local function ops(): Node
	local function line(id: string, name: Message, value: () -> string, kind: string?): Node
		return ui.row {
			id = id,
			w_full = true,
			gap = "$space.2",
			items = "center",
			if kind then ds.StatusDot { kind = kind :: any } else nil,
			ui.text { name, grow = 1, min_w = 0, text_size = "$font.size.md", color = "$text.secondary" },
			ui.text { value, literal = true, tabular = true, text_size = "$font.size.md", weight = "$font.weight.medium", color = "$text.primary" },
		}
	end
	local function count(key: string): () -> string
		return function(): string
			return tostring((counts:get() :: any)[key])
		end
	end
	local function latest(): rules.Sample?
		local id = M.shown:get()
		return if id then machines.feed(id).latest else nil
	end
	local function fact(pick: (s: rules.Sample, d: rules.Device) -> string?): () -> string
		return function(): string
			local d, s = device(), latest()
			local v = if d then pick(s or ({} :: any), d) else nil
			return v or "—"
		end
	end
	local function card(id: string, title: Message, rows: { Node }): Node
		return Vitals.card {
			id = id,
			role = "group",
			label = title,
			grow = 1,
			basis = 220,
			min_w = 220,
			p = "$space.4",
			gap = "$space.2",
			ds.Text { title, style = "label", tone = "tertiary" },
			table.unpack(rows),
		}
	end
	return ui.row {
		id = "machine-ops",
		w_full = true,
		flex_wrap = true,
		gap = "$space.3",
		card("machine-sessions-card", ui.t("forge.machines.sessions.title"), {
			line("machine-count-working", ui.t("forge.machines.sessions.working"), count("working"), "working"),
			line("machine-count-awaiting", ui.t("forge.machines.sessions.awaiting"), count("awaiting"), "input"),
			line("machine-count-errored", ui.t("forge.machines.sessions.errored"), count("errored"), "failed"),
			line("machine-count-completed", ui.t("forge.machines.sessions.completed"), count("completed"), "done"),
			line("machine-count-idle", ui.t("forge.machines.sessions.idle"), count("idle")),
		}),
		card("machine-agents-card", ui.t("forge.machines.agents.title"), {
			ui.show(
				function(): boolean
					return #mix:get() > 0
				end,
				ui.each(mix, function(_row: rules.Mix, _i: number, now: State<rules.Mix>): Node
					return ui.row {
						class = "machine-agent",
						w_full = true,
						gap = "$space.2",
						items = "center",
						ui.text {
							function(): string
								return now:get().name
							end,
							literal = true,
							grow = 1,
							min_w = 0,
							text_size = "$font.size.md",
							color = "$text.secondary",
						},
						ui.text {
							function(): string
								return tostring(now:get().count)
							end,
							literal = true,
							tabular = true,
							text_size = "$font.size.md",
							weight = "$font.weight.medium",
							color = "$text.primary",
						},
					}
				end, {
					key = function(row: rules.Mix): string
						return row.harness
					end,
					w_full = true,
					gap = "$space.2",
				}),
				ui.text { ui.t("forge.machines.agents.none"), text_size = "$font.size.md", color = "$text.tertiary" }
			),
		}),
		card("machine-host-card", ui.t("forge.machines.host.title"), {
			line("machine-host-os", ui.t("forge.machines.host.os"), fact(function(s: rules.Sample, d: rules.Device): string?
				return s.os or rules.platform_name(d.platform)
			end)),
			line("machine-host-arch", ui.t("forge.machines.host.arch"), fact(function(s: rules.Sample): string?
				return s.arch
			end)),
			line("machine-host-cores", ui.t("forge.machines.host.cores"), fact(function(s: rules.Sample): string?
				return if s.cores then tostring(s.cores) else nil
			end)),
			line("machine-host-version", ui.t("forge.machines.host.version"), fact(function(s: rules.Sample, d: rules.Device): string?
				return d.version or s.version
			end)),
			line("machine-host-name", ui.t("forge.machines.host.hostname"), fact(function(s: rules.Sample): string?
				return s.hostname
			end)),
		}),
	}
end

local function section(id: string, title: () -> string, body: Node, trail: Node?): Node
	return ui.column {
		id = id,
		w_full = true,
		gap = "$space.2",
		ui.row {
			w_full = true,
			px = ds.Settings.inset(),
			items = "center",
			gap = "$space.2",
			ds.Text { title, style = "label", tone = "tertiary", grow = 1, heading = 2 },
			trail,
		},
		body,
	}
end

local function quiet_card(id: string, words: Message): Node
	return Vitals.card {
		id = id,
		w_full = true,
		px = "$space.4",
		py = "$space.4",
		ui.text { words, text_size = "$font.size.md", color = "$text.tertiary", wrap = true },
	}
end

-- Its projects: a click starts a session there.
local function project_list(): Node
	return ui.show(
		function(): boolean
			return #projects:get() > 0
		end,
		ds.Settings.Each(projects :: any, function(row: rules.ProjectRow, _i: number, now: State<rules.ProjectRow>): Node
			local function detail(): string
				local p = now:get()
				local parts = { p.path_label }
				if p.git then
					table.insert(parts, "Git")
				end
				table.insert(parts, t("forge.machines.projects.sessions", { n = p.sessions }))
				return table.concat(parts, " · ")
			end
			return ds.Settings.Row {
				label = function(): string
					return now:get().name
				end,
				description = detail,
				truncate = true,
				lead = ds.Tile {
					label = function(): string?
						return now:get().name
					end,
					hue = function(): string?
						local l = route.look(row.id)
						return if l then l.hue else route.hue(row.id)
					end,
					src = function(): string?
						local l = route.look(row.id)
						return if l then l.src else nil
					end,
					emoji = function(): string?
						local l = route.look(row.id)
						return if l then l.emoji else nil
					end,
					project = row.id,
					size = 28,
				},
				badge = dot(function(): string?
					local a = now:get().attention
					return if a then DOT[a] else nil
				end),
				on_click = function()
					local id = M.shown:peek()
					route.new_chat(row.id, id)
				end,
			}
		end, {
			key = function(row: rules.ProjectRow): string
				return row.id
			end,
			wash = true,
		}),
		quiet_card("machine-no-projects", ui.t("forge.machines.projects.none"))
	)
end

-- Its sessions, to jump into: the ones that need you first.
local function session_list(): Node
	local names = ui.computed(function(): { [string]: string }
		local out: { [string]: string } = {}
		for _, p in sessions.projects:get() do
			out[p.id] = p.name
		end
		return out
	end)
	return ui.show(
		function(): boolean
			return #recent:get() > 0
		end,
		ds.Settings.Each(recent :: any, function(row: rules.Chat, _i: number, now: State<rules.Chat>): Node
			return ds.Settings.Row {
				label = function(): string
					local title = now:get().title
					return if title ~= "" then title else t("forge.machines.sessions.untitled")
				end,
				description = function(): string
					local c = now:get()
					local parts: { string } = {}
					local project = c.project and names:get()[c.project]
					if project then
						table.insert(parts, project)
					end
					table.insert(parts, status.ago(status.since(c.updated)))
					return table.concat(parts, " · ")
				end,
				truncate = true,
				lead = ui.row {
					w = 28,
					h = 28,
					shrink = 0,
					items = "center",
					justify = "center",
					dot(function(): string?
						return DOT[rules.bucket(now:get().status)]
					end),
				},
				on_click = function()
					route.open_session(row.id)
				end,
			}
		end, {
			key = function(row: rules.Chat): string
				return row.id
			end,
			wash = true,
		}),
		quiet_card("machine-no-sessions", ui.t("forge.machines.sessions.none"))
	)
end

-- The window chosen for the charts: another one starts the chart over.
local function range_picker(): Node
	local value = {
		get = function(_): string
			return machines.range:get()
		end,
		peek = function(_): string
			return machines.range:peek()
		end,
		set = function(_, v: string)
			machines.set_range(M.shown:peek(), v)
		end,
	}
	local options: { any } = {}
	for _, r in rules.RANGES do
		table.insert(options, { value = r, label = r })
	end
	return ds.Segmented { id = "machine-range", value = value :: any, options = options, label = ui.t("forge.machines.vitals.range") }
end

local function page(): Node
	return ui.column {
		id = "machine-page",
		w_full = true,
		max_w = MEASURE,
		gap = "$space.6",
		identity(),
		ui.show(
			function(): boolean
				local d = device()
				return d ~= nil and not rules.online(d)
			end,
			ui.div {
				id = "machine-offline",
				w_full = true,
				ds.Callout {
					tone = "warning",
					title = function(): string
						local d = device()
						if d and d.seen then
							return t("forge.machines.away_since", { ago = ds.Locale.ago(status.since(d.seen)) })
						end
						return t("forge.machines.away")
					end,
					body = ui.t("forge.machines.away_body"),
				},
			}
		),
		section("machine-vitals-section", function(): string
			return t("forge.machines.vitals.title")
		end, ui.column {
			w_full = true,
			gap = "$space.3",
			Vitals.Grid { device = function(): string?
				return M.shown:get()
			end },
			ops(),
		}, range_picker()),
		section("machine-projects", function(): string
			local n = #projects:get()
			return if n > 0 then t("forge.machines.projects.title_n", { n = n }) else t("forge.machines.projects.title")
		end, project_list()),
		section("machine-sessions", function(): string
			local c = counts:get()
			if c.total == 0 then
				return t("forge.machines.sessions.title")
			elseif c.live > 0 then
				return t("forge.machines.sessions.title_live", { live = c.live, n = c.total })
			end
			return t("forge.machines.sessions.title_n", { n = c.total })
		end, session_list()),
	}
end

-- Nothing to show a page of: no machine on the account yet.
local function nothing(): Node
	return ds.EmptyState {
		icon = "monitor",
		fill = true,
		title = ui.t("forge.machines.none.title") :: any,
		body = ui.t("forge.machines.none.body") :: any,
	}
end

function M.View(props: { inset: boolean?, collapsed: State<boolean>? }?): Node
	local inset = props ~= nil and props.inset == true
	local collapsed = if props then props.collapsed else nil

	-- While the page shows a machine, it's asked every two seconds; nothing
	-- is, once it doesn't, or while the machine is offline. (A machine not
	-- heard from yet is asked at once; one already charted, as a reload
	-- finds it, at the next beat.)
	local reachable = ui.computed(function(): boolean
		local d = device()
		return d ~= nil and rules.online(d)
	end)
	ui.effect(function()
		local id = M.shown:get()
		if not id or sessions.state:get() ~= "ready" then
			return
		end
		if not reachable:get() then
			machines.away(id)
			return
		end
		local function ask()
			machines.poll(id, work_path(id))
		end
		if machines.peek(id).status == "waiting" then
			ask()
		end
		ui.every(machines.POLL_MS, ask)
	end)
	Tools.Hold(function(): string?
		return M.shown:get()
	end)

	local function card(p: { [any]: any }): Node
		p.rounded = if inset then "$zeron.inset.radius" else nil
		p.bg = if inset then "$zeron.inset.bg" else nil
		p.overflow = if inset then "hidden" else nil
		return ui.column(p)
	end
	return ui.row {
		id = "machines",
		w_full = true,
		h_full = true,
		min_h = 0,
		gap = if inset then ui.raw(4, "the window's gap between cards") else nil,
		pl = if inset then ui.raw(1, "as far in as the sidebar") else nil,
		-- The machines.
		ui.div {
			id = "machines-list",
			h_full = true,
			shrink = 0,
			relative = true,
			rounded = if inset then "$zeron.inset.radius" else nil,
			bg = if inset then "$zeron.inset.bg" else nil,
			overflow = if inset then "hidden" else nil,
			hidden = if inset and collapsed
				then function(): boolean
					return collapsed:get() == true
				end
				else nil,
			ds.Settings.Nav {
				card = inset,
				label = ui.t("forge.machines.title"),
				value = M.shown :: any,
				on_choose = function(id: string)
					if id == BACK then
						route.leave_settings()
					else
						route.machines(id)
					end
				end,
				width = require("@app/screens/shell/sidebar").width,
				min_w = require("@app/screens/shell/fit").SIDEBAR_MIN,
				max_w = require("@app/screens/shell/fit").SIDEBAR_MAX,
				top = if inset then nil else TITLE_H,
				lead = { { value = BACK, label = ui.t("settings.shell.back") :: any, icon = "arrow-left" } },
				items = function(): { any }
					local out: { any } = { { heading = t("forge.machines.title") } }
					for _, d in list:get() do
						local note: string? = nil
						if d.here then
							note = t(`forge.machines.this.{rules.local_badge(d.platform)}`)
						elseif not rules.online(d) then
							note = t("forge.machines.offline")
						end
						table.insert(out, { value = d.id, key = `{d.id}|{d.name}|{d.platform}|{note or ""}`, label = d.name, icon = rules.platform_icon(d.platform), class = "machine-row", note = note })
					end
					return out
				end,
				account = (function(): Node?
					local sidebar: any = require("@app/screens/shell/sidebar")
					if not sidebar.account then
						return nil
					end
					return ds.AccountRow {
						name = function(): string
							return sidebar.user().name
						end,
						id = function(): string?
							return sidebar.user().id
						end,
						avatar = function(): string?
							return (sidebar.user() :: any).avatar
						end,
						on_user = sidebar.account.on_user,
						user_open = sidebar.account.user_open,
						on_settings = sidebar.account.on_settings,
						settings_open = sidebar.account.settings_open,
					}
				end)(),
			},
			if inset then nil else ui.div { id = "machines-list-drag", absolute = true, left = 0, right = 0, top = 0, h = TITLE_H, window_drag = true },
		},
		-- The machine chosen.
		card {
			id = "machines-page",
			grow = 1,
			min_w = 0,
			h_full = true,
			border = if inset then 1 else nil,
			border_color = if inset then "$zeron.inset.edge" else nil,
			if inset then nil else ui.div { id = "machines-drag", h = TITLE_H, w_full = true, shrink = 0, window_drag = true },
			ui.show(
				function(): boolean
					return M.shown:get() ~= nil
				end,
				ui.scroll {
					id = "machine-page-scroll",
					w_full = true,
					grow = 1,
					min_h = 0,
					fade = { 16, 16 },
					fade_overflow = true,
					ui.column {
						w_full = true,
						px = "$space.6",
						pt = "$space.4",
						pb = "$space.8",
						items = "center",
						page(),
					},
				},
				nothing()
			),
		},
		-- Its tools.
		ui.show(
			function(): boolean
				return Tools.open:get() and M.shown:get() ~= nil
			end,
			card {
				id = "machines-tools",
				w = Tools.WIDTH,
				shrink = 0,
				h_full = true,
				border = 1,
				border_color = if inset then "$zeron.inset.edge" else "$border.subtle",
				border_sides = if inset then nil else { 0, 0, 0, 1 },
				pt = if inset then nil else ui.raw(TITLE_H, "the window's strip"),
				Tools.Column { device = function(): string?
					return M.shown:get()
				end },
			}
		),
	}
end

return M
