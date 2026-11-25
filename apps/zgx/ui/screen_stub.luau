-- Forge: screen sharing's host calls (account/screen), answered here as the
-- host would (no engine in a test host). ui/settings_stub.luau requires it,
-- so Settings → Devices builds headless; the tests drive it
-- (tests/screen_share_settings.test.luau).
--
-- What was asked, in order, is `screen_stub_calls` ("name" or "name:detail"
-- each). `ui.command`s change what it answers:
--   screen_stub.refuse_next   the next change is refused ("failed")
--   screen_stub.offline       the engine can't be asked from now on
--   screen_stub.online        … and can again

local screen = require("@account/screen")

local calls = ui.state("screen_stub_calls", {} :: { string })
local refuse = ui.state("screen_stub_refuse", false)
local offline = ui.state("screen_stub_offline", false)
-- What the engine keeps: off until someone turns it on.
local allow = ui.state("screen_stub_allow", false)

local function settled(value: any, word: string?): any
	local p = { done = true, value = if word then nil else value, error = if word then { message = word } else nil }
	function p.after(_self: any, ok: ((any) -> ())?, bad: ((any) -> ())?)
		if word then
			if bad then
				bad({ message = word })
			end
		elseif ok then
			ok(value)
		end
	end
	return p
end

local stub = screen :: any
stub.sharing = function(): any
	calls:push("sharing")
	if offline:peek() then
		return settled(nil, "offline")
	end
	return settled(allow:peek())
end
stub.set_sharing = function(on: boolean): any
	calls:push(`set_sharing:{tostring(on)}`)
	if offline:peek() then
		return settled(nil, "offline")
	end
	if refuse:peek() then
		refuse:set(false)
		return settled(nil, "failed")
	end
	allow:set(on)
	return settled(on)
end

