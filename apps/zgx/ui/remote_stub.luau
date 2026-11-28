-- Forge: remote control's host calls (account/remote), answered here as the
-- host would (no engine, no second window in a test host). ui/screen_stub
-- requires it, so the shell's fixture and the window's
-- (ui/remote_control_fixture.luau) both have it; the tests drive it
-- (tests/remote_control.test.luau).
--
-- What was asked, in order, is `remote_stub_calls` ("name" or "name:detail"
-- each). The window's share is `remote_stub_session`, its view one of
-- ui/screen_stub's (`screen_stub.frame`, `screen_stub.watch_only` reach it
-- as they do a Screen tab's). `ui.command`s:
--   remote_stub.listed          the host has a monitor and can make a display:
--                               the prompt
--   remote_stub.listed_fitted   … and can fit a mirror to the window
--   remote_stub.mirrors         the host can only mirror: it starts
--   remote_stub.unavailable_<note>  the host can't be shown, and why
--   remote_stub.several         it has several monitors
--   remote_stub.display         the host made a display for the share
--   remote_stub.link_<quality>  the link measured (good, fair, poor)
--   remote_stub.ended           the host ended the share
--   remote_stub.failed          the share failed, in the transport's words
--   remote_stub.remember_box    a display is remembered for devbox

local remote = require("@account/remote")
local screen = require("@account/screen") :: any

local calls = ui.state("remote_stub_calls", {} :: { string })
local choices = ui.state("remote_stub_choices", {} :: { [string]: string })
local session = ui.state("remote_stub_session", {
	device = "mini",
	name = "Studio Mini",
	phase = "listing",
	choices = {},
	can_choose = false,
	several = false,
} :: any)
local stage = ui.state("remote_stub_stage", "")

local function settled(value: any): any
	local p = { done = true, value = value }
	function p.after(_self: any, ok: ((any) -> ())?)
		if ok then
			ok(value)
		end
	end
	return p
end

local function change(with: { [string]: any })
	local now = table.clone(session:peek())
	for name, value in with do
		now[name] = value
	end
	session:set(now)
end
-- (ui/screen_stub keeps the views: the window's is `remote.VIEW`.)
local function show(view: any?)
	screen.stub_put(remote.VIEW, view)
end
local function alter(with: { [string]: any })
	local view = screen.stub_view(remote.VIEW)
	if view then
		view = table.clone(view)
		for name, value in with do
			view[name] = value
		end
		show(view)
	end
end
-- A share started: asked for, the host not reached yet.
local function start(choice: string)
	local s = session:peek()
	change { phase = "sharing", choice = choice, can_choose = #s.choices > 1 }
	show { phase = "streaming", picture = false, live = false, linking = true, controllable = false }
end

local stub = remote :: any
stub.remembered = function(device: string): string?
	return choices:get()[device]
end
stub.open = function(device: remote.Device): any
	calls:push(`open:{device.id}`)
	return settled(nil)
end
stub.forget = function(device: string): any
	calls:push(`forget:{device}`)
	choices:set_key(device, nil)
	return settled(nil)
end
stub.session = function(): any
	return session:get()
end
stub.choose = function(choice: string, remember: boolean)
	calls:push(`choose:{choice}:{tostring(remember)}`)
	if session:peek().phase == "choosing" then
		start(choice)
	end
end
stub.switch = function(choice: string)
	calls:push(`switch:{choice}`)
	start(choice)
end
stub.next_display = function()
	calls:push("next_display")
end
stub.reconnect = function()
	calls:push("reconnect")
	start(session:peek().choice or "mirror")
end
stub.stage = function(w: number, h: number)
	stage:set(`{math.round(w)}x{math.round(h)}`)
end
stub.fit = function()
	-- (As the host: only a display it made is refitted.)
	local view = screen.stub_view(remote.VIEW)
	if view and view.display then
		calls:push(`fit:{stage:peek()}`)
	end
end
stub.disconnect = function()
	calls:push("disconnect")
	show(nil)
end
stub.full_screen = function(on: boolean)
	calls:push(`full_screen:{tostring(on)}`)
end

ui.command {
	id = "remote_stub.listed",
	title = "The host has a monitor and can make a display",
	run = function()
		change { phase = "choosing", choices = { "mirror", "newDisplay" } }
	end,
}
ui.command {
	id = "remote_stub.listed_fitted",
	title = "The host can also fit a mirror to the window",
	run = function()
		change { phase = "choosing", choices = { "mirror", "mirrorFitted", "newDisplay" } }
	end,
}
ui.command {
	id = "remote_stub.mirrors",
	title = "The host can only mirror",
	run = function()
		change { choices = { "mirror", "newDisplay" } }
		start("mirror")
		change { can_choose = false }
	end,
}
for _, note in { "sharing_off", "outdated", "permission_host", "no_display", "starting" } do
	ui.command {
		id = `remote_stub.unavailable_{note}`,
		title = `The host can't be shown: {note}`,
		run = function()
			change { phase = "unavailable", note = note }
		end,
	}
end
ui.command {
	id = "remote_stub.several",
	title = "The host has several monitors",
	run = function()
		change { several = true }
	end,
}
ui.command {
	id = "remote_stub.display",
	title = "The host made a display for the share",
	run = function()
		alter { display = { width = 1280, height = 764, scale = 2 } }
	end,
}
for _, quality in { "good", "fair", "poor" } do
	ui.command {
		id = `remote_stub.link_{quality}`,
		title = `The link measures {quality}`,
		run = function()
			alter { link = { rttMicros = if quality == "good" then 12000 elseif quality == "fair" then 80000 else 300000, framesComplete = 60, framesDropped = 0, quality = quality } }
		end,
	}
end
ui.command {
	id = "remote_stub.ended",
	title = "The host ended the share",
	run = function()
		change { phase = "ended", can_choose = false, several = false }
		show { phase = "unavailable", note = "stream_ended", picture = false, live = false, linking = false, controllable = false, failure = { note = "stream_ended" } }
	end,
}
ui.command {
	id = "remote_stub.failed",
	title = "The share failed",
	run = function()
		show {
			phase = "unavailable",
			note = "stream_ended",
			picture = false,
			live = false,
			linking = false,
			controllable = false,
			failure = { note = "words", words = "no private-network route to this screen" },
		}
	end,
}
ui.command {
	id = "remote_stub.remember_box",
	title = "A display is remembered for devbox",
	run = function()
		choices:set_key("box", "newDisplay")
	end,
}

return {}
