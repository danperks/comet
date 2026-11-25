-- Settings → MCP servers: your own MCP servers on this device, the GPUI
-- app's page (crates/ui settings/mcp.rs): a local command, a network URL,
-- or a remote that signs in with OAuth, handed to ACP agents on their next
-- session. Each row says how its server stands (its status, its kind, how
-- many tools it lists, what last went wrong), turns it on or off, and its ⋯
-- connects to it again (Refresh), edits it, signs out of it and removes it
-- (after a confirm that says what goes with it). An OAuth server not signed
-- in offers Sign in: the browser page opens and the row waits for it.
-- Import copies in the servers Cursor and Claude Code have
-- (`~/.cursor/mcp.json`, `~/.claude.json`).
--
-- Add server asks which kind, then opens its editor; Edit opens the same on
-- a server's own. Escape, Cancel and the way back return to the list.
--
-- A server's secrets (env values, headers, a bearer token) are never shown:
-- the engine only names them ("saved: GITHUB_TOKEN"), and a field left
-- blank keeps what's saved. What's typed into the editor is held in the
-- editor's own states (unnamed, gone as it closes), goes to the host with
-- Save, and is never kept in a named, shared or persisted state or logged
-- (account/mcp, src/mcp_servers.rs).
--
-- The list is the engine's cached state (account/mcp `servers`), a keyed
-- `Settings.Each`: a server refreshed, signed in or renamed changes its row
-- alone. Before the engine answers, skeleton rows hold its place; with no
-- engine, or one too old for this, a callout says so.

local ds = require("@ds")
local Menu = require("@ds/menu")
local locale = require("@ds/locale")
local toast = require("@ds/toast")
local mcp = require("@account/mcp")
local search = require("@app/screens/settings/search")
local visits = require("@app/screens/settings/visits")

local M = {}

M.ID = "mcp"
M.TITLE = "MCP servers"

search.index(M.ID, ui.t("settings.mcp.title"), ui.t("settings.mcp.terms"), {
	{ key = "mcp", title = ui.t("settings.mcp.yours.label"), terms = ui.t("settings.mcp.yours.terms") },
	{ key = "mcp", title = ui.t("settings.mcp.add_one.label"), terms = ui.t("settings.mcp.add_one.terms") },
	{ key = "mcp", title = ui.t("settings.mcp.import_one.label"), terms = ui.t("settings.mcp.import_one.terms") },
})

local KINDS = { "local", "network", "oauth" }
local KIND_ICON: { [string]: string } = { ["local"] = "terminal", network = "global", oauth = "shield-check" }
local KIND_KEY: { [string]: string } = {
	["local"] = "settings.mcp.kind.local",
	network = "settings.mcp.kind.network",
	oauth = "settings.mcp.kind.oauth",
}
local BLURB_KEY: { [string]: string } = {
	["local"] = "settings.mcp.blurb.local",
	network = "settings.mcp.blurb.network",
	oauth = "settings.mcp.blurb.oauth",
}
local STATUS_KEY: { [string]: string } = {
	off = "settings.mcp.status.off",
	connecting = "settings.mcp.status.connecting",
	connected = "settings.mcp.status.connected",
	error = "settings.mcp.status.error",
	["needs-auth"] = "settings.mcp.status.needs_auth",
	refreshing = "settings.mcp.status.refreshing",
}