-- A host's screen, seen from here: each view as the host would keep it
-- (`screen_stub_views`, by key), a grab answered at once with a still (a
-- picture of the fixtures' stands in for it). `ui.command`s:
--   screen_stub.hold_grab     grabs don't answer from now on …
--   screen_stub.land_grab     … until this lands them
--   screen_stub.grab_<note>   grabs fail with that line from now on
--                             (sharing_off, permission, timed_out, …);
--   screen_stub.grab_ok       … and answer again
--   screen_stub.frame         live video reaches every view that asked
--   screen_stub.watch_only    … over a link that carries no input
--   screen_stub.end_stream    the host ends every live view
--   screen_stub.fail_stream   … or its link fails, in the transport's words
-- What the pointer and the keys sent is `screen_stub_inputs`, in order
-- ("kind", "kind:button", "key:code").
local views = ui.state("screen_stub_views", {} :: { [string]: any })
local hold = ui.state("screen_stub_hold", false)
local grab_note = ui.state("screen_stub_grab_note", nil :: string?)
local carries = ui.state("screen_stub_carries", true)
local inputs = ui.state("screen_stub_inputs", {} :: { string })

local function put(key: string, view: any?)
	local all = table.clone(views:peek())
	all[key] = view
	views:set(all)
end
local function each(change: (view: any) -> any?)
	local all = {}
	for key, view in views:peek() do
		all[key] = change(table.clone(view)) or view
	end
	views:set(all)
end
local function still(): any
	return { phase = "still", picture = true, live = false, linking = false, controllable = false, width = 1920, height = 1080 }
end

stub.view = function(key: string): any
	return views:get()[key]
end
-- (For ui/remote_stub: the remote control window's view, kept here.)
stub.stub_view = function(key: string): any
	return views:peek()[key]
end
stub.stub_put = put
stub.picture = function(_key: string): string
	return "assets/pictures/wide.png"
end
stub.open = function(key: string, device: string?): any
	if offline:peek() then
		calls:push(`open:{device or "here"}:offline`)
		return settled(nil, "offline")
	end
	-- (Asked again in the same visit: nothing more is grabbed.)
	if views:peek()[key] ~= nil then
		return settled(nil)
	end
	calls:push(`open:{device or "here"}`)
	local note = grab_note:peek()
	if note then
		put(key, { phase = "unavailable", note = note, picture = false, live = false, linking = false, controllable = false })
	elseif hold:peek() then
		put(key, { phase = "grabbing", picture = false, live = false, linking = false, controllable = false })
	else
		put(key, still())
	end
	return settled(nil)
end
stub.close = function(key: string)
	if views:peek()[key] ~= nil then
		calls:push("close")
		put(key, nil)
	end
end
stub.toggle_live = function(key: string): any
	local view = views:peek()[key]
	if not view then
		return settled(false)
	end
	if view.phase == "still" then
		calls:push("live:on")
		local now = still()
		now.phase, now.linking = "streaming", true
		put(key, now)
		return settled(true)
	elseif view.phase == "streaming" then
		calls:push("live:off")
		put(key, still())
		return settled(false)
	end
	return settled(false)
end
stub.input = function(_key: string, event: { [string]: any })
	local what = event.kind
	if event.button then
		what ..= `:{event.button}`
	elseif event.code then
		what ..= `:{event.code}`
	elseif event.name then
		what ..= `:{event.name}`
	end
	inputs:push(what)
end

ui.command {
	id = "screen_stub.hold_grab",
	title = "Screen grabs don't answer",
	run = function()
		hold:set(true)
	end,
}
ui.command {
	id = "screen_stub.land_grab",
	title = "The screen grabs waiting land",
	run = function()
		hold:set(false)
		each(function(view: any): any?
			return if view.phase == "grabbing" then still() else nil
		end)
	end,
}
for _, note in { "sharing_off", "outdated", "permission", "timed_out", "unavailable", "permission_host", "no_display" } do
	ui.command {
		id = `screen_stub.grab_{note}`,
		title = `Screen grabs fail: {note}`,
		run = function()
			grab_note:set(note)
		end,
	}
end
ui.command {
	id = "screen_stub.grab_ok",
	title = "Screen grabs answer again",
	run = function()
		grab_note:set(nil)
	end,
}
ui.command {
	id = "screen_stub.watch_only",
	title = "Live screens ride a link that carries no input",
	run = function()
		carries:set(false)
	end,
}
ui.command {
	id = "screen_stub.frame",
	title = "Live video reaches the screens that asked for it",
	run = function()
		each(function(view: any): any?
			if view.phase ~= "streaming" then
				return nil
			end
			view.linking, view.live, view.controllable = false, true, carries:peek()
			-- (One live from its start had no still under it.)
			view.picture = true
			return view
		end)
	end,
}
ui.command {
	id = "screen_stub.end_stream",
	title = "The host ends every live screen",
	run = function()
		each(function(view: any): any?
			if view.phase ~= "streaming" then
				return nil
			end
			local now = still()
			now.failure = { note = "stream_ended" }
			return now
		end)
	end,
}
ui.command {
	id = "screen_stub.fail_stream",
	title = "Every live screen's link fails",
	run = function()
		each(function(view: any): any?
			if view.phase ~= "streaming" then
				return nil
			end
			local now = still()
			now.failure = { note = "words", words = "no private-network route to this screen" }
			return now
		end)
	end,
}

ui.command {
	id = "screen_stub.refuse_next",
	title = "The next change to screen sharing is refused",
	run = function()
		refuse:set(true)
	end,
}
ui.command {
	id = "screen_stub.offline",
	title = "The engine can't be asked about screen sharing",
	run = function()
		offline:set(true)
	end,
}
ui.command {
	id = "screen_stub.online",
	title = "The engine can be asked about screen sharing again",
	run = function()
		offline:set(false)
	end,
}

-- (Remote control's calls, answered the same way, its view one of these.)
require("./remote_stub")

return {}
