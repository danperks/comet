-- Forge: Settings → Devices, a computer's ⋯ (the `desktop-remote-control`
-- patch): "Remote control" opens its desktop in a window of its own, and,
-- once a display is remembered for it, "Forget display" has remote control
-- ask again. Not a phone's or a Cloud machine's: they have no desktop to
-- show.
--
--   rows.group(device, close)   the rows, for the device's menu (nothing
--                               where there are none); `close` shuts it

local Menu = require("@ds/menu")
local locale = require("@ds/locale")
local toast = require("@ds/toast")
local sessions = require("@account/sessions")
local remote = require("@account/remote")

local M = {}

-- A refusal said (a template in preview says its own words).
local function say(title: string): (err: any) -> ()
	return function(err: any)
		local why = err and err.message
		toast.show { title = ui.t(title):get(), body = if type(why) == "string" and why:find(" ", 1, true) then why else nil, tone = "danger" }
	end
end

function M.open(device: sessions.Device)
	remote.open(device):after(nil, say("screen.remote.couldnt_open"))
end

function M.group(d: State<sessions.Device>, close: () -> ()): Node
	local id = d:peek().id
	return ui.show(
		function(): boolean
			return remote.shows(d:get())
		end,
		ui.column {
			w_full = true,
			Menu.Rule {},
			Menu.Group {
				Menu.Row {
					icon = "monitor",
					label = locale.s("screen.remote.open"),
					on_click = function()
						close()
						M.open(d:peek())
					end,
				},
				ui.show(function(): boolean
					return remote.remembered(id) ~= nil
				end, Menu.Row {
					icon = "restart",
					label = locale.s("screen.remote.forget"),
					description = locale.s("screen.remote.forget_hint"),
					on_click = function()
						close()
						remote.forget(id):after(nil, say("screen.remote.couldnt_forget"))
					end,
				}),
			},
		}
	)
end

return M
