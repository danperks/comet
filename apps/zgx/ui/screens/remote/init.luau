-- Forge: the remote control window (the `desktop-remote-control` patch): a
-- slim toolbar over the stage. The old desktop's shell/remote_control.rs.
--
-- The toolbar says who and how it is going (a dot, the device, one line
-- about the connection: the link's quality and round trip once it is
-- measured, and a made display's size), and holds what the window can do:
-- which display to show (where the host has a monitor and can make a
-- display), the next monitor, Reconnect, Capture keys, full screen,
-- Disconnect. The stage is the Screen tab's (screens/panel/
-- forge_screen_stage), live from the start: the prompt, a line, or the
-- host's desktop, driven by the pointer and the keys over it.
--
-- A display the host made follows the stage's size once it has held still
-- (`RESIZE_MS`). With Capture keys on, shortcuts (⌘W, ⌘Q) go to the host
-- while the stage has the keyboard; off, they are this window's again.

local ds = require("@ds")
local screen = require("@account/screen")
local remote = require("@account/remote")
local Stage = require("@screens/panel/forge_screen_stage")

local M = {}

-- A made display is refitted once the stage has held a size this long: a
-- drag-resize passes through hundreds.
M.RESIZE_MS = 350

local VIEW = remote.VIEW

local function session(): remote.Session?
	return remote.session()
end
local function phase(): string
	local s = session()
	return if s then s.phase else "listing"
end
local function view(): any
	return screen.view(VIEW)
end

-- A view's note or failure as a line.
local function line(note: string?, words: string?): string
	if note == "words" then
		return words or ui.t("screen.note.unavailable"):get()
	end
	return ui.t(`screen.note.{note or "unavailable"}`):get()
end

-- The share's own state while the session is sharing: "connecting",
-- "failed", "view_only" or "live".
local function sharing(): string
	local v = view()
	if not v then
		return "connecting"
	end
	if v.phase ~= "streaming" then
		return "failed"
	end
	if not v.live then
		return "connecting"
	end
	return if v.controllable then "live" else "view_only"
end

-- The toolbar's one line about the connection, and its dot's tone.
local function status(): (string, string)
	local now = phase()
	if now == "sharing" then
		local how = sharing()
		if how == "live" then
			local v = view()
			local made = if v.display then ` · {v.display.width}×{v.display.height}` else ""
			local link = v.link
			if link then
				local rtt = if link.rttMicros then ` · {math.floor(link.rttMicros / 1000)} ms` else ""
				local quality = link.quality or "good"
				local tone = if quality == "good" then "success" elseif quality == "fair" then "warning" else "danger"
				return ui.t(`screen.remote.status.{quality}`):get() .. rtt .. made, tone
			end
			return ui.t("screen.remote.status.live"):get() .. made, "success"
		end
		local tone = if how == "failed" then "danger" elseif how == "view_only" then "warning" else "neutral"
		return ui.t(`screen.remote.status.{how}`):get(), tone
	end
	return ui.t(`screen.remote.status.{now}`):get(), if now == "unavailable" then "danger" else "neutral"
end

-- A toolbar segment: a word that is on or off.
local function segment(props: { id: string, label: Message, on: () -> boolean, tooltip: Message?, run: () -> () }): Node
	return ds.Button {
		id = props.id,
		tone = "ghost",
		size = "xs",
		shrink = 0,
		tooltip = if props.tooltip then props.tooltip:get() else nil,
		bg = function(): string?
			return if props.on() then "$zeron.selected.flat.bg" else nil
		end,
		color = function(): string
			return if props.on() then "$text.primary" else "$text.secondary"
		end,
		on_click = props.run,
		props.label,
	}
end

