-- Forge (session-list-sync): the sidebar's view choices as the account has
-- them (src/forge_session_list.rs), for every device of yours, the phone
-- included. The sidebar's own options follow it and write it
-- (screens/shell/forge_session_list).
--
--   list.now:get()      { frames, seed, display }: the account's choices as
--                       last heard. `frames` counts what's been heard (0:
--                       nothing yet); `display` holds only what the account
--                       has written; `seed`: it holds none at all, and this
--                       device's are what it starts with
--   list.set(display)   this device's choices, whole: the host writes those
--                       the account lacks or holds otherwise (none before
--                       the first frame). A promise of what it wrote;
--                       refused for a template that's a preview
--   list.write(display) the same, nothing waited for
--
-- A display's fields are the account's own names
-- (`zeron_proto::session_list::SessionListDisplay`): `organization`
-- ("byProject", "byDevice", "inOneList", "byLastUpdated", "byCreated",
-- "byStatus"), `sort` ("lastUpdated", "created"), and the switches
-- `showProjectLabel`, `showMachineLabel`, `titleFirst`, `statusDot`,
-- `compact`, `showProjectIcon`, `showHarness`, `showBranch`,
-- `showPullRequest`, `showActivity`, `showRemoteIcon`, `showSideChats`.

local M = {}

export type Display = {
	organization: string?,
	sort: string?,
	showProjectLabel: boolean?,
	showMachineLabel: boolean?,
	titleFirst: boolean?,
	statusDot: boolean?,
	compact: boolean?,
	showProjectIcon: boolean?,
	showHarness: boolean?,
	showBranch: boolean?,
	showPullRequest: boolean?,
	showActivity: boolean?,
	showRemoteIcon: boolean?,
	showSideChats: boolean?,
}
export type Now = { frames: number, seed: boolean, display: Display }

M.now = ui.shared("forge.session_list", { frames = 0, seed = false, display = {} } :: Now)

function M.set(display: Display): any
	return ui.call("forge.session_list.set", display)
end
-- The same, nothing to wait for (a preview's refusal is its own to say).
function M.write(display: Display)
	M.set(display):after(function() end, function() end)
end

return M
