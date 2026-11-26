-- Forge (cursor-source, cursor-cli-login): Cursor's own settings, in the
-- agent's settings dialog on Settings → Providers (providers.luau), for the
-- device the page shows (account/forge_cursor, src/forge_cursor.rs). The
-- GPUI app's crates/ui/src/settings/{cursor_source,cursor_cli_login}.rs.
--
-- Source: which of the device's two ways of running Cursor its new chats
-- start on, the pinned Cursor SDK or its `cursor-agent` CLI (a chat keeps
-- the one it started on). Shown once the device answers; held, and said so,
-- where the device's ZERON_CURSOR_SOURCE decides it.
--
-- CLI sign-in: whether that device's `cursor-agent` is signed in, and a
-- Sign in that runs its login there while the page opens here. Shown once
-- the device says how it stands.

local ds = require("@ds")
local cursor = require("@account/forge_cursor")
local toast = require("@ds/toast")

local M = {}

-- The agent these are the settings of.
M.HARNESS = "cursor"

-- For the page's search (providers.luau lists them with its own rows).
function M.search_rows(section: any): { any }
	return {
		{
			key = "forge_cursor_source",
			title = ui.t("settings.providers.forge_cursor.source.label"),
			section = section,
			terms = ui.t("settings.providers.forge_cursor.source.terms"),
		},
		{
			key = "forge_cursor_cli",
			title = ui.t("settings.providers.forge_cursor.cli.section"),
			section = section,
			terms = ui.t("settings.providers.forge_cursor.cli.terms"),
		},
	}
end

export type Props = {
	-- The agent whose settings are open (its id), if any.
	agent: () -> string?,
	-- The device the page shows: nil for this one.
	device: () -> string?,
	-- Its name, as the page says it.
	device_name: () -> string,
	-- Whether the dialog is open.
	open: () -> boolean,
}

local function t(key: string, args: { [string]: any }?): string
	return ui.t(`settings.providers.forge_cursor.{key}`, args):get()
end

-- (In the locale shown: read where they're drawn.)
local function SOURCES(): { any }
	return {
		{ value = "cli", label = t("source.cli") },
		{ value = "sdk", label = t("source.sdk") },
	}
end

function M.section(props: Props): Node
	local function asking(): boolean
		return props.open() and props.agent() == M.HARNESS
	end
	-- Shown from when the dialog opens on Cursor until it opens on another
	-- agent: there while it closes, as the rows over it are.
	local shown = ui.state("settings_forge_cursor_shown", false)
	ui.effect(function()
		local agent = props.agent()
		if agent and agent ~= "" then
			shown:set(agent == M.HARNESS)
		end
	end)
	-- Asked as the dialog opens on Cursor, and again for another device:
	-- not for every change to the agents' list.
	local asked: string? = nil
	ui.effect(function()
		local want = if asking() then (props.device() or "") else nil
		if want == asked then
			return
		end
		asked = want
		if want then
			local device = props.device()
			cursor.load_source(device)
			cursor.load_cli(device)
		end
	end)

	local function source(): cursor.Source?
		return cursor.source(props.device())
	end
	local chosen = ui.state("settings_forge_cursor_source", "cli")
	ui.effect(function()
		local s = source()
		if s and s.source ~= chosen:peek() then
			chosen:set(s.source)
		end
	end)
	local function held(): boolean
		local s = source()
		return s ~= nil and s.overridden
	end

	local function cli(): cursor.Cli
		return cursor.cli(props.device())
	end
	local function status(): cursor.Status?
		return cli().status
	end
	-- Signed in as someone, and nothing wrong to say in its place: the row
	-- that names them (an address, hidden as addresses are).
	local function named(): boolean
		local c = cli()
		local s = c.status
		return s ~= nil and c.error == nil and s.installed and s.signed_in and s.email ~= nil
	end
	local function summary(): string
		local c = cli()
		local s = c.status
		if c.error == "not_installed" or (s ~= nil and c.error == nil and not s.installed) then
			return t("cli.not_installed", { device = props.device_name() })
		elseif c.error == "no_link" then
			return t("cli.no_link")
		elseif c.error == "offline" then
			return t("cli.offline", { device = props.device_name() })
		elseif c.error then
			return t("cli.failed")
		elseif not s then
			return ""
		elseif s.signed_in then
			return t("cli.signed_in")
		elseif c.starting then
			return t("cli.starting")
		elseif s.pending then
			return t("cli.waiting")
		end
		return t("cli.signed_out")
	end
	local function sign_in()
		cursor.sign_in(props.device())
	end
	-- Sign in (again, or its page again): nothing to press where there's no
	-- CLI, or while one sign-in is being started.
	local function can_sign_in(): boolean
		local c = cli()
		return c.status ~= nil and c.status.installed and not c.starting
	end
	local function signed_in(): boolean
		local s = status()
		return s ~= nil and s.signed_in
	end
	local function action(): Node
		return ui.row {
			shrink = 0,
			ui.show(function(): boolean
				return can_sign_in() and signed_in()
			end, ds.Button { ui.t("settings.providers.forge_cursor.cli.sign_in_again"), tone = "secondary", size = "sm", on_click = sign_in }),
			ui.show(
				function(): boolean
					return can_sign_in() and not signed_in()
				end,
				ds.Button {
					function(): string
						local s = status()
						return if s and s.pending then t("cli.reopen") else t("cli.sign_in")
					end,
					tone = "primary",
					size = "sm",
					on_click = sign_in,
				}
			),
		}
	end

	return ui.show(
		function(): boolean
			return shown:get()
		end,
		ui.column {
			w_full = true,
			gap = "$space.4",
			ui.show(
				function(): boolean
					return source() ~= nil
				end,
				ds.Settings.Section {
					title = ui.t("settings.providers.forge_cursor.source.section"),
					ds.Settings.Group {
						ds.Settings.Row {
							label = ui.t("settings.providers.forge_cursor.source.label"),
							description = function(): string
								if held() then
									return t("source.overridden", { device = props.device_name() })
								end
								return if chosen:get() == "cli" then t("source.cli_note") else t("source.sdk_note")
							end,
							control = ds.Select {
								value = chosen,
								name = ui.t("settings.providers.forge_cursor.source.label"),
								size = "sm",
								w = 156,
								options = SOURCES,
								disabled = held,
								on_change = function(v: string)
									local was = source()
									cursor.set_source(props.device(), v, function()
										if was then
											chosen:set(was.source)
										end
										toast.show { title = ui.t("settings.engine.couldnt_save"):get(), tone = "danger" }
									end)
								end,
							},
						},
					},
				}
			),
			ui.show(
				function(): boolean
					return status() ~= nil
				end,
				ds.Settings.Section {
					title = ui.t("settings.providers.forge_cursor.cli.section"),
					ds.Settings.Group {
						ui.column {
							w_full = true,
							ui.show(
								named,
								ds.Settings.Row {
									label = "cursor-agent",
									badge = ds.Badge { ui.t("settings.providers.forge_cursor.cli.signed_in_badge"), tone = "success", size = "sm" },
									description = function(): string
										local s = status()
										return if s and s.email then s.email else ""
									end,
									private_description = true,
									truncate = true,
									control = action(),
								}
							),
							ui.show(function(): boolean
								return not named()
							end, ds.Settings.Row {
								label = "cursor-agent",
								description = summary,
								control = action(),
							}),
						},
					},
				}
			),
		}
	)
end

return M
