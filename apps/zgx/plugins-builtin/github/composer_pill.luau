--!strict
-- Forge: the chat's pull request over its composer (core's
-- `slot:zeron.composer.pills`, in the chat's composer, so under its
-- `session`): "PR #42 · Merged", led by its state's glyph in its state's
-- colour (`$zeron.pr.*`: merged is violet whatever the accent), its title
-- under the pointer, a click opening it as the sidebar's badge does (in the
-- chat's panel; a pull request that isn't GitHub's, its page). The Forge
-- patch `composer-pills`, ported from the GPUI app (crates/ui
-- composer_pills.rs `pull_request_label`). The same pull request the
-- sidebar's badge shows (watch.luau), so it's there as soon as that is. No
-- pull request, or a new chat: nothing, and no room taken.

local Pills = require("@ds/forge_composer_pills")
local Icon = require("@ds/icon")
local Tooltip = require("@ds/tooltip")

local GLYPH: { [string]: string } = {
	open = "pull-request",
	merged = "git-merge",
	closed = "pull-request-closed",
	draft = "pull-request-draft",
}

return function(zeron: any, watch: any)
	return function(): Node
		-- (Its id is a state the composer provides: built again as you
		-- switch chats.)
		local session = zeron.context("session")
		local id = session and session.id
		if type(id) ~= "string" then
			return ui.div {}
		end
		local panel = zeron.context("panel")
		local pr = watch.pr(id)
		local function state(): string
			local now = pr()
			local s = if now then now.state else nil
			return if s and GLYPH[s] then s else "open"
		end
		local function open()
			local now = pr()
			-- (Not GitHub's: its page, where your links open.)
			if now and now.url and not watch.on_github(now.url) then
				zeron.open_url(now.url)
				return
			end
			if now and panel then
				panel.open_tab {
					kind = "github-pr",
					title = if now.title and now.title ~= "" then now.title else `#{now.number}`,
					icon = "pull-request",
					data = { url = now.url, number = now.number, session = id },
				}
			end
		end
		return ui.show(function(): boolean
			return pr() ~= nil
		end, ui.row {
			shrink = 0,
			-- (Its own gap to the pills after it: none taken without it.)
			pr = Pills.gap,
			Pills.Pill {
				id = "github-composer-pr",
				icon = Icon {
					name = function(): any
						return GLYPH[state()]
					end,
					size = 14,
					color = function(): string
						return `$zeron.pr.{state()}`
					end,
				},
				text = function(): string
					local now = pr()
					return if now then zeron.s("composer_pill.text", { number = now.number, state = zeron.s(`composer_pill.state.{state()}`) }) else ""
				end,
				label = function(): string
					local now = pr()
					return if now then zeron.s("badge.open", { number = now.number, title = now.title or "" }) else zeron.s("badge.plain")
				end,
				tooltip = Tooltip {
					function(): string
						local now = pr()
						local title = if now then now.title else nil
						return if title and title ~= "" then title else zeron.s("badge.plain")
					end,
				},
				on_click = open,
			},
		})
	end
end
