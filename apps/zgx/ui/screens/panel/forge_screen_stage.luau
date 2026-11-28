-- Forge: where a host's screen shows and is driven from (the `screen-share`
-- patch): the Screen tab's stage, and the remote control window's.
--
-- It draws nothing of its own but its children (the picture, or a line).
-- While its view is live over a link that carries input, the pointer, the
-- wheel and, once clicked, the keyboard over it are the host's
-- (account/screen `input`, src/screen_share/input.rs): positions go as the
-- stage's own with its size, and the host side maps them onto the picture.
--
--   Stage { view = "key", id = "…", on_click = fn?, capture = bool?, … }
--
-- `on_click`: a click while the stage drives nothing (a still: go live).
-- `capture`: shortcuts go to the host too (⌘W, ⌘Q), while the stage has the
-- keyboard. `on_resize`: its size, as it changes. Anything else is the
-- column's own (its look, its children).
--
-- What zgx gives a script of the pointer and the keys shapes three things:
-- the secondary and middle buttons come as whole clicks, so the host gets
-- them down and up where they clicked (no drag with either); a key let go
-- comes by its name alone (the host side keeps what went down); and a
-- modifier pressed alone reaches no key handler, so `ui.modifiers` is
-- followed while the stage has the keyboard.

local screen = require("@account/screen")

-- (`children`: a component is handed its children twice, there and by place.)
local OWN = { view = true, on_click = true, capture = true, on_resize = true, focus_now = true, children = true }

return ui.component(function(props: { [any]: any }): Node
	local key = props.view :: string
	local size = { w = 0, h = 0 }
	local stage: Element? = nil
	local dragging = false
	local focused = ui.use_state(false)
	local function controlling(): boolean
		local v = screen.view(key)
		return v ~= nil and v.controllable
	end
	local function send(kind: string, e: any, more: { [string]: any }?)
		local event: { [string]: any } = more or {}
		event.kind = kind
		if e then
			event.x, event.y = e.local_x, e.local_y
		end
		event.w, event.h = size.w, size.h
		screen.input(key, event)
	end
	local held = ui.modifiers
	ui.effect(function()
		local now = { shift = held.shift:get(), ctrl = held.control:get(), alt = held.alt:get(), meta = held.meta:get() }
		if focused:get() and controlling() then
			send("modifiers", nil, now)
		end
	end)

	local node: { [any]: any } = {
		focusable = true,
		focus = { outline = 0 },
		capture_keys = props.capture == true or nil,
		on_mount = function(el: Element)
			stage = el
			if props.focus_now then
				el:focus()
			end
		end,
		on_resize = function(s: { w: number, h: number })
			size = s
			if props.on_resize then
				props.on_resize(s)
			end
		end,
		on_click = function()
			if props.on_click and not controlling() then
				props.on_click()
			end
		end,
		on_press = function(e: any)
			if not controlling() then
				return
			end
			-- The keyboard follows the first click, as on a desktop.
			if stage then
				stage:focus()
			end
			dragging = true
			send("down", e, { button = "left" })
		end,
		on_release = function(e: any)
			if dragging then
				dragging = false
				send("up", e, { button = "left" })
			end
		end,
		on_pointer_move = function(e: any)
			if controlling() then
				send("move", e, { held = dragging })
			end
		end,
		on_wheel = function(e: any): boolean
			if not controlling() then
				return false
			end
			send("wheel", e, { dx = e.dx, dy = e.dy })
			return true
		end,
		on_aux_click = function(e: any)
			if controlling() and e.button == "middle" then
				send("click", e, { button = "middle" })
			end
		end,
		-- The secondary button: the host's menu, never one of ours.
		context_menu = function(e: any): { Node }?
			if controlling() then
				send("click", e, { button = "right" })
			end
			return nil
		end,
		on_focus = function()
			focused:set(true)
		end,
		on_blur = function()
			focused:set(false)
			-- The keyboard went elsewhere mid-chord: the host lets go of
			-- what it holds.
			send("blur", nil)
		end,
		on_key = function(e: any): boolean
			if not controlling() then
				return false
			end
			send("key", nil, { code = e.code, name = e.key, shift = e.shift, ctrl = e.ctrl, alt = e.alt, meta = e.meta })
			return true
		end,
		on_key_up = function(name: string)
			if controlling() then
				send("key_up", nil, { name = name })
			end
		end,
	}
	for name, value in props do
		if not OWN[name] then
			node[name] = value
		end
	end
	return ui.column(node)
end)
