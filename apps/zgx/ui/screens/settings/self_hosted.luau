-- Settings → Account on a self-hosted server with no sign-in
-- (`auth.open_edge`: `AUTH_MODE=none`, docs/SELFHOST.md), in Profile's
-- place (id `profile`: the sidebar foot's you opens it). There is no Zeron
-- account behind it, so none of Profile's rows apply (a photo, a name, a
-- username and its card, signing out, deleting the account): it says
-- where the server is and who this Zeron is on it, the server's one user
-- in its one organization, as its engine was told by the server.

local ds = require("@ds")
local auth = require("@account/auth")
local search = require("@app/screens/settings/search")

local M = {}

M.ID = "profile"
M.TITLE = "Account"

-- What the search finds here, in Profile's place (`M.index`, once the
-- account says its server is one of these).
function M.index()
	search.index(M.ID, ui.t("settings.profile.title"), ui.t("settings.self_hosted.terms"), {
		{ key = "server", title = ui.t("settings.self_hosted.server.label"), terms = ui.t("settings.self_hosted.server.terms") },
		{ key = "identity", title = ui.t("settings.self_hosted.user.label"), terms = ui.t("settings.self_hosted.user.terms") },
	})
end

local function copy_server()
	ui.clipboard.write(auth.edge:peek() or "")
	ds.toast.show { title = ui.t("settings.pairing.copied"):get(), tone = "success" }
end

function M.view(): Node
	return ui.column {
		w_full = true,
		items = "center",
		ds.Settings.Page {
			title = ui.t("settings.profile.title"),
			description = ui.t("settings.self_hosted.description"),
			search.anchor(
				"server",
				ds.Settings.Section {
					ds.Settings.Group {
						ds.Settings.Row {
							label = ui.t("settings.self_hosted.server.label"),
							description = function(): string
								return auth.edge:get() or ""
							end,
							icon = "remote-server",
							truncate = true,
							control = ds.Button {
								ui.t("settings.pairing.copy"),
								tone = "secondary",
								size = "sm",
								on_click = copy_server,
							},
						},
					},
				}
			),
			search.anchor(
				"identity",
				ds.Settings.Section {
					description = ui.t("settings.self_hosted.note"),
					ds.Settings.Group {
						ds.Settings.Row {
							label = ui.t("settings.self_hosted.user.label"),
							description = function(): string
								local u = auth.user:get()
								return if u then u.id else ""
							end,
							icon = "user-rounded",
							truncate = true,
						},
						ds.Settings.Row {
							label = ui.t("settings.self_hosted.org.label"),
							description = function(): string
								return (auth.account:get() :: auth.Account).organization_id or ""
							end,
							icon = "users-group-rounded",
							truncate = true,
						},
					},
				}
			),
		},
	}
end

return M