local function toolbar(capture: State<boolean>): Node
	local function full(): boolean
		local window = (ui :: any).window
		return window ~= nil and window.full_screen ~= nil and window.full_screen:get() == true
	end
	local function offers(choice: string): () -> boolean
		return function(): boolean
			local s = session()
			return s ~= nil and table.find(s.choices, choice) ~= nil
		end
	end
	local function is(choice: string): () -> boolean
		return function(): boolean
			local s = session()
			return s ~= nil and s.choice == choice
		end
	end
	return ui.row {
		id = "remote-toolbar",
		shrink = 0,
		w_full = true,
		h = 36,
		px = "$space.3",
		gap = "$space.2",
		items = "center",
		border_sides = { 0, 0, 1, 0 },
		border_color = "$border.subtle",
		ui.div {
			id = "remote-dot",
			w = 7,
			h = 7,
			shrink = 0,
			rounded = "$radius.full",
			bg = function(): string
				local _, tone = status()
				return `$zeron.tone.{tone}.ink`
			end,
		},
		ds.Text {
			id = "remote-name",
			shrink = 0,
			max_w = 220,
			truncate = true,
			style = "caption",
			function(): string
				local s = session()
				return if s then s.name else ""
			end,
		},
		ds.Text {
			id = "remote-status",
			grow = 1,
			min_w = 0,
			truncate = true,
			style = "caption",
			tone = "secondary",
			function(): string
				return (status())
			end,
		},
		ui.show(
			function(): boolean
				local s = session()
				return s ~= nil and s.can_choose
			end,
			ui.row {
				id = "remote-displays",
				shrink = 0,
				items = "center",
				gap = "$zeron.space.hair",
				p = "$zeron.space.hair",
				rounded = "$radius.lg",
				bg = "$surface.sunken",
				segment { id = "remote-mirror", label = ui.t("screen.remote.mirror"), on = is("mirror"), run = function()
					remote.switch("mirror")
				end },
				-- (The `ios-screen-share-overhaul` patch: where the host can.)
				ui.show(
					offers("mirrorFitted"),
					segment {
						id = "remote-mirror-fitted",
						label = ui.t("screen.remote.mirror_fitted"),
						tooltip = ui.t("screen.remote.prompt.mirrorFitted_detail"),
						on = is("mirrorFitted"),
						run = function()
							remote.switch("mirrorFitted")
						end,
					}
				),
				segment { id = "remote-new-display", label = ui.t("screen.remote.new_display"), on = is("newDisplay"), run = function()
					remote.switch("newDisplay")
				end },
			}
		),
		ui.show(function(): boolean
			local s = session()
			return s ~= nil and s.several
		end, ds.Button { id = "remote-next-display", tone = "ghost", size = "xs", shrink = 0, on_click = remote.next_display, ui.t("screen.remote.next_display") }),
		-- The host hung up, or the share failed: once more.
		ui.show(function(): boolean
			return phase() == "ended" or (phase() == "sharing" and sharing() == "failed")
		end, ds.Button { id = "remote-reconnect", tone = "ghost", size = "xs", shrink = 0, on_click = remote.reconnect, ui.t("screen.remote.reconnect") }),
		segment {
			id = "remote-capture-keys",
			label = ui.t("screen.remote.capture_keys"),
			tooltip = ui.t("screen.remote.capture_keys_hint"),
			on = function(): boolean
				return capture:get()
			end,
			run = function()
				capture:toggle()
			end,
		},
		ds.Button {
			id = "remote-full-screen",
			tone = "ghost",
			size = "xs",
			shrink = 0,
			on_click = function()
				remote.full_screen(not full())
			end,
			function(): string
				return if full() then ui.t("screen.remote.exit_full_screen"):get() else ui.t("screen.remote.full_screen"):get()
			end,
		},
		ds.Button {
			id = "remote-disconnect",
			tone = "ghost",
			size = "xs",
			shrink = 0,
			color = "$zeron.tone.danger.ink",
			on_click = remote.disconnect,
			ui.t("screen.remote.disconnect"),
		},
	}
end

