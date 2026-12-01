-- Settings → Agents: the account's webhook channels (account/webhooks). A
-- channel is a secret URL with one Agent behind it: whatever is posted to
-- `/webhooks/zwh_…` wakes that Agent with it as a message.
--
-- Each channel is a card of three rows. Its name (renamed where it stands,
-- from its ⋯), how often it has run and when it last did, its switch, and
-- its ⋯ (Rename, Rotate secret, Delete: the last two behind a confirm that
-- says its URL stops working). The Agent it wakes, chosen among the
-- registry's (account/forge_agents: archived ones aren't in it), saying so
-- when that one is paused (triggers are refused) or gone. And its URL,
-- masked until asked for (`webhooks.masked`: the secret in it is the only
-- key), with Copy URL, Copy curl and Send test, which says where the test
-- went: delivered, queued for a host that's away, or why not.
--
-- Add channel asks a name and an Agent in a dialog; the new channel's URL
-- shows at once, as a rotated one's does. With no Agent yet, the page says
-- to make one first. The channels are the account's: read as the page
-- opens (once a visit), nothing shown signed out.
--
-- The cards are a keyed `ui.each`, so a channel added, changed or deleted
-- changes its card alone.

local ds = require("@ds")
local Menu = require("@ds/menu")
local locale = require("@ds/locale")
local toast = require("@ds/toast")
local auth = require("@account/auth")
local agents = require("@account/forge_agents")
local webhooks = require("@account/webhooks")
local search = require("@app/screens/settings/search")
local rename = require("@app/screens/settings/rename_row")
local visits = require("@app/screens/settings/visits")

local M = {}

M.ID = "agents"
M.TITLE = "Agents"

-- The section's place, for the search and for a test.
local KEY = "webhooks"

search.index(M.ID, ui.t("settings.agents.title"), ui.t("settings.agents.terms"), {
	{ key = KEY, title = ui.t("settings.agents.channels.title"), terms = ui.t("settings.agents.channels.terms") },
	{ key = KEY, title = ui.t("settings.agents.channels.add"), section = ui.t("settings.agents.channels.title"), terms = ui.t("settings.agents.channels.add_terms") },
	{ key = KEY, title = ui.t("settings.agents.rotate.action"), section = ui.t("settings.agents.channels.title"), terms = ui.t("settings.agents.channels.terms") },
})

-- A channel's glyph (a URL's).
local GLYPH = "global"
-- How long "Copied" stands in a copy button's place (ms).
local COPIED_MS = 1600

