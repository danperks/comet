-- Forge: screen sharing's calls to the host (src/screen_share), through one
-- place, so a fixture can answer them as the host would (ui/screen_stub.luau).
-- Each returns the host's promise: `:after(ok, err)`, `err.message` an
-- outcome word (offline, outdated, failed).

local M = {}

-- Whether this computer lets your other devices see and control its screen
-- (off until it's turned on here): a promise of a boolean.
function M.sharing(): any
	return ui.call("fork.screen.sharing")
end

-- That, changed: a promise of what the engine kept. Asked of this window's
-- own engine only; refused to a template still in preview.
function M.set_sharing(allow: boolean): any
	return ui.call("fork.screen.set_sharing", { allow = allow })
end

-- A host's screen, seen from here. A view is one place it shows (a Screen
-- tab), named by a key of the caller's making; the host keeps each as it
-- stands in `fork.screen.views`, by key:
--   phase        "grabbing" | "still" | "streaming" | "unavailable"
--   note, words  why there is no picture: a line's code (locales,
--                screen.note.<code>), or "words" and the transport's own
--   picture      a still or a live frame is on `M.picture(key)`
--   live         live frames are what shows
--   linking      live video asked for, the host not reached yet
--   controllable the pointer and the keyboard over it go to the host
--   failure      { note, words? }: why live video last ended
export type View = {
	phase: string,
	note: string?,
	words: string?,
	picture: boolean,
	live: boolean,
	linking: boolean,
	controllable: boolean,
	failure: { note: string, words: string? }?,
	width: number?,
	height: number?,
}

local views = ui.shared("fork.screen.views", {} :: { [string]: View })

-- The view `key` as it stands (tracked); nil until it opens.
function M.view(key: string): View?
	return views:get()[key]
end

-- The view's picture, for `ui.image { src = … }`: its still, then each live
-- frame as it comes.
function M.picture(key: string): string
	return `host:fork.screen.{key}`
end

-- The view is on screen: one still is grabbed from `device` (nil: this
-- computer), once a visit. A promise; rejects "offline" with no engine yet
-- (ask again), and in a template's preview with its words.
function M.open(key: string, device: string?): any
	return ui.call("fork.screen.open", { key = key, device = device })
end

-- The view left the screen: its grab let go, any live video stopped.
function M.close(key: string)
	ui.invoke("fork.screen.close", { key = key })
end

-- Live video on, or off again: a promise of whether it is on now.
function M.toggle_live(key: string): any
	return ui.call("fork.screen.live", { key = key })
end

-- The pointer, the wheel or a key over the view's live picture, for its
-- host. `event.kind`: "move" (`held`: mid-drag), "down", "up", "click" (a
-- whole click of `button`), "wheel" (`dx`, `dy`), "key" (`code`, `name`
-- and the modifiers held), "key_up" (`name`), "modifiers", "blur"; pointer
-- ones with `x`, `y` from the stage's corner and its size `w`, `h`.
function M.input(key: string, event: { [string]: any })
	event.key = key
	ui.invoke("fork.screen.input", event)
end

return M