-- The prompt: mirror, a mirror fitted to the window (where the host can),
-- or a display of the window's size; remembered or not.
local function prompt(): Node
	local remember = ui.state("fork.remote.remember", false)
	local function option(choice: string, id: string): Node
		return ui.show(
			function(): boolean
				local s = session()
				return s ~= nil and table.find(s.choices, choice) ~= nil
			end,
			ui.button {
				id = id,
				w_full = true,
				px = "$space.3",
				py = "$space.3",
				rounded = "$radius.lg",
				border = 1,
				border_color = "$border.subtle",
				bg = "$surface.raised",
				hover = { bg = "$hover" },
				cursor = "pointer",
				on_click = function()
					remote.choose(choice, remember:peek())
				end,
				ui.column {
					w_full = true,
					items = "start",
					gap = "$zeron.space.hair",
					ds.Text { ui.t(`screen.remote.prompt.{choice}`), style = "body" },
					ds.Text { ui.t(`screen.remote.prompt.{choice}_detail`), style = "caption", tone = "secondary", wrap = true },
				},
			}
		)
	end
	return ui.column {
		id = "remote-prompt",
		w = 340,
		p = "$space.4",
		gap = "$space.3",
		rounded = "$radius.xl",
		border = 1,
		border_color = "$border.subtle",
		bg = "$surface.raised",
		ds.Text { ui.t("screen.remote.prompt.title"), style = "heading" },
		option("mirror", "remote-choose-mirror"),
		option("mirrorFitted", "remote-choose-mirror-fitted"),
		option("newDisplay", "remote-choose-new"),
		ui.row {
			w_full = true,
			items = "center",
			justify = "between",
			gap = "$space.3",
			ds.Text { ui.t("screen.remote.prompt.remember"), style = "caption" },
			ui.div { id = "remote-remember", ds.Switch { value = remember, label = ui.t("screen.remote.prompt.remember") } },
		},
	}
end

-- What the stage holds where there is no picture: one line.
local function note(): string
	local s = session()
	local now = phase()
	if now == "unavailable" then
		return line(s and s.note, s and s.words)
	elseif now == "sharing" then
		local v = view()
		if sharing() == "failed" and v then
			local why = v.failure
			return if why then line(why.note, why.words) else line(v.note, v.words)
		end
		return ui.t("screen.remote.note.connecting"):get()
	end
	return ui.t(`screen.remote.note.{now}`):get()
end

local function pictured(): boolean
	local v = view()
	return phase() == "sharing" and v ~= nil and v.picture == true
end

M.View = ui.component(function(): Node
	-- Shortcuts go to the host too, until turned off.
	local capture = ui.use_state(true)
	-- The stage's size held still: a display the host made follows it. (And
	-- once it has made one: the stage may have moved meanwhile.)
	local waiting: (() -> ())? = nil
	local function settle()
		if waiting then
			waiting()
		end
		waiting = ui.after(M.RESIZE_MS, function()
			waiting = nil
			remote.fit()
		end)
	end
	ui.effect(function()
		local v = view()
		if v and v.display then
			settle()
		end
	end)
	ui.on_cleanup(function()
		if waiting then
			waiting()
		end
	end)

	-- The stage, built again as Capture keys turns (a node takes every key
	-- or doesn't, for good), the keyboard given to the new one.
	local function stage(captured: boolean): Node
		return Stage {
			view = VIEW,
			id = "remote-stage",
			-- (Its name, whatever it shows: not the line in it.)
			label = ui.t("screen.remote.title"),
			capture = captured,
			focus_now = true,
			grow = 1,
			min_h = 0,
			w_full = true,
			items = "center",
			justify = "center",
			bg = "$surface.sunken",
			overflow = "hidden",
			on_resize = function(s: { w: number, h: number })
				remote.stage(s.w, s.h)
				settle()
			end,
			ui.show(pictured, ui.image { id = "remote-picture", src = screen.picture(VIEW), fit = "contain", w_full = true, grow = 1, min_h = 0 }),
			ui.show(function(): boolean
				return phase() == "choosing"
			end, prompt()),
			ui.show(
				function(): boolean
					return not pictured() and phase() ~= "choosing"
				end,
				ds.Text {
					id = "remote-note",
					px = "$space.5",
					style = "body",
					tone = "secondary",
					align = "center",
					wrap = true,
					note,
				}
			),
		}
	end
	return ui.column {
		id = "remote-control",
		w_full = true,
		h_full = true,
		toolbar(capture),
		ui.show(function(): boolean
			return capture:get()
		end, stage(true)),
		ui.show(function(): boolean
			return not capture:get()
		end, stage(false)),
	}
end)

return M
