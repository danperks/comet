-- Forge (`machines`): a machine's vitals on the Machines page: CPU, memory,
-- storage, network, load and uptime, each a card with its reading now and
-- (but uptime) its chart over the window chosen (ds/chart). The GPUI app's
-- crates/ui/src/shell/host_charts.rs and machines.rs `render_metric_grid`.
--
-- The numbers are the machine's own (account/forge_machines): a probe that
-- didn't answer has no reading and a gap in its chart, never a zero, and a
-- machine with nothing to say says why in the cards' place.
--
--   Vitals.Grid { device = fn }   `device()`: the machine's id (nil: none)

local ds = require("@ds")
local Chart = require("@ds/chart")
local machines = require("@account/forge_machines")
local rules = require("@app/screens/machines/rules")

local M = {}

-- A chart's height, under its card's reading.
local CHART_H = 96
-- A card's least width: two a row at the page's measure, one in a narrow one.
local CARD_MIN = 240

-- A card, as the page's others are (ds.Settings' groups).
function M.card(props: { [any]: any }): Node
	props.rounded = "$radius.xl"
	props.bg = ds.material.pick("$zeron.settings.tint", "$zeron.settings.card")
	props.border = 1
	props.border_color = "$zeron.settings.edge"
	return ui.column(props)
end

local function clock(ms: number, seconds: boolean): string
	return os.date(if seconds then "%H:%M:%S" else "%H:%M", math.floor(ms / 1000)) :: string
end

