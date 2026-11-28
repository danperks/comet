//! Helpers shared by the engine integration tests.

#[cfg(unix)]
pub mod voice_relay;

/// Runs the calling test alone in a child process of this binary, for tests
/// that change process-wide state: env knobs the engine reads, `PATH`/`HOME`,
/// the global tracing subscriber. Every other test shares this process, so
/// that state must never be set here.
///
/// `test` is the full libtest name (`file::test_name`). Returns `true` in the
/// child, where the caller runs its body. In the parent it waits for the
/// child, asserts that it ran that one test and passed, and returns `false`.
/// nextest already runs each test in its own process, so there it returns
/// `true` straight away.
#[cfg_attr(windows, allow(dead_code))]
pub fn in_own_process(test: &str) -> bool {
    const CHILD: &str = "ZERON_IT_OWN_PROCESS";
    if std::env::var_os("NEXTEST").is_some()
        || std::env::var(CHILD).is_ok_and(|child| child == test)
    {
        return true;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--include-ignored", "--nocapture"])
        .env(CHILD, test)
        .output()
        .expect("spawn the test's own process");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    print!("{stdout}");
    eprint!("{stderr}");
    assert!(output.status.success(), "{test} failed in its own process");
    assert!(
        stdout.contains("test result: ok. 1 passed"),
        "{test} did not run in its own process (wrong name?)"
    );
    false
}
