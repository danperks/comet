-- Settings → Devices → "Pair a phone", on a self-hosted server with no
-- sign-in (`AUTH_MODE=none`): the code the Zeron iPhone app's "Self-hosted
-- server" scans to join the server this Zeron syncs through, with the
-- server's address beside it and a way to copy it. The old desktop app's
-- card (crates/ui settings/pairing.rs).
--
-- The host answers `account.pairing` (src/pairing.rs) from the engine's
-- fresh look at the server: the address a phone should dial and the code
-- for it, an SVG. Zeron's own servers don't pair this way (`unavailable`):
-- the card isn't there. A server only this computer can reach (`loopback`)
-- gets no code, and the card says how to give it an address a phone can
-- dial. Anything else that goes wrong is a line and a way to ask again.
-- Asked once each time Devices opens.

local ds = require("@ds")
local host = require("@app/screens/settings/host")
local visits = require("@app/screens/settings/visits")

local M = {}

export type Info = {
	url: string,
	origin: string,
	loopback: boolean,
	user_id: string?,
	org_id: string?,
	-- The code's SVG (none on a loopback origin).
	qr: string?,
}
-- "hidden": not answered yet, or a server that doesn't pair this way.
export type Now = { state: "hidden" | "ready" | "failed", info: Info? }

M.now = ui.state("settings_pairing", { state = "hidden" } :: Now)

-- The code's side, in points.
local QR = 176

function M.load()
	host.call("account.pairing"):after(function(info: Info?)
		-- (No answer at all is no card, as a host without the call gives.)
		M.now:set(if info and info.origin then { state = "ready", info = info } else { state = "hidden" })
	end, function(err: any)
		local word = if type(err) == "string" then err else err and err.message
		M.now:set({ state = if word == "unavailable" then "hidden" else "failed" })
	end)
end

local function copy(origin: string)
	ui.clipboard.write(origin)
	ds.toast.show { title = ui.t("settings.pairing.copied"):get(), tone = "success" }
end

local function ready(info: Info): Node
	return ds.Settings.Group {
		ds.Settings.Row {
			label = ui.t("settings.pairing.title"),
			description = if info.loopback
				then ui.t("settings.pairing.loopback", { origin = info.origin })
				else ui.t("settings.pairing.body"),
			-- The server's address, and Copy URL at its end.
			detail = info.origin,
			detail_action = ds.Button {
				ui.t("settings.pairing.copy"),
				tone = "secondary",
				size = "sm",
				on_click = function()
					copy(info.origin)
				end,
			},
			control = if info.qr
				then ui.div {
					id = "pairing-code",
					shrink = 0,
					rounded = "$radius.lg",
					overflow = "hidden",
					ui.svg { code = info.qr, w = QR, h = QR, label = ui.t("settings.pairing.code") },
				}
				else nil,
		},
	}
end

local function failed(): Node
	return ds.Settings.Group {
		ds.Settings.Row {
			label = ui.t("settings.pairing.title"),
			description = ui.t("settings.pairing.failed"),
			control = ds.Button {
				ui.t("common.try_again"),
				tone = "secondary",
				size = "sm",
				on_click = M.load,
			},
		},
	}
end

-- The card, under Devices' list: nothing (no box, no gap) unless the server
-- pairs this way.
function M.card(): Node
	visits.once("pairing", M.load)
	return ui.show(
		function(): boolean
			return M.now:get().state ~= "hidden"
		end,
		ui.presence(function(): string
			local now = M.now:get()
			-- (Keyed by what the code is for, so another address draws another.)
			return if now.state == "ready" and now.info then `ready:{now.info.url}` else now.state
		end, function(kind: string): Node
			local now = M.now:peek()
			if kind == "failed" then
				return failed()
			elseif now.state == "ready" and now.info then
				return ready(now.info)
			end
			return ui.div {}
		end, { w_full = true, enter = { opacity = { 0, 1 }, duration = 120 }, exit = { opacity = 0, duration = 60 }, mode = "wait" })
	)
end

return M