local function labels(times: { number }, range: string): { string }
	local out: { string } = table.create(#times)
	for i, t in times do
		out[i] = clock(t, range == "5m")
	end
	return out
end

type Shown = { series: { rules.Series }, feed: rules.Feed }

-- A chart of the feed: `picks`, what it draws of each point, by name.
local function charted(feed: () -> rules.Feed, picks: { string }): () -> Shown
	local made = ui.computed(function(): Shown
		local f = feed()
		local out: { rules.Series } = {}
		for i, name in picks do
			out[i] = rules.series(f, rules.PICK[name])
		end
		return { series = out, feed = f }
	end)
	return function(): Shown
		return made:get()
	end
end

-- Whether there's a line to draw: two places at least.
local function drawable(shown: () -> Shown): () -> boolean
	return function(): boolean
		for _, s in shown().series do
			if s.drawn >= 2 then
				return true
			end
		end
		return false
	end
end

-- A share's chart: 0 to 100%.
local function share_data(shown: () -> Shown, name: () -> string): () -> any
	return function(): any
		local now = shown()
		local s = now.series[1]
		local values: { number | false } = table.create(#s.values)
		for i, v in s.values do
			values[i] = if v then math.clamp(v * 100, 0, 100) else false
		end
		return {
			type = "area",
			x = labels(s.times, now.feed.range),
			series = { { name = name(), color = "accent", values = values } },
			yaxis = { lo = 0, hi = 100, ticks = { 0, 50, 100 }, labels = { "0%", "50%", "100%" } },
			fmt = { unit = "%", decimals = 0 },
		}
	end
end

local function scaled(values: { number | false }, scale: number): { number | false }
	local out: { number | false } = table.create(#values)
	for i, v in values do
		out[i] = if v then v / scale else false
	end
	return out
end

local function tick(v: number): string
	return if v == math.floor(v) then tostring(math.floor(v)) else string.format("%.1f", v)
end

-- What a card shows where its chart would be, with no line to draw yet.
local function note(feed: () -> rules.Feed): string
	local status = feed().status
	if status == "unsupported" then
		return ui.t("forge.machines.vitals.unsupported"):get()
	elseif status == "unreachable" then
		return ui.t("forge.machines.vitals.unreachable"):get()
	elseif status == "waiting" then
		return ui.t("forge.machines.vitals.sampling"):get()
	end
	return ui.t("forge.machines.vitals.more_samples"):get()
end

type Panel = {
	id: string,
	title: Message,
	-- Its reading now ("" with none), and the line under it.
	value: () -> string,
	detail: (() -> string)?,
	-- Its chart: what it draws of the feed, and the chart's data of that.
	picks: { string }?,
	data: ((shown: () -> Shown) -> () -> any)?,
}

local function panel(p: Panel, feed: () -> rules.Feed): Node
	local body: Node? = nil
	if p.picks and p.data then
		local shown = charted(feed, p.picks)
		body = ui.show(
			drawable(shown),
			ui.div { class = "machine-vital-chart", w_full = true, Chart { data = p.data(shown), height = CHART_H, label = p.title :: any } },
			ui.column {
				class = "machine-vital-note",
				w_full = true,
				h = CHART_H,
				items = "center",
				justify = "center",
				ui.text {
					function(): string
						return note(feed)
					end,
					text_size = "$font.size.sm",
					color = "$text.tertiary",
					align = "center",
					wrap = true,
				},
			}
		)
	end
	return M.card {
		id = `machine-vital-{p.id}`,
		class = "machine-vital",
		role = "group",
		label = p.title,
		grow = 1,
		basis = CARD_MIN,
		min_w = CARD_MIN,
		p = "$space.4",
		gap = "$space.2",
		ui.row {
			w_full = true,
			items = "baseline",
			gap = "$space.2",
			ds.Text { p.title, style = "label", tone = "tertiary", grow = 1 },
			ui.text {
				class = "machine-vital-value",
				function(): string
					local v = p.value()
					return if v == "" then "—" else v
				end,
				literal = true,
				tabular = true,
				text_size = "$font.size.lg",
				weight = "$font.weight.semibold",
				color = function(): string
					return if p.value() == "" then "$text.tertiary" else "$text.primary"
				end,
			},
		},
		if p.detail
			then ui.text {
				class = "machine-vital-detail",
				p.detail,
				literal = true,
				tabular = true,
				text_size = "$font.size.sm",
				line_height = "$font.line.sm",
				color = "$text.tertiary",
				-- (A line kept, so a reading arriving moves nothing.)
				min_h = "$font.line.sm",
			}
			else nil,
		body,
	}
end

M.Grid = ui.component(function(props: { device: () -> string? }): Node
	local function feed(): rules.Feed
		local id = props.device()
		return if id then machines.feed(id) else rules.feed(machines.range:get())
	end
	local function latest(): rules.Sample?
		return feed().latest
	end
	local function share(used: number?, total: number?): string
		local r = rules.ratio(used, total)
		return if r then rules.percent(r) else ""
	end
	local function of(used: number?, total: number?): string
		if used and total and total > 0 then
			return ui.t("forge.machines.vitals.of", { used = rules.bytes(used), total = rules.bytes(total) }):get()
		end
		return ""
	end

	local panels: { Panel } = {
		{
			id = "cpu",
			title = ui.t("forge.machines.vitals.cpu"),
			value = function(): string
				local s = latest()
				return if s and s.cpu then rules.percent(s.cpu) else ""
			end,
			detail = function(): string
				local s = latest()
				if not s then
					return ""
				end
				local parts: { string } = {}
				if s.cores then
					table.insert(parts, ui.t("forge.machines.vitals.cores", { n = s.cores }):get())
				end
				if s.cpu_user and s.cpu_system then
					table.insert(parts, ui.t("forge.machines.vitals.cpu_split", { user = rules.percent(s.cpu_user), system = rules.percent(s.cpu_system) }):get())
				end
				return table.concat(parts, " · ")
			end,
			picks = { "cpu" },
			data = function(shown: () -> Shown): () -> any
				return share_data(shown, function(): string
					return ui.t("forge.machines.vitals.cpu"):get()
				end)
			end,
		},
		{
			id = "memory",
			title = ui.t("forge.machines.vitals.memory"),
			value = function(): string
				local s = latest()
				return if s then share(s.mem_used, s.mem_total) else ""
			end,
			detail = function(): string
				local s = latest()
				return if s then of(s.mem_used, s.mem_total) else ""
			end,
			picks = { "memory" },
			data = function(shown: () -> Shown): () -> any
				return share_data(shown, function(): string
					return ui.t("forge.machines.vitals.memory"):get()
				end)
			end,
		},
		{
			id = "storage",
			title = ui.t("forge.machines.vitals.storage"),
			value = function(): string
				local s = latest()
				return if s then share(s.disk_used, s.disk_total) else ""
			end,
			detail = function(): string
				local s = latest()
				if not s then
					return ""
				end
				local parts: { string } = {}
				if s.disk_used and s.disk_total and s.disk_total > 0 then
					table.insert(parts, ui.t("forge.machines.vitals.free", { free = rules.bytes(math.max(0, s.disk_total - s.disk_used)) }):get())
				end
				-- (Its projects' volume, where that's another one.)
				if s.work_used and s.work_total and s.work_total > 0 then
					table.insert(parts, ui.t("forge.machines.vitals.projects_free", { free = rules.bytes(math.max(0, s.work_total - s.work_used)) }):get())
				end
				return table.concat(parts, " · ")
			end,
			picks = { "disk" },
			data = function(shown: () -> Shown): () -> any
				return share_data(shown, function(): string
					return ui.t("forge.machines.vitals.storage"):get()
				end)
			end,
		},
		{
			id = "network",
			title = ui.t("forge.machines.vitals.network"),
			value = function(): string
				local s = latest()
				return if s and s.rx then `↓ {rules.bps(s.rx)}` else ""
			end,
			detail = function(): string
				local s = latest()
				return if s and s.tx then `↑ {rules.bps(s.tx)}` else ""
			end,
			picks = { "download", "upload" },
			data = function(shown: () -> Shown): () -> any
				return function(): any
					local now = shown()
					local down, up = now.series[1], now.series[2]
					local axis = rules.rate_axis(math.max(down.peak, up.peak))
					return {
						type = "line",
						x = labels(down.times, now.feed.range),
						series = {
							{ name = ui.t("forge.machines.vitals.download"):get(), color = "accent", values = scaled(down.values, axis.scale) },
							{ name = ui.t("forge.machines.vitals.upload"):get(), color = "chart2", values = scaled(up.values, axis.scale) },
						},
						yaxis = { lo = 0, hi = axis.hi, ticks = { 0, axis.hi / 2, axis.hi }, labels = { "0", tick(axis.hi / 2), `{tick(axis.hi)} {axis.unit}` } },
						fmt = { unit = ` {axis.unit}`, decimals = 1 },
					}
				end
			end,
		},
		{
			id = "load",
			title = ui.t("forge.machines.vitals.load"),
			value = function(): string
				local s = latest()
				return if s and s.load1 then string.format("%.2f", s.load1) else ""
			end,
			detail = function(): string
				local s = latest()
				return if s and s.load5 and s.load15 then `{string.format("%.2f", s.load5)} · {string.format("%.2f", s.load15)}` else ""
			end,
			picks = { "load" },
			data = function(shown: () -> Shown): () -> any
				return function(): any
					local now = shown()
					local s = now.series[1]
					local hi = rules.ceiling(s.peak)
					return {
						type = "area",
						x = labels(s.times, now.feed.range),
						series = { { name = ui.t("forge.machines.vitals.load"):get(), color = "accent", values = s.values } },
						yaxis = { lo = 0, hi = hi, ticks = { 0, hi / 2, hi }, labels = { "0", tick(hi / 2), tick(hi) } },
						fmt = { decimals = 2 },
					}
				end
			end,
		},
		{
			id = "uptime",
			title = ui.t("forge.machines.vitals.uptime"),
			value = function(): string
				local s = latest()
				return if s and s.uptime then rules.uptime(s.uptime) else ""
			end,
			detail = function(): string
				local s = latest()
				if not (s and s.uptime) then
					return ""
				end
				local parts = { ui.t("forge.machines.vitals.since", { at = ds.Locale.exact(s.t / 1000 - s.uptime) }):get() }
				if s.processes then
					table.insert(parts, ui.t("forge.machines.vitals.processes", { n = s.processes }):get())
				end
				return table.concat(parts, " · ")
			end,
		},
	}
	local cards: { Node } = {}
	for _, p in panels do
		table.insert(cards, panel(p, feed))
	end
	return ui.row {
		id = "machine-vitals",
		w_full = true,
		flex_wrap = true,
		gap = "$space.3",
		table.unpack(cards),
	}
end)

return M
