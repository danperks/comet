-- Forge: the pills over a chat's composer (ds/forge_composer_pills), for
-- looking at them: ui/shell_fixture.luau as it is, the host's part played
-- here. "Fix the build" (a1) has a merged pull request and links to three
-- Slack threads (one the engine names, one it names no channel for, one it
-- can't read: ui/forge_slack_stub.luau); "Write the docs" (a2) has an open
-- pull request, "Tidy the tests" (a3) a draft on Origin.
-- Run: ZERON_ZGX_DEV_PLUGINS=plugins-builtin/github zeron-zgx forge_pills_capture_fixture.luau --inspect

local node = require("./shell_fixture")
local stub = require("./forge_slack_stub")
local slack = require("@account/forge_slack")

ui.after(0, function()
	ui.shared("plugin.github.github", {} :: any):set({
		a1 = { number = 1612, title = "Composer pills: the chat's pull request and Slack threads", url = "https://github.com/zeronsh/zeron/pull/1612", state = "merged" },
		a2 = { number = 1620, title = "Write the docs", url = "https://github.com/zeronsh/zeron/pull/1620", state = "open" },
		a3 = { number = 7, title = "acme/zeron#7", url = "https://cursor.com/codebase/acme/zeron/pull/7", state = "draft", base = "", head = "" },
	})
	slack.threads:set({ id = "a1", urls = { stub.NAMED, stub.UNNAMED, stub.UNREAD } })
end)

return node
