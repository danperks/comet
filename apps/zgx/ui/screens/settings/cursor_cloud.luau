-- Settings → Cloud's Cursor Cloud section: the Cursor accounts connected to this
-- Zeron account (API keys the edge keeps; none comes back here), their
-- projects, agents and Grok Bots mirrored into the sidebar, and where a new
-- key is pasted. It stands whether or not hosted Cloud is available: it
-- needs only a signed-in account (account/cursor_cloud).
--
--   cursor_cloud.ROWS, cursor_cloud.TERMS   what Settings' search finds
--   cursor_cloud.Section()                  the section
--
-- A key is typed masked, `crsr_…`, with an optional label to tell accounts
-- apart; what Cursor says about one it won't take is said under the form,
-- the key left in the field to be fixed. Removing an account asks first.

local ds = require("@ds")
local cc = require("@account/cursor_cloud")
local create = require("@app/screens/shell/cursor_create")
local locale = require("@ds/locale")
local status = require("@ds/status")
local search = require("@app/screens/settings/search")

local M = {}

M.ROWS = {
	{ key = "accounts", title = ui.t("cursor_cloud.settings.accounts.title"), terms = ui.t("cursor_cloud.settings.accounts.terms") },
	{ key = "add", title = ui.t("cursor_cloud.settings.add.title"), terms = ui.t("cursor_cloud.settings.add.terms") },
}
M.TERMS = ui.t("cursor_cloud.settings.terms")

local api_key = ui.state("settings_cursor_key", "")
local api_label = ui.state("settings_cursor_label", "")
local removing = ui.state("settings_cursor_removing", nil :: cc.Account?)
local remove_open = ui.state("settings_cursor_remove_open", false)

local function trimmed(s: string): string
	return string.match(s, "^%s*(.-)%s*$") or ""
end

-- How an account is doing, a line: what it holds, then when it was read, or
-- why the last read failed.
local function line(a: cc.Account): string
	local holds = locale.s("cursor_cloud.settings.holds", { projects = a.projects, agents = a.agents, bots = a.bots })
	if a.last_error and a.last_error ~= "" then
		return locale.s("cursor_cloud.settings.sync_failed", { holds = holds, error = cc.says(a.last_error) })
	elseif a.last_sync_at then
		local ago = status.ago(status.since(a.last_sync_at))
		if ago == locale.s("time.now") then
			return locale.s("cursor_cloud.settings.synced_now", { holds = holds })
		end
		return locale.s("cursor_cloud.settings.synced", { holds = holds, when = ago })
	end
	return holds
end

local function account_row(first: cc.Account, _i: number, now: State<cc.Account>): Node
	local function working(): string?
		return cc.now:get().busy[first.slot]
	end
	return ds.Settings.Row {
		icon = "cloud",
		label = function(): string
			return now:get().name
		end,
		description = function(): string
			local a = now:get()
			local what = line(a)
			if a.label and a.label ~= "" and a.email and a.email ~= "" and a.label ~= a.email then
				return `{a.email} · {what}`
			elseif a.api_key_name and a.api_key_name ~= "" then
				return `{a.api_key_name} · {what}`
			end
			return what
		end,
		truncate = true,
		badge = ui.show(function(): boolean
			local e = now:get().last_error
			return e ~= nil and e ~= ""
		end, ds.Badge { ui.t("cursor_cloud.settings.needs_attention"), tone = "warning", size = "sm" }),
		control = ui.row {
			gap = "$space.2",
			items = "center",
			ds.Button {
				ui.t("cursor_cloud.settings.sync"),
				id = `cursor-account-sync-{first.slot}`,
				tone = "secondary",
				size = "sm",
				disabled = function(): boolean
					return working() ~= nil
				end,
				on_click = function()
					cc.sync(first.slot)
				end,
			},
			ds.Button {
				ui.t("cursor_cloud.settings.remove"),
				id = `cursor-account-remove-{first.slot}`,
				tone = "ghost",
				size = "sm",
				disabled = function(): boolean
					return working() ~= nil
				end,
				on_click = function()
					removing:set(now:peek())
					remove_open:set(true)
				end,
			},
		},
	}
end

local function accounts_list(): Node
	local accounts = ui.computed(function(): { cc.Account }
		return cc.now:get().accounts
	end)
	return ui.show(
		function(): boolean
			return #accounts:get() > 0
		end,
		ds.Settings.Each(accounts, account_row, {
			key = function(a: cc.Account): string
				return a.slot
			end,
		})
	)
end

