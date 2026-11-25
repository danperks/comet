-- Forge (sound-pack): the interface's cues (ds/cues) with no host to play
-- them: each one asked for is kept, in order, in `forge_cues_stub_played`
-- ("tick", "press", "release", "toggle", "arrival"), so a test hears what a
-- person would. Nothing is throttled or switched off here: that is the
-- host's (src/forge_sounds.rs, tested there). A fixture requires it
-- (forge_cues_fixture for the design system's hooks, shell_fixture for a
-- new session's arrival); tests/forge_cues.test.luau reads it.

local cues = require("@ds/cues") :: any

local played = ui.state("forge_cues_stub_played", {} :: { string })

cues.play = function(name: string)
	played:push(name)
end

return {}
