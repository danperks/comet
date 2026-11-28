-- Forge: a reply's blocks the app draws itself. The transcript (ds/transcript)
-- knows text, tools, pictures and visuals; a kind it doesn't know, the host
-- said for something of the app's own (src/forge_agents.rs: an Agent's
-- `ask_human` card, the chats a call started; src/forge_sign_in.rs: a
-- signed-out agent's sign-in card). The app registers a builder for each
-- such kind, and the transcript builds the block with it, so the
-- transcript stays free of what the app's accounts know.
--
-- `forge_blocks.register("forge_ask", function(b, row, ctx) return … end)`

local M = {}

-- What the transcript knows of where a block is, handed to its builder.
export type Ctx = {
	-- The reply the block is in.
	message: string,
	-- A chat as it's listed now (the transcript's `chat_of`).
	chat_of: ((id: string) -> { title: string, mark: string? }?)?,
	-- Open a chat beside this one (the transcript's `open_sender`).
	open_chat: ((chat: string, title: string) -> ())?,
	open_link: ((target: string) -> ())?,
}
-- (`b`: the block as it was when built; `row`: as it is now, followed.
-- Nil: nothing of its own to draw, and the block is its words.)
export type Builder = (b: any, row: State<any>, ctx: Ctx) -> Node?

local builders: { [string]: Builder } = {}

function M.register(kind: string, build: Builder)
	builders[kind] = build
end

function M.builder(kind: string): Builder?
	return builders[kind]
end

return M