-- Renaming: which channel (its id; "" none) and the name being typed.
local renaming = ui.state("settings_agents_renaming", "")
local new_name = ui.state("settings_agents_name", "")
-- Whose URL shows whole, by channel.
local revealed = ui.state("settings_agents_revealed", {} :: { [string]: boolean })
-- Where each channel's last test went: { kind = "delivered" | "queued" |
-- "sent" | "failed", why? } (words read where they're drawn).
export type Tested = { kind: string, why: string? }
local tested = ui.state("settings_agents_tested", {} :: { [string]: Tested })
-- Adding: the dialog, its name and Agent, and why it didn't go.
local adding = ui.state("settings_agents_adding", false)
local add_name = ui.state("settings_agents_add_name", "")
local add_agent = ui.state("settings_agents_add_agent", "")
local add_busy = ui.state("settings_agents_add_busy", false)
local add_failure = ui.state("settings_agents_add_failure", "")
-- Rotating and deleting: which channel is asked about (its name as it was
-- then: the dialog keeps it while it leaves, the channel gone by then).
local rotating = ui.state("settings_agents_rotating", "")
local rotating_name = ui.state("settings_agents_rotating_name", "")
local rotating_open = ui.state("settings_agents_rotating_open", false)
local deleting = ui.state("settings_agents_deleting", "")
local deleting_name = ui.state("settings_agents_deleting_name", "")
local deleting_open = ui.state("settings_agents_deleting_open", false)
-- (A create out when the scripts reload never answers these ones.)
if add_busy:peek() then
	add_busy:set(false)
end

local function trimmed(s: string): string
	return string.match(s, "^%s*(.-)%s*$") or ""
end

-- Why something didn't go, in words: the edge's word for it
-- (`settings.agents.error.*`), else that it failed.
local SAID: { [string]: boolean } = {
	offline = true,
	signed_out = true,
	limit_reached = true,
	agent_not_found = true,
	not_found = true,
	channel_disabled = true,
	agent_paused = true,
	agent_unavailable = true,
	host_offline = true,
	rate_limited = true,
	too_large = true,
	unavailable = true,
	busy = true,
}
function M.says(word: string?): string
	if word == "invalid_name" then
		return ui.t("settings.agents.error.invalid_name", { max = webhooks.MAX_NAME }):get()
	end
	return ui.t(if word and SAID[word] then `settings.agents.error.{word}` else "settings.agents.error.failed"):get()
end

-- The line under a channel's name: how often it has run, and when it last
-- did (`now` in seconds; a channel's times are ms).
function M.describe(c: webhooks.Channel, now: number): string
	local n = c.trigger_count or 0
	local last = c.last_triggered_at
	if last then
		return ui.t("settings.agents.row.count_last", { n = math.max(1, n), ago = locale.ago(math.max(0, now - last / 1000)) }):get()
	elseif n > 0 then
		return ui.t("settings.agents.row.count", { n = n }):get()
	end
	return ui.t("settings.agents.row.never"):get()
end

-- How the Agent behind a channel stands: "ok", "paused" (triggers are
-- refused), "missing" (archived or deleted), or "unread" while the
-- registry hasn't been (nothing said of it yet).
function M.standing(agent: agents.Agent?, registry_read: boolean): "ok" | "paused" | "missing" | "unread"
	if agent then
		return if agent.state == "paused" then "paused" else "ok"
	end
	return if registry_read then "missing" else "unread"
end

local function standing(id: string): string
	return M.standing(agents.by_id(id), agents.now:get().ready)
end

local function agent_name(id: string): string
	local a = agents.by_id(id)
	return if a then a.name else ui.t("settings.agents.row.unknown_agent"):get()
end

-- The Agents a channel can wake, as a select's options: each its tile and
-- name, a paused one saying so.
local function agent_options(): { any }
	local out = {}
	for _, a in agents.now:get().agents do
		table.insert(out, {
			value = a.id,
			label = a.name,
			tile = { glyph = a.glyph, tint = a.tint },
			description = if a.state == "paused" then ui.t("settings.agents.row.paused"):get() else nil,
		})
	end
	return out
end

local function has_agents(): boolean
	return #agents.now:get().agents > 0
end

local function signed_in(): boolean
	return auth.state:get() == "signed_in"
end

local function channel(id: string): webhooks.Channel?
	for _, c in webhooks.now:peek().channels do
		if c.id == id then
			return c
		end
	end
	return nil
end

local function refused(title: string, word: string?)
	toast.show { title = ui.t(title):get(), body = M.says(word), tone = "danger" }
end

local function save_rename(id: string)
	local name = trimmed(new_name:peek())
	renaming:set("")
	local c = channel(id)
	if not c or name == c.name or webhooks.name_problem(name) ~= nil then
		return
	end
	webhooks.rename(id, name, function(_c: webhooks.Channel?, failure: string?)
		if failure then
			refused("settings.agents.couldnt_rename", failure)
		end
	end)
end

-- Adding ─────────────────────────────────────────────────────────────────

-- The dialog opens on the Agent chosen last while it's still there, else
-- the first that isn't paused, else the first.
local function open_add()
	local list = agents.now:peek().agents
	local pick, kept = "", false
	for _, a in list do
		kept = kept or a.id == add_agent:peek()
		if pick == "" and a.state ~= "paused" then
			pick = a.id
		end
	end
	ui.batch(function()
		add_name:set("")
		add_failure:set("")
		if not kept then
			add_agent:set(if pick ~= "" then pick elseif list[1] then list[1].id else "")
		end
		adding:set(true)
	end)
end

local function can_add(): boolean
	return webhooks.name_problem(add_name:get()) == nil and agents.by_id(add_agent:get()) ~= nil
end

local function create()
	if add_busy:peek() or webhooks.name_problem(add_name:peek()) ~= nil or add_agent:peek() == "" then
		return
	end
	ui.batch(function()
		add_busy:set(true)
		add_failure:set("")
	end)
	webhooks.create(trimmed(add_name:peek()), add_agent:peek(), function(made: webhooks.Channel?, failure: string?)
		if not made then
			ui.batch(function()
				add_busy:set(false)
				add_failure:set(failure or "failed")
			end)
			return
		end
		ui.batch(function()
			add_busy:set(false)
			adding:set(false)
			-- (Its URL is what it was made for: showing.)
			revealed:set_key(made.id, true)
		end)
		toast.show { title = ui.t("settings.agents.add.added"):get(), body = ui.t("settings.agents.add.added_body"):get(), tone = "success" }
	end)
end

-- Rotating and deleting ──────────────────────────────────────────────────

local function rotate()
	local id = rotating:peek()
	if id == "" or webhooks.busy:peek()[id] then
		return
	end
	webhooks.rotate(id, function(_c: webhooks.Channel?, failure: string?)
		rotating_open:set(false)
		if failure then
			refused("settings.agents.rotate.failed", failure)
			return
		end
		-- (The new URL, showing: it has to go wherever the old one was.)
		revealed:set_key(id, true)
		toast.show { title = ui.t("settings.agents.rotate.done"):get(), body = ui.t("settings.agents.rotate.done_body"):get(), tone = "success" }
	end)
end

local function delete()
	local id = deleting:peek()
	if id == "" or webhooks.busy:peek()[id] then
		return
	end
	webhooks.delete(id, function(gone: boolean?, failure: string?)
		deleting_open:set(false)
		-- (Already gone is gone: nothing to say.)
		if not gone and failure ~= "not_found" then
			refused("settings.agents.delete.failed", failure)
			return
		end
		ui.batch(function()
			revealed:set_key(id, nil :: any)
			tested:set_key(id, nil :: any)
		end)
	end)
end

-- A channel's card ───────────────────────────────────────────────────────

-- The page's clock, which ticks the "last triggered" lines over once a
-- minute while the page shows (M.view makes it; its cards read it).
local clock: State<number> = ui.state("settings_agents_clock", 0)

-- What a test's answer says, and in which ink.
local function test_words(t: Tested, agent: string): string
	if t.kind == "failed" then
		return ui.t("settings.agents.test.failed", { why = M.says(t.why) }):get()
	end
	return ui.t(`settings.agents.test.{t.kind}`, { agent = agent }):get()
end

-- Its name's row: renamed in place, its count and last run under it, Off
-- beside it while it is, its switch and its ⋯.
local function name_row(c: State<webhooks.Channel>): Node
	local id = c:peek().id
	local menu_open = ui.use_state(false)
	local trigger = ui.ref()
	-- (The switch's own state, following the channel: turned back if the
	-- edge refuses.)
	local on = ui.use_state(c:peek().enabled)
	ui.effect(function()
		local enabled = c:get().enabled
		if on:peek() ~= enabled then
			on:set(enabled)
		end
	end)
	-- (Back on the ⋯ once a rename is done, so the keyboard carries on.)
	local function refocus()
		ui.after(0, function()
			local el = trigger:peek()
			if el then
				el:focus()
			end
		end)
	end
	local more = ds.IconButton {
		icon = "more-horizontal",
		label = function(): string
			return ui.t("settings.agents.row.more", { name = c:get().name }):get()
		end,
		size = "md",
		tone = "quiet",
		on_click = function()
			menu_open:set(not menu_open:peek())
		end,
	}
	local menu = ui.menu(Menu.panel {
		open = menu_open,
		anchor = more,
		placement = { side = "bottom", align = "end", offset = 4 },
		w = 232,
		Menu.Group {
			Menu.Row {
				icon = "pen",
				label = locale.s("common.rename"),
				on_click = function()
					menu_open:set(false)
					new_name:set(c:peek().name)
					renaming:set(id)
				end,
			},
			Menu.Row {
				icon = "refresh",
				label = locale.s("settings.agents.rotate.action"),
				on_click = function()
					menu_open:set(false)
					ui.batch(function()
						rotating:set(id)
						rotating_name:set(c:peek().name)
						rotating_open:set(true)
					end)
				end,
			},
		},
		Menu.Rule {},
		Menu.Group {
			Menu.Row {
				icon = "trash-bin-minimalistic",
				label = locale.s("common.delete"),
				danger = true,
				on_click = function()
					menu_open:set(false)
					ui.batch(function()
						deleting:set(id)
						deleting_name:set(c:peek().name)
						deleting_open:set(true)
					end)
				end,
			},
		},
	})
	return rename.Row {
		row = ds.Settings.Row {
			label = function(): string
				return c:get().name
			end,
			description = function(): string
				return M.describe(c:get(), clock:get())
			end,
			lead = rename.lead(GLYPH),
			badge = ui.show(function(): boolean
				return not c:get().enabled
			end, ds.Badge { ui.t("settings.agents.row.off"), size = "sm" }),
			truncate = true,
			control = ui.row {
				gap = "$space.2",
				items = "center",
				ds.Switch {
					value = on,
					label = function(): string
						return ui.t("settings.agents.row.enable", { name = c:get().name }):get()
					end,
					on_change = function(enabled: boolean)
						webhooks.set_enabled(id, enabled, function(_c: webhooks.Channel?, failure: string?)
							-- (Refused before the channel ever showed the change, the
							-- effect has nothing to follow: put back here.)
							local now = channel(id)
							if now and on:peek() ~= now.enabled then
								on:set(now.enabled)
							end
							if failure then
								refused("settings.agents.couldnt_change", failure)
							end
						end)
					end,
				},
				ui.div { ref = trigger, menu },
			},
		},
		lead = function(): Node
			return rename.lead(GLYPH)
		end,
		editing = function(): boolean
			return renaming:get() == id
		end,
		value = new_name,
		name = ui.t("settings.agents.row.name_of", { name = c:peek().name }),
		can_save = function(): boolean
			return webhooks.name_problem(new_name:get()) == nil
		end,
		on_save = function()
			save_rename(id)
			refocus()
		end,
		on_cancel = function()
			renaming:set("")
			refocus()
		end,
	}
end

-- The Agent it wakes: chosen among the registry's, and what's wrong with
-- the one it has when something is.
local function agent_row(c: State<webhooks.Channel>): Node
	local id = c:peek().id
	local picked = ui.use_state(c:peek().agent_id)
	ui.effect(function()
		local agent = c:get().agent_id
		if picked:peek() ~= agent then
			picked:set(agent)
		end
	end)
	local function how(): string
		return standing(c:get().agent_id)
	end
	return ds.Settings.Row {
		label = ui.t("settings.agents.row.agent"),
		description = function(): string
			local s = how()
			return ui.t(if s == "paused" then "settings.agents.row.agent_paused" elseif s == "missing" then "settings.agents.row.agent_missing" else "settings.agents.row.agent_description"):get()
		end,
		badge = ui.row {
			shrink = 0,
			ui.show(function(): boolean
				return how() == "paused"
			end, ds.Badge { ui.t("settings.agents.row.paused"), tone = "warning", size = "sm" }),
			ui.show(function(): boolean
				return how() == "missing"
			end, ds.Badge { ui.t("settings.agents.row.missing"), tone = "danger", size = "sm" }),
		},
		control = ds.Select {
			value = picked,
			options = agent_options,
			name = function(): string
				local now = c:get()
				return ui.t("settings.agents.row.change_agent", { name = now.name, agent = agent_name(now.agent_id) }):get()
			end,
			placeholder = function(): string
				return ui.t(if has_agents() then "settings.agents.add.choose_agent" else "settings.agents.row.no_agents"):get()
			end,
			disabled = function(): boolean
				return not has_agents()
			end,
			size = "sm",
			w = 200,
			on_change = function(agent: string)
				if agent == c:peek().agent_id then
					return
				end
				webhooks.assign(id, agent, function(_c: webhooks.Channel?, failure: string?)
					-- (As the switch: put back here when refused at once.)
					local now = channel(id)
					if now and picked:peek() ~= now.agent_id then
						picked:set(now.agent_id)
					end
					if failure then
						refused("settings.agents.couldnt_assign", failure)
					end
				end)
			end,
		},
	}
end

-- Its URL: masked until asked for, copied whole either way, and a test of
-- it with where that went.
local function url_row(c: State<webhooks.Channel>): Node
	local id = c:peek().id
	-- Which copy just happened ("url" | "curl" | ""), for a moment.
	local copied = ui.use_state("")
	local forget_copied: (() -> ())? = nil
	local function copy(what: string, text: string)
		ui.clipboard.write(text)
		copied:set(what)
		if forget_copied then
			forget_copied()
		end
		forget_copied = ui.after(COPIED_MS, function()
			forget_copied = nil
			copied:set("")
		end)
	end
	local function shown(): boolean
		return revealed:get()[id] == true
	end
	local function result(): Tested?
		return tested:get()[id]
	end
	local function copy_button(what: string, label: string, text: () -> string): Node
		return ds.Button {
			function(): string
				return ui.t(if copied:get() == what then "settings.agents.row.copied" else label):get()
			end,
			tone = "secondary",
			size = "sm",
			on_click = function()
				copy(what, text())
			end,
		}
	end
	return ds.Settings.Row {
		label = ui.t("settings.agents.row.url"),
		stacked = true,
		control = ui.column {
			w_full = true,
			gap = "$space.2",
			ui.row {
				w_full = true,
				gap = "$space.1",
				items = "center",
				-- The URL in a quiet well, as a field holds what it shows.
				ui.row {
					id = `webhook-url-{id}`,
					role = "group",
					label = function(): string
						return ui.t("settings.agents.row.url_of", { name = c:get().name }):get()
					end,
					grow = 1,
					min_w = 0,
					h = 28,
					px = "$space.2",
					items = "center",
					rounded = "$radius.md",
					bg = "$zeron.field.bg",
					border = 1,
					border_color = "$zeron.field.edge",
					ds.FadeText {
						function(): string
							local url = c:get().url
							return if shown() then url else webhooks.masked(url)
						end,
						grow = 1,
						font = "$font.mono",
						text_size = "$font.size.sm",
						line_height = "$font.line.sm",
						color = "$text.secondary",
					},
				},
				ds.IconButton {
					icon = function(): any
						return if shown() then "eye-closed" else "eye"
					end,
					label = function(): string
						return ui.t(if shown() then "settings.agents.row.hide_url" else "settings.agents.row.show_url"):get()
					end,
					size = "md",
					tone = "quiet",
					on_click = function()
						revealed:set_key(id, if revealed:peek()[id] then nil :: any else true)
					end,
				},
			},
			ui.row {
				w_full = true,
				gap = "$space.2",
				items = "center",
				flex_wrap = true,
				copy_button("url", "settings.agents.row.copy_url", function(): string
					return c:peek().url
				end),
				copy_button("curl", "settings.agents.row.copy_curl", function(): string
					return webhooks.curl(c:peek().url)
				end),
				ds.Button {
					ui.t("settings.agents.row.send_test"),
					tone = "secondary",
					size = "sm",
					busy = function(): boolean
						return webhooks.busy:get()[id] == "test"
					end,
					on_click = function()
						tested:set_key(id, nil :: any)
						webhooks.test(id, function(sent: webhooks.Sent?, failure: string?)
							tested:set_key(
								id,
								if not sent
									then { kind = "failed", why = failure or "failed" }
									elseif sent.delivered then { kind = "delivered" }
									elseif sent.queued then { kind = "queued" }
									else { kind = "sent" }
							)
						end)
					end,
				},
				-- Where the test went, said as it lands.
				ui.show(
					function(): boolean
						return result() ~= nil
					end,
					ui.row {
						id = `webhook-test-{id}`,
						grow = 1,
						basis = 0,
						min_w = 220,
						gap = "$space.1",
						items = "center",
						live = "polite",
						color = function(): string
							local t = result()
							return if t and t.kind == "failed" then "$zeron.tone.danger.ink" elseif t and t.kind == "delivered" then "$zeron.tone.success.ink" else "$text.secondary"
						end,
						ui.div {
							shrink = 0,
							y = -0.5,
							ds.Icon {
								name = function(): any
									local t = result()
									return if t and t.kind == "failed" then "danger-triangle" elseif t and t.kind == "queued" then "clock-circle" else "check-circle"
								end,
								size = 14,
							},
						},
						ui.text {
							function(): string
								local t = result()
								return if t then test_words(t, agent_name(c:get().agent_id)) else ""
							end,
							grow = 1,
							min_w = 0,
							text_size = "$font.size.sm",
							line_height = "$font.line.sm",
							wrap = true,
						},
					}
				),
			},
		},
	}
end

local function card(_c: webhooks.Channel, _i: number, c: State<webhooks.Channel>): Node
	return ui.column {
		id = `webhook-{c:peek().id}`,
		w_full = true,
		role = "group",
		label = function(): string
			return c:get().name
		end,
		ds.Settings.Group {
			name_row(c),
			agent_row(c),
			url_row(c),
		},
	}
end

-- The page ───────────────────────────────────────────────────────────────

-- What the section shows: the channels, or (none) why there are none.
local function kind(): string
	local s = auth.state:get()
	if s ~= "signed_in" then
		return if s == "restoring" then "loading" else "signed_out"
	end
	local now = webhooks.now:get()
	if #now.channels > 0 then
		return "channels"
	elseif now.phase == "failed" then
		return "failed"
	elseif now.phase ~= "ready" then
		return "loading"
	end
	return if agents.now:get().ready and not has_agents() then "no_agents" else "empty"
end

local function add_button(): Node
	return ds.Button {
		ui.div { y = -0.5, ds.Icon { name = "plus", size = 14 } },
		ui.t("settings.agents.channels.add"),
		tone = "secondary",
		size = "sm",
		disabled = function(): boolean
			return not signed_in() or webhooks.now:get().phase ~= "ready" or not has_agents()
		end,
		on_click = open_add,
	}
end

function M.view(): Node
	local list = ui.computed(function(): { webhooks.Channel }
		return webhooks.now:get().channels
	end)
	clock = ui.use_state(os.time())
	ui.every(60000, function()
		clock:set(os.time())
		return true
	end)
	-- The channels, read as the page opens: again each visit (their counts
	-- move on their own), and once an account is there to ask for.
	visits.once(M.ID, function()
		if auth.state:peek() == "signed_in" and webhooks.now:peek().phase ~= "loading" then
			webhooks.load()
		end
	end)
	ui.effect(function()
		if signed_in() and webhooks.now:peek().phase == "unknown" then
			webhooks.load()
		end
	end)
	return ui.column {
		w_full = true,
		items = "center",
		ds.Settings.Page {
			title = ui.t("settings.agents.title"),
			description = ui.t("settings.agents.description"),
			search.anchor(
				KEY,
				ds.Settings.Section {
					title = ui.t("settings.agents.channels.title"),
					description = ui.t("settings.agents.channels.description"),
					trail = add_button(),
					-- (What was known stays when a re-read fails: said over it.)
					ui.show(
						function(): boolean
							local now = webhooks.now:get()
							return signed_in() and now.phase == "ready" and now.failure ~= nil
						end,
						ds.Callout {
							tone = "warning",
							title = function(): string
								return ui.t("settings.agents.stale", { why = M.says(webhooks.now:get().failure) }):get()
							end,
							action = { label = ui.t("common.retry"), on_click = webhooks.load },
						}
					),
					ui.presence(kind, function(shown: string): Node
						if shown == "loading" then
							-- (Said, not only drawn: the bars are hidden from assistive
							-- technology.)
							return ui.column {
								w_full = true,
								label = ui.t("common.loading"),
								live = "polite",
								ds.Settings.Group {
									ds.SkeletonRow { title = 120, line = 160, trail = 40 },
									ds.SkeletonRow { title = 60, line = 220, trail = 120 },
								},
							}
						elseif shown == "signed_out" then
							return ds.EmptyState {
								icon = "user-rounded",
								title = ui.t("settings.agents.signed_out.title"),
								body = ui.t("settings.agents.signed_out.body"),
								size = "sm",
							}
						elseif shown == "failed" then
							return ds.Callout {
								tone = "danger",
								title = ui.t("settings.agents.unloaded.title") :: any,
								body = function(): string
									return M.says(webhooks.now:get().failure)
								end,
								action = { label = ui.t("common.retry"), on_click = webhooks.load },
							}
						elseif shown == "no_agents" then
							return ds.EmptyState {
								icon = "bot",
								title = ui.t("settings.agents.no_agents.title"),
								body = ui.t("settings.agents.no_agents.body"),
								size = "sm",
							}
						elseif shown == "empty" then
							return ds.EmptyState {
								icon = GLYPH,
								title = ui.t("settings.agents.empty.title"),
								body = ui.t("settings.agents.empty.body"),
								action = { label = ui.t("settings.agents.channels.add"), icon = "plus", on_click = open_add },
								size = "sm",
							}
						end
						return ui.each(list, card, {
							key = function(c: webhooks.Channel): string
								return c.id
							end,
							w_full = true,
							gap = "$space.3",
						})
					end, { w_full = true, enter = { opacity = { 0, 1 }, duration = 120 }, exit = { opacity = 0, duration = 60 }, mode = "wait" }),
				}
			),
		},
		ds.Dialog {
			open = adding,
			title = ui.t("settings.agents.add.title"),
			body = ui.t("settings.agents.add.body"),
			size = "md",
			-- (Nothing closes it under a create on its way: its answer lands in it.)
			hold = function(): boolean
				return add_busy:get()
			end,
			confirm = {
				label = ui.t("settings.agents.add.confirm"),
				keep_open = true,
				busy = function(): boolean
					return add_busy:get()
				end,
				disabled = function(): boolean
					return not can_add()
				end,
				on_click = create,
			},
			ui.column {
				w_full = true,
				gap = "$space.3",
				ds.TextField {
					value = add_name,
					label = ui.t("settings.agents.add.name"),
					placeholder = ui.t("settings.agents.add.name_placeholder"),
					error = function(): string?
						return if webhooks.name_problem(add_name:get()) == "long" then ui.t("settings.agents.add.name_long", { max = webhooks.MAX_NAME }):get() else nil
					end,
					w_full = true,
					autofocus = true,
				},
				ds.Select {
					value = add_agent,
					label = ui.t("settings.agents.add.agent"),
					options = agent_options,
					placeholder = ui.t("settings.agents.add.choose_agent"),
					-- (Why it didn't go, where the choice that may be why is.)
					error = function(): string?
						local word = add_failure:get()
						return if word ~= "" then M.says(word) else nil
					end,
					w_full = true,
				},
			},
		},
		ds.Dialog {
			open = rotating_open,
			title = (function(): string
				return ui.t("settings.agents.rotate.title", { name = rotating_name:get() }):get()
			end) :: any,
			body = ui.t("settings.agents.rotate.body"),
			tone = "danger",
			size = "sm",
			confirm = {
				label = ui.t("settings.agents.rotate.confirm"),
				keep_open = true,
				busy = function(): boolean
					return webhooks.busy:get()[rotating:get()] == "rotate"
				end,
				on_click = rotate,
			},
		},
		ds.Dialog {
			open = deleting_open,
			title = (function(): string
				return ui.t("settings.agents.delete.title", { name = deleting_name:get() }):get()
			end) :: any,
			body = ui.t("settings.agents.delete.body"),
			tone = "danger",
			size = "sm",
			confirm = {
				label = ui.t("settings.agents.delete.confirm"),
				keep_open = true,
				busy = function(): boolean
					return webhooks.busy:get()[deleting:get()] == "delete"
				end,
				on_click = delete,
			},
		},
	}
end

return M
