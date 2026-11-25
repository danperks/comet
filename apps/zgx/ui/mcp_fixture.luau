-- The shell (ui/shell_fixture.luau) with your MCP servers' host calls
-- stubbed (ui/mcp_stub.luau): what tests/settings_mcp.test.luau drives.
-- Settings → MCP shows the stub's servers and changes them; what was asked
-- of the host is in `mcp_stub_calls`.

require("./mcp_stub")
return require("./shell_fixture")
