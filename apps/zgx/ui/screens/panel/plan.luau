-- (Forge: `plan-view`.) The panel's Plan tab: the open chat's plan, the
-- agent's newest write-up of what it means to do, beside its files, browser
-- and terminals. The host reads it out of the transcript
-- (src/chat/plan_view.rs, through screens/panel/plan_api).
--
-- One Plan tab per chat. The panel's home offers it once the chat holds a
-- write-up, and it comes forward by itself the moment one arrives in the
-- chat being watched; a first look at a chat that planned long ago stays
-- quiet. Its Build button, shown while the plan waits to be built and no
-- turn runs, leaves plan mode and sends the plan back to be implemented.
--
--   Plan.Tab { session }       the tab's body, for the chat `session`
--   Plan.has(session, peek?)   whether that chat holds a write-up (tracked,
--                              unless `peek`)
--   Plan.open(session)         its Plan tab in front (made if it has none),
--                              the panel open with it
--   Plan.arrived(previous, current)  the rule that brings it forward

local ds = require("@ds")
local Markdown = require("@ds/markdown")
local SelectionMenu = require("@ds/selection_menu")
local state = require("@app/screens/panel/state")
local api = require("@app/screens/panel/plan_api")
local store = require("@app/screens/chat/store")
local shared = require("@app/screens/chat/shared")
local route = require("@app/screens/shell/route")

local M = {}

-- The open chat's plan while it is `session`'s (tracked): the tab of a chat
-- not open in this window shows none.
local function plan_of(session: string?): any
	local plan = api.plan:get()
	return if plan and session and plan.id == session then plan else nil
end

-- (`peek`: as it is now, for what a click or a key asks.)
function M.has(session: string?, peek: boolean?): boolean
	local plan = if peek then api.plan:peek() else api.plan:get()
	return plan ~= nil and session ~= nil and plan.id == session and plan.markdown ~= nil
end

-- Whether a chat's plan has just arrived, given whether it had one when last
-- looked at (`previous`, nil on the first look) and whether it has one now.
-- The first look only seeds: a chat that planned long ago stays quiet.
function M.arrived(previous: boolean?, current: boolean): boolean
	return previous == false and current
end

