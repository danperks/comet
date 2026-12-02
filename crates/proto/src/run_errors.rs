//! What a run's error means for the person reading it: the provider needs a
//! sign-in, its usage limit was reached, or something else. Both the desktop
//! and the phone read the same error text the harnesses and engine write, and
//! offer the same fix (signing in to that provider) for the first two.

/// A provider-side reason a turn couldn't run that signing in can fix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderProblem {
    /// Not signed in, signed out, or a dead/expired login.
    SignedOut,
    /// The account's usage or rate limit was hit (another account helps).
    LimitReached,
}

impl ProviderProblem {
    /// The button that fixes it.
    pub fn action_label(self) -> &'static str {
        "Log in"
    }
}

const SIGNED_OUT: &[&str] = &[
    "isn't signed in",
    "is not signed in",
    "not signed in",
    "not logged in",
    "please run /login",
    "run `claude login`",
    "run codex login",
    "authentication failed",
    // ACP's auth_required (-32000), passed through as the agent words it.
    "authentication required",
    "authentication_error",
    // Cursor ACP's logged-out -32603 on session/new and session/load.
    "failed to initialize session services",
    "sign in to claude again",
    "sign in again",
    "log in again",
    "invalid api key",
    "invalid user api key",
    "cursor is not connected",
    "is not authenticated",
    "invalid x-api-key",
    "oauth token has expired",
    "token has expired",
    "token expired",
    "refresh token",
    "unauthorized",
    "http 401",
    "status 401",
    "(401)",
    "401 ",
    "logged out",
];

const LIMIT_REACHED: &[&str] = &[
    "usage limit",
    "limit reached",
    "rate limit",
    "rate-limit",
    "you've hit your",
    "you have hit your",
    "hit your limit",
    "quota",
    "usage balance exhausted",
    "balance exhausted",
    "payment required",
    "http 402",
    "status 402",
    "(402)",
    "add a payment method",
    "http 429",
    "status 429",
    "(429)",
    "too many requests",
];

/// Where a harness appends the agent's own stderr tail to an error. That
/// tail is diagnostics (an MCP server's OAuth refusal, say), not the reason
/// the run failed, so it never decides the reading.
const STDERR_TAIL: &str = "; stderr:";

/// Failures that name their own cause, whatever words follow them: a restore
/// or discovery that ran out of time is not a sign-in problem.
const NOT_A_SIGN_IN: &[&str] = &["did not finish within", "did not complete within"];

/// The problem `message` reports, if signing in can fix it.
pub fn provider_problem(message: &str) -> Option<ProviderProblem> {
    let text = message.to_ascii_lowercase();
    let text = text.split(STDERR_TAIL).next().unwrap_or_default();
    if NOT_A_SIGN_IN.iter().any(|needle| text.contains(needle)) {
        return None;
    }
    // Cloud credits are Zeron's, not the provider's: not a sign-in.
    if text.contains("out of credits") || text.contains("cloud credits") {
        return None;
    }
    if SIGNED_OUT.iter().any(|needle| text.contains(needle)) {
        return Some(ProviderProblem::SignedOut);
    }
    if LIMIT_REACHED.iter().any(|needle| text.contains(needle)) {
        return Some(ProviderProblem::LimitReached);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_errors_the_harnesses_and_engine_write() {
        for signed_out in [
            "Claude Code isn't signed in on Cloud. Sign in with Claude, pick an account or add an Anthropic API key in Settings → Providers → Cloud, then send again.",
            "Codex isn't signed in on Cloud. Sign in with ChatGPT, pick an account or add an OpenAI API key in Settings → Providers → Cloud, then send again.",
            "Authentication failed — sign in to Claude again.",
            "Invalid API key · Please run /login",
            "OAuth token has expired. Please obtain a new token or refresh your existing token.",
            "Not logged in · Please run /login",
            "[unknown] Invalid User API Key [requestId=4be2257a] — connect Cursor in Settings → Accounts (its login is separate from `cursor-agent login`), or set CURSOR_API_KEY from cursor.com/settings.",
            "Cursor is not connected (its login is separate from `cursor-agent login`): connect it in Settings → Accounts, or set CURSOR_API_KEY from cursor.com/settings, then retry.",
            "Cursor SDK is not authenticated (its login is separate from `cursor-agent login`): set CURSOR_API_KEY from cursor.com/settings, then retry.",
            "harness protocol error: session/new: Authentication required (code -32000): no auth method id provided",
            r#"harness protocol error: session/new: Internal error (code -32603): {"message":"Failed to initialize session services"}"#,
            r#"harness protocol error: Cursor could not restore session 6112710f-3399-42c0-a355-3170f93805db; the next message tries again: harness protocol error: session/load: Internal error (code -32603): {"message":"Failed to initialize session services"}"#,
        ] {
            assert_eq!(
                provider_problem(signed_out),
                Some(ProviderProblem::SignedOut),
                "{signed_out}"
            );
        }
        for limited in [
            "Claude usage limit reached — try again after the limit resets.",
            "Claude 5-hour limit reached — the turn was blocked. Try again after it resets.",
            "You've hit your usage limit. Upgrade to Pro or try again later.",
            "429 Too Many Requests",
            "Grok: API error (status 402 Payment Required): Grok Build usage balance exhausted",
            "Add a payment method to continue",
        ] {
            assert_eq!(
                provider_problem(limited),
                Some(ProviderProblem::LimitReached),
                "{limited}"
            );
        }
        for other in [
            "Claude is overloaded right now — try again shortly.",
            "The selected model isn't available.",
            "You're out of Cloud credits. Add credits to keep going.",
            "Harness exited with status 1",
            "Listening on port 4012",
            "Listening on port 4020",
            "harness protocol error: Grok could not restore session 01a18a62; the next message tries again: harness protocol error: session/load: the history replay did not finish within 90s; stderr: AuthRequired(AuthRequiredError { www_authenticate_header: \"Bearer realm=\\\"https://mcp.buildkite.com\\\", error_description=\\\"Authentication required\\\"\" })",
            "harness protocol error: session/new: agent exited during setup; stderr: ERROR worker quit with fatal: Transport channel closed, when AuthRequired(AuthRequiredError { error_description=\"Missing bearer token\" }) Unauthorized",
            r#"harness protocol error: session/new: agent exited during setup; stderr: {"message":"Failed to initialize session services"}"#,
        ] {
            assert_eq!(provider_problem(other), None, "{other}");
        }
    }
}
