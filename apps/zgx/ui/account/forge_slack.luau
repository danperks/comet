-- Forge (slack-pills): the Slack threads a chat links to, and what the
-- engine says of one (src/chat/forge_slack_threads.rs). The Links pill
-- over the composer and its list read these
-- (screens/chat/forge_pills.luau). The host's call goes through `M.call`,
-- so a fixture can answer as the host would (ui/forge_slack_stub.luau).
--
--   slack.urls(session)   the threads chat `session` links to, each the
--                         address to open: all the host keeps, the one
--                         linked last first; none for a chat that isn't
--                         the one open
--   slack.ask(url)        asks the engine about the thread at `url`, once
--                         (and again a while after it had nothing to say)
--   slack.preview(url)    { channel?, message? } once it's known: the
--                         channel as Slack writes it ("#name"), the thread's
--                         first message ("Author: its first line"); nil
--                         until then, and when no Slack server can read it
--
-- The engine reads a thread through a Slack MCP server you connected
-- (Settings → MCP servers); with none there is no preview, and a thread
-- keeps its plain name. Nothing is posted, joined or marked read.

local M = {}

export type Preview = { channel: string?, message: string? }

function M.call(name: string, arg: any?): any
	return ui.call(name, arg)
end

-- The open chat's, as the host reads its transcript.
M.threads = ui.shared("forge.slack_threads", nil :: { id: string, urls: { string } }?)

-- What's known of each thread, by its address: kept across a reload, so
-- nothing is asked again.
local known = ui.state("forge_slack_known", {} :: { [string]: Preview })
-- Being asked now; and asked with nothing said, when (asked again later: a
-- Slack server connected since).
local asking: { [string]: boolean } = {}
local missed: { [string]: number } = {}
local ASK_AGAIN = 5 * 60

function M.urls(session: string?): { string }
	local now = M.threads:get()
	if not session or type(now) ~= "table" or now.id ~= session or type(now.urls) ~= "table" then
		return {}
	end
	return now.urls
end

function M.ask(url: string)
	if asking[url] or known:peek()[url] ~= nil then
		return
	end
	local at = missed[url]
	if at and os.time() - at < ASK_AGAIN then
		return
	end
	asking[url] = true
	local function nothing()
		asking[url] = nil
		missed[url] = os.time()
	end
	local ok, asked = pcall(M.call, "forge.slack.unfurl", url)
	if not ok then
		nothing()
		return
	end
	asked:after(function(found: any)
		if type(found) ~= "table" then
			nothing()
			return
		end
		asking[url] = nil
		known:set_key({ url }, {
			channel = if type(found.channel) == "string" then found.channel else nil,
			message = if type(found.message) == "string" then found.message else nil,
		})
	end, nothing)
end

function M.preview(url: string): Preview?
	return known:get()[url]
end

return M