function M.open(session: string)
	local k = state.key(session)
	if not k then
		return
	end
	local found: string? = nil
	-- (Read as it is: this is asked from an effect, which follows the plan
	-- and not the panel's tabs.)
	local s = state.sessions:peek()[k]
	for _, t in (if s then s.tabs else {}) do
		if t.kind == "plan" then
			found = t.id
		end
	end
	if found then
		state.activate(k, found)
	else
		state.open(k, "plan")
	end
	-- The panel open with it, for the chat showing (a fixture mounts the
	-- panel alone, with no shell to open it).
	local now = route.chat:peek()
	if now.name ~= "session" or now.session ~= session then
		return
	end
	local ok, view = pcall(function(): any
		return (require :: any)("@app/screens/shell/view")
	end)
	if ok and view.set_files then
		view.set_files(true)
	end
end

-- Whether each chat held a write-up when last looked at (with its whole
-- transcript read: until then "none" isn't known), so only one new to this
-- viewer brings the tab forward.
local seen = ui.state("forge_plan_seen", {} :: { [string]: boolean })
ui.effect(function()
	local plan = api.plan:get()
	if not plan or not plan.whole then
		return
	end
	local id: string = plan.id
	local has = plan.markdown ~= nil
	local previous = seen:peek()[id]
	if previous ~= has then
		seen:set_key(id, has)
	end
	if M.arrived(previous, has) then
		M.open(id)
	end
end)

-- The composer's unsent choices for a chat (screens/chat/composer keeps them
-- until a message is sent): they go with Build's message as with one typed.
local DRAFTED = { "model", "effort", "fast", "options" }
local function same(a: any, b: any): boolean
	if type(a) ~= "table" or type(b) ~= "table" then
		return a == b
	end
	for k, v in a do
		if b[k] ~= v then
			return false
		end
	end
	for k, v in b do
		if a[k] ~= v then
			return false
		end
	end
	return true
end
local function pick_of(session: string): { [string]: any }?
	local pick = shared.picks:peek()[session]
	if not pick then
		return nil
	end
	local out = table.clone(pick)
	if pick.model then
		for _, m in store.catalog:peek().models do
			if m.value == pick.model then
				out.harness = m.harness
			end
		end
	end
	return out
end
-- Sent with it: the chat has them now, so no pick is left (unless another
-- was made meanwhile).
local function took_pick(session: string, pick: { [string]: any })
	local all = shared.picks:peek()
	local now = all[session]
	if not now then
		return
	end
	for _, k in DRAFTED do
		if not same(now[k], pick[k]) then
			return
		end
	end
	local next = table.clone(all)
	next[session] = nil
	shared.picks:set(next)
end

-- How long Build stays away after a click with no turn seen to start.
local SENT_MS = 10000

M.Tab = ui.component(function(props: { session: string? }): Node
	local sid = props.session
	local function markdown(): string
		local plan = plan_of(sid)
		return if plan and plan.markdown then plan.markdown else ""
	end
	local function running(): boolean
		local s = store.session:get()
		return s ~= nil and s.id == sid and s.running == true
	end
	-- Build pressed, its turn not yet seen running: the button is away, so
	-- a second press can't send the plan twice.
	local sent = ui.use_state(false)
	local presses = 0
	ui.effect(function()
		if running() and sent:peek() then
			sent:set(false)
		end
	end)
	local function can_build(): boolean
		local plan = plan_of(sid)
		return plan ~= nil and plan.markdown ~= nil and plan.awaiting == true and not running() and not sent:get()
	end
	local function build()
		if not sid or sent:peek() then
			return
		end
		local pick = pick_of(sid)
		presses += 1
		local mine = presses
		sent:set(true)
		ui.after(SENT_MS, function()
			if presses == mine then
				sent:set(false)
			end
		end)
		api.build(sid, pick):after(function()
			if pick then
				took_pick(sid, pick)
			end
		end, function()
			if presses == mine then
				sent:set(false)
			end
			ds.toast.show { title = ui.t("panel.plan.couldnt_build"):get(), tone = "warning" }
		end)
	end

	return ui.presence(function(): boolean
		return M.has(sid)
	end, function(on: boolean): Node
		if not on then
			return ds.EmptyState {
				icon = "checklist",
				size = "sm",
				fill = true,
				title = ui.t("panel.plan.none.title") :: any,
				body = ui.t("panel.plan.none.body") :: any,
			}
		end
		return ui.column {
			id = "plan-tab",
			grow = 1,
			w_full = true,
			min_h = 0,
			ui.row {
				id = "plan-tab-bar",
				w_full = true,
				shrink = 0,
				-- (A file tab's head's height: level with it, its button
				-- there or not.)
				h = "$zeron.files.head",
				items = "center",
				gap = "$space.2",
				px = "$space.3",
				border_sides = { 0, 0, 1, 0 },
				border_color = "$border.subtle",
				ds.Text { ui.t("panel.tab.plan") :: any, style = "caption", tone = "secondary", grow = 1, min_w = 0, truncate = true },
				ui.show(can_build, ds.Button { ui.t("panel.plan.build") :: any, id = "plan-build", size = "xs", on_click = build }),
			},
			SelectionMenu {
				w_full = true,
				grow = 1,
				min_h = 0,
				ui.scroll {
					id = "plan-tab-body",
					w_full = true,
					h_full = true,
					scrollbar = true,
					items = "center",
					ui.column {
						w_full = true,
						-- (A theme number: max_w takes points.)
						max_w = ui.theme.get("zeron.prose.measure") :: number?,
						px = "$space.6",
						py = "$space.5",
						Markdown { text = markdown },
					},
				},
			},
		}
	end, { grow = 1, w_full = true, min_h = 0 })
end)

return M