-- What the page shows: "list", "kinds" (Add server: which kind) or
-- "editor" (`editing`: the server's id, none for a new one, and its kind).
local view = ui.state("fork_mcp_view", "list")
local editing = ui.state("fork_mcp_editing", { kind = "local" } :: { id: string?, kind: string })
-- What last went wrong, in words, over the list until the next thing asked.
local problem = ui.state("fork_mcp_problem", "")
local importing = ui.state("fork_mcp_importing", false)
-- Removing: which server is asked about (its name kept for the dialog as it
-- leaves, the server gone by then), and whether that's on its way.
local removing = ui.state("fork_mcp_removing", "")
local removing_name = ui.state("fork_mcp_removing_name", "")
local removing_open = ui.state("fork_mcp_removing_open", false)
local removing_busy = ui.state("fork_mcp_removing_busy", false)

-- Why something didn't go, in words: a word from the host said here, or
-- what the engine or the server itself said.
function M.why(word: string): string
	if word == "offline" then
		return ui.t("settings.engine.offline"):get()
	elseif word == "outdated" then
		return ui.t("settings.engine.outdated"):get()
	elseif word == "timed_out" then
		return ui.t("settings.mcp.timed_out"):get()
	elseif word == "url_invalid" then
		return ui.t("settings.mcp.editor.url_invalid"):get()
	elseif word == "url_https" then
		return ui.t("settings.mcp.editor.url_https"):get()
	elseif word == "invalid" or word == "name_required" or word == "command_required" or word == "url_required" then
		return ui.t("settings.mcp.editor.invalid"):get()
	elseif word == "" or word == "failed" then
		return ui.t("settings.mcp.try_later"):get()
	end
	return word
end

local function failed(word: string)
	problem:set(M.why(word))
end

local function notice(text: string)
	toast.show { title = text, tone = "success" }
end

-- The line under a server's name: how it stands, its kind, and (not while
-- it's being asked again) how many tools it lists.
function M.describe(s: mcp.Server, waiting: boolean, refreshing: boolean): string
	local parts = {
		ui.t(STATUS_KEY[mcp.standing(s, waiting, refreshing)] or STATUS_KEY.off):get(),
		ui.t(KIND_KEY[s.kind] or KIND_KEY["local"]):get(),
	}
	if not refreshing and s.tools then
		table.insert(parts, ui.t("settings.mcp.tools", { n = s.tools }):get())
	end
	return table.concat(parts, " · ")
end

-- A server connected to again. One just saved, turned on or signed in is
-- asked at once, so its row says how it stands (connected, its tools, or
-- why not) rather than "Off" until a session first uses it.
local function refresh(id: string)
	problem:set("")
	mcp.refresh(id, failed)
end

-- Whether asking a server would say anything yet: on, and not an OAuth
-- server still to be signed in.
local function answers(s: mcp.Server): boolean
	return s.enabled and (s.kind ~= "oauth" or mcp.signed_in(s))
end

local function sign_in(id: string)
	problem:set("")
	mcp.sign_in(id, function(error: string?)
		-- (Signed in either way; `error`: the connect after it failed.)
		if error then
			failed(error)
		end
		notice(ui.t("settings.mcp.signed_in"):get())
	end, failed)
end

local function sign_out(id: string)
	problem:set("")
	mcp.sign_out(id, function()
		notice(ui.t("settings.mcp.signed_out"):get())
	end, failed)
end

local function import()
	if importing:peek() then
		return
	end
	problem:set("")
	importing:set(true)
	mcp.import(function(n: number)
		importing:set(false)
		toast.show {
			title = if n == 0 then ui.t("settings.mcp.nothing_new"):get() else ui.t("settings.mcp.imported", { n = n }):get(),
			tone = if n == 0 then "neutral" else "success",
		}
	end, function(word: string)
		importing:set(false)
		failed(word)
	end)
end

local function remove()
	local id = removing:peek()
	if id == "" or removing_busy:peek() then
		return
	end
	problem:set("")
	removing_busy:set(true)
	local function done()
		ui.batch(function()
			removing_busy:set(false)
			removing_open:set(false)
		end)
	end
	mcp.remove(id, done, function(word: string)
		done()
		failed(word)
	end)
end

-- The page's own box: the keyboard's, when nothing in it has it (the list
-- come back to, the button that led away gone), so Escape and Tab still
-- reach the page.
local root = ui.ref()
local function hold_keys()
	ui.after(0, function()
		local el = root:peek()
		if el then
			el:focus()
		end
	end)
end

local function to_list()
	view:set("list")
	hold_keys()
end

local function add(kind: string)
	problem:set("")
	editing:set({ kind = kind })
	view:set("editor")
end

local function edit(s: mcp.Server)
	problem:set("")
	editing:set({ id = s.id, kind = s.kind })
	view:set("editor")
end

-- A server's mark: its own icon when the engine has one, else its kind's
-- glyph, in a row's 28-point box.
local function mark(d: State<mcp.Server>): Node
	return ui.row {
		w = 28,
		h = 28,
		shrink = 0,
		items = "center",
		justify = "center",
		rounded = "$radius.lg",
		bg = "$zeron.secondary.bg",
		color = "$text.secondary",
		overflow = "hidden",
		ui.show(
			function(): boolean
				return d:get().icon ~= nil
			end,
			ui.image {
				src = function(): string
					return d:get().icon or ""
				end,
				w = 18,
				h = 18,
				fit = "contain",
				aria_hidden = true,
			}
		),
		ui.show(function(): boolean
			return d:get().icon == nil
		end, ds.Icon { name = (KIND_ICON[d:peek().kind] or "terminal") :: any, size = 16 }),
	}
end

local function server_row(_s: mcp.Server, _i: number, d: State<mcp.Server>): Node
	local id = d:peek().id
	local menu_open = ui.use_state(false)
	local function waiting(): boolean
		return mcp.waiting:get()[id] == true
	end
	local function refreshing(): boolean
		return mcp.refreshing:get() == id
	end
	-- The switch: the engine's word, and yours at once as you flip it.
	local on = ui.use_state(d:peek().enabled)
	ui.effect(function()
		local enabled = d:get().enabled
		if on:peek() ~= enabled then
			on:set(enabled)
		end
	end)
	local more = ds.IconButton {
		icon = "more-horizontal",
		label = ui.t("settings.mcp.more_for", { name = d:peek().name }),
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
		w = 200,
		Menu.Group {
			Menu.Row {
				icon = "refresh",
				label = function(): string
					return if refreshing() then locale.s("settings.mcp.refreshing") else locale.s("settings.mcp.refresh")
				end,
				on_click = function()
					menu_open:set(false)
					refresh(id)
				end,
			},
			Menu.Row {
				icon = "pen",
				label = locale.s("common.edit"),
				on_click = function()
					menu_open:set(false)
					edit(d:peek())
				end,
			},
			ui.show(function(): boolean
				return mcp.signed_in(d:get())
			end, Menu.Row {
				icon = "lock-keyhole-unlocked",
				label = locale.s("settings.mcp.sign_out"),
				on_click = function()
					menu_open:set(false)
					sign_out(id)
				end,
			}),
		},
		Menu.Rule {},
		Menu.Group {
			Menu.Row {
				icon = "trash-bin-minimalistic",
				label = locale.s("settings.mcp.remove"),
				danger = true,
				on_click = function()
					menu_open:set(false)
					removing:set(id)
					removing_name:set(d:peek().name)
					removing_open:set(true)
				end,
			},
		},
	})
	return ds.Settings.Row {
		label = function(): string
			return d:get().name
		end,
		description = function(): string
			return M.describe(d:get(), waiting(), refreshing())
		end,
		-- What last went wrong, whole, under it (not while it's asked again).
		detail = function(): string?
			return if refreshing() then nil else d:get().error
		end,
		lead = mark(d),
		truncate = true,
		control = ui.row {
			items = "center",
			gap = "$space.2",
			shrink = 0,
			-- An OAuth server to sign in to: the one thing its row is waiting
			-- on, said on the row. (Pressed while it waits, the page opens
			-- again and the wait starts over.)
			ui.show(function(): boolean
				local s = d:get()
				return s.kind == "oauth" and not mcp.signed_in(s)
			end, ds.Button {
				function(): string
					return if waiting() then locale.s("settings.mcp.waiting") else locale.s("settings.mcp.sign_in")
				end,
				label = ui.t("settings.mcp.sign_in_to", { name = d:peek().name }),
				tone = "secondary",
				size = "sm",
				on_click = function()
					sign_in(id)
				end,
			}),
			menu,
			ds.Switch {
				value = on,
				label = ui.t("settings.mcp.use", { name = d:peek().name }),
				on_change = function(now: boolean)
					problem:set("")
					mcp.set_enabled(id, now, function(word: string)
						-- (Refused: back to what the engine has.)
						on:set(d:peek().enabled)
						failed(word)
					end, function(s: mcp.Server)
						if answers(s) then
							refresh(id)
						end
					end)
				end,
			},
		},
	}
end

-- What the list shows: the servers, or (none) whether they're on their
-- way, there's no engine to ask, it couldn't say, or there are none.
local function list_kind(): string
	if #mcp.servers:get() > 0 then
		return "servers"
	end
	local p = mcp.phase:get()
	return if p == "ready" then "none" else p
end

local function list_body(kind: string): Node
	if kind == "loading" then
		-- (Said, not only drawn: the bars are hidden from assistive
		-- technology.)
		return ui.column {
			w_full = true,
			label = ui.t("common.loading"),
			live = "polite",
			ds.Settings.Group {
				ds.SkeletonRow { trail = 76 },
				ds.SkeletonRow { title = 110, line = 180, trail = 76 },
				ds.SkeletonRow { title = 130, line = 160, trail = 76 },
			},
		}
	elseif kind == "offline" or kind == "outdated" then
		return ds.Callout {
			tone = "danger",
			title = ui.t("settings.mcp.offline_title") :: any,
			body = (if kind == "offline" then ui.t("settings.engine.offline") else ui.t("settings.engine.outdated")) :: any,
		}
	elseif kind == "failed" then
		return ds.Callout {
			tone = "danger",
			title = ui.t("settings.mcp.offline_title") :: any,
			body = function(): string
				return M.why(mcp.failure:get())
			end,
			action = {
				label = ui.t("common.try_again"),
				on_click = function()
					visits.again(M.ID, mcp.load)
				end,
			},
		}
	elseif kind == "none" then
		return ds.EmptyState {
			icon = "plug-circle",
			title = ui.t("settings.mcp.empty_title"),
			body = ui.t("settings.mcp.empty_body"),
			size = "sm",
		}
	end
	return ds.Settings.Each(mcp.servers, server_row, {
		key = function(s: mcp.Server): string
			return s.id
		end,
	})
end

local FADE = { w_full = true, enter = { opacity = { 0, 1 }, duration = 120 }, exit = { opacity = 0, duration = 60 }, mode = "wait" }

local function list_page(): Node
	-- (At the list's head, not the title's end: the page's words, which say
	-- which agents get these, keep the page's whole measure.)
	local actions = ui.row {
		gap = "$space.2",
		items = "center",
		ds.Button {
			ui.t("settings.mcp.import"),
			tone = "ghost",
			size = "sm",
			busy = importing,
			on_click = import,
		},
		ds.Button {
			ui.t("settings.mcp.add"),
			size = "sm",
			on_click = function()
				problem:set("")
				view:set("kinds")
			end,
		},
	}
	return ds.Settings.Page {
		title = ui.t("settings.mcp.title"),
		description = ui.t("settings.mcp.description"),
		ui.show(function(): boolean
			return problem:get() ~= ""
		end, ds.Callout {
			tone = "danger",
			title = ui.t("settings.mcp.couldnt") :: any,
			body = function(): string
				return problem:get()
			end,
			on_dismiss = function()
				problem:set("")
			end,
		}),
		search.anchor("mcp", ds.Settings.Section { title = ui.t("settings.mcp.section"), trail = actions, ui.presence(list_kind, list_body, FADE) }),
	}
end

-- The way back to the list from a page under it: a quiet link led by a
-- chevron over the title (Providers' pages have the same).
local function back(): Node
	return ui.row {
		self = "start",
		gap = "$space.1",
		items = "center",
		cursor = "pointer",
		role = "button",
		focusable = true,
		label = ui.t("settings.providers.add.back", {
			page = function(): string
				return ui.t("settings.mcp.title"):get()
			end,
		}),
		color = "$text.tertiary",
		hover = { color = "$text.primary" },
		on_click = to_list,
		ds.Icon { name = "alt-arrow-left", size = 14 },
		ui.text { ui.t("settings.mcp.title"), text_size = "$font.size.sm", line_height = "$font.line.sm" },
	}
end

local function sub_page(page: Node): Node
	return ui.column {
		w_full = true,
		self = "center",
		-- (A theme number, read as it is built: max_w takes points.)
		max_w = ui.theme.get("zeron.settings.measure") :: number?,
		gap = "$space.4",
		back(),
		page,
	}
end

local function kind_lead(kind: string): Node
	return ui.row {
		w = 28,
		h = 28,
		shrink = 0,
		items = "center",
		justify = "center",
		rounded = "$radius.lg",
		bg = "$zeron.secondary.bg",
		color = "$text.secondary",
		ds.Icon { name = (KIND_ICON[kind] or "terminal") :: any, size = 16 },
	}
end

-- Add server: which kind. Each row leads to its editor.
local function kinds_page(): Node
	local rows = {}
	for _, kind in KINDS do
		table.insert(
			rows,
			ds.Settings.Row {
				label = ui.t(KIND_KEY[kind]),
				description = ui.t(BLURB_KEY[kind]),
				lead = kind_lead(kind),
				on_click = function()
					add(kind)
				end,
			}
		)
	end
	hold_keys()
	return sub_page(ds.Settings.Page {
		title = ui.t("settings.mcp.new.title"),
		description = ui.t("settings.mcp.new.description"),
		ds.Settings.Group(rows :: any),
	})
end

-- A server's editor: a new one of `kind`, or the server `id` as it is. Its
-- fields are its own states, gone as it closes: what's typed for a secret
-- lives nowhere else until Save hands it to the host.
local Editor = ui.component(function(props: { id: string?, kind: string }): Node
	local kind = props.kind
	local was: mcp.Server? = if props.id then mcp.find(props.id) else nil
	local name = ui.use_state(if was then was.name else "")
	local command = ui.use_state(if was then was.command or "" else "")
	local args = ui.use_state(if was then table.concat(was.args, "\n") else "")
	local cwd = ui.use_state(if was then was.cwd or "" else "")
	local url = ui.use_state(if was then was.url or "" else "")
	local transport = ui.use_state(if was then was.transport else "streamable-http")
	-- The secrets: always blank as it opens (the engine never says them).
	local env = ui.use_state("")
	local headers = ui.use_state("")
	local bearer = ui.use_state("")
	local busy = ui.use_state(false)
	local why = ui.use_state("")

	local function filled(s: State<string>): boolean
		return string.match(s:get(), "%S") ~= nil
	end
	local function ready(): boolean
		return filled(name) and (if kind == "local" then filled(command) else filled(url)) and not busy:get()
	end
	local function save()
		if not ready() then
			return
		end
		busy:set(true)
		why:set("")
		local draft: mcp.Draft = {
			id = props.id,
			kind = kind,
			-- (As it stands: editing a server that's off leaves it off.)
			enabled = if was then was.enabled else nil,
			name = name:peek(),
		}
		if kind == "local" then
			draft.command = command:peek()
			draft.args = args:peek()
			draft.cwd = cwd:peek()
			draft.env = env:peek()
		else
			draft.url = url:peek()
			draft.transport = transport:peek()
			draft.headers = headers:peek()
			if kind == "network" then
				draft.bearer = bearer:peek()
			end
		end
		mcp.save(draft, function(server: mcp.Server)
			ui.batch(function()
				env:set("")
				headers:set("")
				bearer:set("")
				busy:set(false)
			end)
			to_list()
			if answers(server) then
				refresh(server.id)
			end
		end, function(word: string)
			ui.batch(function()
				busy:set(false)
				why:set(M.why(word))
			end)
		end)
	end
	-- Enter in a one-line field saves (never a blur: a secret half typed
	-- stays where it is until Save is meant).
	local function on_enter(e: any): boolean
		if e.key == "Enter" and not (e.shift or e.alt) then
			save()
			return true
		end
		return false
	end
	local function saved(names: { string }, otherwise: string): string | Message
		return if #names > 0 then ui.t("settings.mcp.editor.saved_names", { names = table.concat(names, ", ") }) else otherwise
	end

	local rows: { any } = {
		ds.Settings.Row {
			label = ui.t("settings.mcp.editor.name"),
			control = ds.TextField {
				value = name,
				name = ui.t("settings.mcp.editor.name"),
				placeholder = ui.t("settings.mcp.editor.name_placeholder"),
				w = 280,
				autofocus = true,
				on_key = on_enter,
			},
		},
	}
	if kind == "local" then
		table.insert(
			rows,
			ds.Settings.Row {
				label = ui.t("settings.mcp.editor.command"),
				description = ui.t("settings.mcp.editor.command_hint"),
				control = ds.TextField { value = command, name = ui.t("settings.mcp.editor.command"), placeholder = "npx", w = 280, on_key = on_enter },
			}
		)
		table.insert(
			rows,
			ds.Settings.Row {
				label = ui.t("settings.mcp.editor.args"),
				description = ui.t("settings.mcp.editor.args_hint"),
				stacked = true,
				control = ds.TextArea {
					value = args,
					name = ui.t("settings.mcp.editor.args"),
					placeholder = if was then ui.t("settings.mcp.editor.args_placeholder") else "-y\n@modelcontextprotocol/server-github",
					mono = true,
					rows = 2,
					max_rows = 8,
					w_full = true,
					on_submit = save,
				},
			}
		)
		table.insert(
			rows,
			ds.Settings.Row {
				label = ui.t("settings.mcp.editor.cwd"),
				description = ui.t("settings.mcp.editor.cwd_hint"),
				control = ds.TextField {
					value = cwd,
					name = ui.t("settings.mcp.editor.cwd"),
					placeholder = if was then ui.t("settings.mcp.editor.cwd_placeholder") else "/path/to/project",
					w = 280,
					on_key = on_enter,
				},
			}
		)
		table.insert(
			rows,
			ds.Settings.Row {
				label = ui.t("settings.mcp.editor.env"),
				description = ui.t("settings.mcp.editor.env_hint"),
				stacked = true,
				control = ds.TextArea {
					value = env,
					name = ui.t("settings.mcp.editor.env"),
					placeholder = saved(if was then was.env_names else {}, "TOKEN=…"),
					mono = true,
					rows = 2,
					max_rows = 8,
					w_full = true,
					on_submit = save,
				},
			}
		)
	else
		table.insert(
			rows,
			ds.Settings.Row {
				label = ui.t("settings.mcp.editor.url"),
				stacked = true,
				control = ds.TextField {
					value = url,
					name = ui.t("settings.mcp.editor.url"),
					placeholder = if was then "https://…" else "https://mcp.example.com/mcp",
					inputmode = "url",
					w_full = true,
					on_key = on_enter,
				},
			}
		)
		table.insert(
			rows,
			ds.Settings.Row {
				label = ui.t("settings.mcp.editor.transport"),
				control = ds.Select {
					value = transport,
					name = ui.t("settings.mcp.editor.transport"),
					size = "sm",
					w = 200,
					options = function(): { any }
						return {
							{ value = "streamable-http", label = ui.t("settings.mcp.editor.transport_http"):get() },
							{ value = "sse", label = ui.t("settings.mcp.editor.transport_sse"):get() },
						}
					end,
				},
			}
		)
		table.insert(
			rows,
			ds.Settings.Row {
				label = ui.t("settings.mcp.editor.headers"),
				description = ui.t("settings.mcp.editor.headers_hint"),
				stacked = true,
				control = ds.TextArea {
					value = headers,
					name = ui.t("settings.mcp.editor.headers"),
					placeholder = saved(if was then was.header_names else {}, "X-Api-Key: …"),
					mono = true,
					rows = 2,
					max_rows = 8,
					w_full = true,
					on_submit = save,
				},
			}
		)
		if kind == "network" then
			table.insert(
				rows,
				ds.Settings.Row {
					label = ui.t("settings.mcp.editor.bearer"),
					description = ui.t("settings.mcp.editor.bearer_hint"),
					control = ds.TextField {
						value = bearer,
						name = ui.t("settings.mcp.editor.bearer"),
						placeholder = if was and was.has_bearer then ui.t("settings.mcp.editor.saved") else ui.t("settings.mcp.editor.bearer_placeholder"),
						password = true,
						w = 280,
						on_key = on_enter,
					},
				}
			)
		end
	end

	return sub_page(ds.Settings.Page {
		title = ui.t(if was then "settings.mcp.editor.edit_title" else "settings.mcp.editor.new_title", { kind = kind }),
		ds.Settings.Group(rows :: any),
		ui.show(function(): boolean
			return why:get() ~= ""
		end, ds.Callout {
			tone = "danger",
			title = ui.t("settings.mcp.editor.couldnt_save") :: any,
			body = function(): string
				return why:get()
			end,
		}),
		ui.row {
			w_full = true,
			justify = "end",
			gap = "$space.2",
			ds.Button { ui.t("common.cancel"), tone = "ghost", on_click = to_list },
			ds.Button {
				ui.t("common.save"),
				disabled = function(): boolean
					return not ready()
				end,
				busy = busy,
				on_click = save,
			},
		},
	})
end)

function M.view(): Node
	visits.once(M.ID, function()
		-- (A visit starts at the list, whatever was open when the last ended.)
		view:set("list")
		mcp.load()
	end)
	return ui.column {
		ref = root,
		w_full = true,
		items = "center",
		focusable = true,
		focus = { outline = 0 },
		-- Escape closes the editor or the kinds first; from the list it's
		-- Settings' own (back to the chats).
		on_key = function(e: any): boolean
			if e.key == "Escape" and view:peek() ~= "list" then
				to_list()
				return true
			end
			return false
		end,
		ui.presence(function(): string
			return view:get()
		end, function(shown: string): Node
			if shown == "kinds" then
				return kinds_page()
			elseif shown == "editor" then
				local e = editing:peek()
				return Editor { id = e.id, kind = e.kind }
			end
			return list_page()
		end, FADE),
		ds.Dialog {
			open = removing_open,
			title = (function(): string
				return ui.t("settings.mcp.remove_title", { name = removing_name:get() }):get()
			end) :: any,
			body = ui.t("settings.mcp.remove_body"),
			tone = "danger",
			size = "sm",
			confirm = {
				label = ui.t("settings.mcp.remove_confirm"),
				keep_open = true,
				busy = function(): boolean
					return removing_busy:get()
				end,
				on_click = remove,
			},
		},
	}
end

return M