-- A key pasted, and what to call it. The add is one at a time (the button
-- spins); what's refused is said under it.
local function add_form(): Node
	local function ready(): boolean
		return trimmed(api_key:get()) ~= "" and not cc.now:get().adding
	end
	local function add()
		local key = trimmed(api_key:peek())
		if key == "" then
			return
		end
		local label = trimmed(api_label:peek())
		cc.add(key, if label == "" then nil else label, function(ok: boolean)
			if ok then
				api_key:set("")
				api_label:set("")
			end
		end)
	end
	return ds.Settings.Group {
		ui.column {
			w_full = true,
			px = "$space.2",
			py = "$space.2",
			gap = "$space.2",
			ds.TextField {
				value = api_key,
				id = "cursor-add-key",
				label = ui.t("cursor_cloud.settings.add.key"),
				placeholder = "crsr_…",
				password = true,
				w_full = true,
				hint = ui.t("cursor_cloud.settings.add.key_hint"),
				-- (Enter adds; leaving the field for the next doesn't.)
				on_key = function(e: any): boolean?
					if e.key == "Enter" then
						add()
						return true
					end
					return nil
				end,
			},
			ds.TextField {
				value = api_label,
				id = "cursor-add-label",
				label = ui.t("cursor_cloud.settings.add.label"),
				placeholder = ui.t("cursor_cloud.settings.add.label_placeholder"),
				w_full = true,
				-- (Enter adds; leaving the field for the next doesn't.)
				on_key = function(e: any): boolean?
					if e.key == "Enter" then
						add()
						return true
					end
					return nil
				end,
			},
			ui.show(function(): boolean
				return cc.now:get().add_error ~= nil
			end, ui.text {
				function(): string
					return cc.says(cc.now:get().add_error)
				end,
				id = "cursor-add-error",
				w_full = true,
				wrap = true,
				text_size = "$font.size.sm",
				line_height = "$font.line.sm",
				color = "$zeron.tone.danger.ink",
			}),
			ui.row {
				w_full = true,
				justify = "end",
				ds.Button {
					ui.t("cursor_cloud.settings.add.confirm"),
					id = "cursor-add-confirm",
					tone = "primary",
					size = "sm",
					disabled = function(): boolean
						return not ready()
					end,
					busy = function(): boolean
						return cc.now:get().adding
					end,
					on_click = add,
				},
			},
		},
	}
end

-- A project or an agent started from here, for an account at hand.
local function quick(): Node
	return ui.show(
		function(): boolean
			return cc.connected()
		end,
		ds.Settings.Group {
			ds.Settings.Row {
				icon = "folder",
				label = ui.t("cursor_cloud.new_project.title"),
				description = ui.t("cursor_cloud.settings.new_project_description"),
				control = ds.Button {
					ui.t("cursor_cloud.settings.create"),
					id = "cursor-new-project",
					tone = "secondary",
					size = "sm",
					on_click = function()
						create.new_project()
					end,
				},
			},
			ds.Settings.Row {
				icon = "cloud",
				label = ui.t("cursor_cloud.new_agent.title"),
				description = ui.t("cursor_cloud.settings.new_agent_description"),
				control = ds.Button {
					ui.t("cursor_cloud.settings.create"),
					id = "cursor-new-agent",
					tone = "secondary",
					size = "sm",
					on_click = function()
						create.new_agent()
					end,
				},
			},
		}
	)
end

function M.Section(): Node
	-- (Once a visit: the accounts, as the page opens.)
	cc.load()
	return ds.Settings.Section {
		title = ui.t("cursor_cloud.settings.title"),
		description = ui.t("cursor_cloud.settings.description"),
		trail = ui.show(function(): boolean
			return cc.connected()
		end, ds.IconButton {
			id = "cursor-sync-all",
			icon = "refresh",
			label = ui.t("cursor_cloud.settings.sync_all"),
			size = "sm",
			disabled = function(): boolean
				return cc.now:get().busy["*"] ~= nil
			end,
			on_click = function()
				cc.sync()
			end,
		}),
		ui.column {
			w_full = true,
			gap = "$space.2",
			-- (The accounts couldn't be read: why, and another go.)
			ui.show(function(): boolean
				return cc.now:get().failure ~= nil
			end, ds.Callout {
				tone = "warning",
				title = ui.t("cursor_cloud.settings.unreachable"),
				body = function(): string
					return cc.says(cc.now:get().failure)
				end,
				action = { label = ui.t("common.retry") :: any, on_click = cc.load },
			}),
			search.anchor("accounts", accounts_list()),
			search.anchor("add", add_form()),
			quick(),
			ui.show(function(): boolean
				local max = cc.now:get().max_accounts
				return max ~= nil and #cc.now:get().accounts >= max
			end, ui.text {
				function(): string
					return locale.s("cursor_cloud.settings.limit", { n = cc.now:get().max_accounts or 0 })
				end,
				w_full = true,
				wrap = true,
				text_size = "$font.size.sm",
				line_height = "$font.line.sm",
				color = "$text.tertiary",
			}),
			ds.Dialog {
				open = remove_open,
				tone = "danger",
				size = "sm",
				title = function(): string
					local a = removing:get()
					return locale.s("cursor_cloud.settings.remove_title", { name = if a then a.name else "" })
				end,
				body = ui.t("cursor_cloud.settings.remove_body") :: any,
				confirm = {
					label = ui.t("cursor_cloud.settings.remove") :: any,
					on_click = function()
						local a = removing:peek()
						removing:set(nil)
						if a then
							cc.remove(a.slot)
						end
					end,
				},
			},
		},
	}
end

return M
