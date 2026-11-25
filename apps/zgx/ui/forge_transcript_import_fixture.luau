-- The shell (ui/shell_fixture.luau) with Settings → Import's host calls
-- stubbed (ui/forge_transcript_import_stub.luau): what
-- tests/forge_transcript_import.test.luau drives. No engine is asked and no
-- store on this computer is read: the stub's five made-up stores answer,
-- and what was asked of the host is in `forge_transcript_import_stub_calls`.

require("./forge_transcript_import_stub")
return require("./shell_fixture")
