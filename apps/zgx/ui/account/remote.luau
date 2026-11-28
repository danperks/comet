-- Forge: remote control's calls to the host (src/screen_share/remote.rs),
-- through one place, so a fixture can answer them as the host would
-- (ui/remote_stub.luau). The `desktop-remote-control` patch.
--
-- Two sides. The main window opens a device's window and forgets its
-- remembered display; the remote control window (ui/remote_control.luau, a
-- host of its own) is told its share as it stands and answers for it.

local M = {}

-- The window's one view (account/screen's `view`, `picture`, `input`).
M.VIEW = "remote"

export type Device = { id: string, name: string, here: boolean? }

-- A device a desktop can be shown from: one of your computers (not a phone,
-- not a Cloud session's machine).
function M.shows(device: { platform: string, cloud: boolean? }): boolean
	return not device.cloud and device.platform ~= "cloud" and device.platform ~= "ios" and device.platform ~= "android"
end

-- The main window's --------------------------------------------------------

local choices = ui.shared("fork.remote.choices", {} :: { [string]: string })

-- The display remembered for a device ("mirror", "mirrorFitted",
-- "newDisplay"; tracked), or
-- nil: remote control asks.
function M.remembered(device: string): string?
	return choices:get()[device]
end

-- That device's remote control window, made or brought forward. A promise;
-- refused to a template still in preview, with its words.
function M.open(device: Device): any
	return ui.call("fork.remote.open", { device = device.id, name = device.name, here = device.here == true })
end

-- Its remembered display forgotten: remote control asks again. A promise.
function M.forget(device: string): any
	return ui.call("fork.remote.forget", { device = device })
end

-- The remote control window's ----------------------------------------------

-- The share as the window's host tells it:
--   phase       "listing" | "choosing" | "sharing" | "unavailable" | "ended"
--   note, words why there is no picture (as a view's: screen.note.<code>)
--   choice      the display shown ("mirror", "mirrorFitted", "newDisplay"),
--               once chosen
--   choices     what this host can show, in the prompt's order
--   can_choose  the toolbar may switch between them
--   several     mirroring one of several monitors: "Next display"
export type Session = {
	device: string,
	name: string,
	phase: string,
	note: string?,
	words: string?,
	choice: string?,
	choices: { string },
	can_choose: boolean,
	several: boolean,
}

local session = ui.shared("fork.remote", nil :: Session?)

function M.session(): Session?
	return session:get()
end

-- The prompt's answer, remembered for this device or not.
function M.choose(choice: string, remember: boolean)
	ui.invoke("fork.remote.choose", { choice = choice, remember = remember })
end

-- The toolbar's: another kind of display.
function M.switch(choice: string)
	ui.invoke("fork.remote.switch", { choice = choice })
end

function M.next_display()
	ui.invoke("fork.remote.next_display")
end

function M.reconnect()
	ui.invoke("fork.remote.reconnect")
end

-- The stage's size, as it changes; and (`fit`) held still, so a display the
-- host made refits to it.
function M.stage(w: number, h: number)
	ui.invoke("fork.remote.stage", { w = w, h = h })
end

function M.fit()
	ui.invoke("fork.remote.fit")
end

-- The share ended and the window closed.
function M.disconnect()
	ui.invoke("fork.remote.disconnect")
end

-- Full screen, entered or left.
function M.full_screen(on: boolean)
	ui.invoke("window.full_screen", on)
end

return M
