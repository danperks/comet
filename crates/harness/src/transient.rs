//! Which turn-ending errors are worth retrying on the same session.
//!
//! Every driver ends a failed turn with `Done { status: Errored, error }`
//! carrying the provider's own text. Some of those are the model connection
//! dying under a healthy turn (Cursor's `RetriableError: [canceled] http/2
//! stream closed`, a reset socket, an overloaded backend): the session is
//! intact and "continue" picks the work straight back up. Others mean the
//! next attempt fails the same way (no login, quota gone, a rejected request,
//! the agent binary crashing). The engine's auto-resume asks here, so the
//! vocabulary lives in one place and is tested against the real strings.

/// Why a turn-ending error counts as transient, or `None` when it does not.
/// The label is for logs; callers branch on `is_some()`.
pub fn transient_provider_error(message: &str) -> Option<&'static str> {
    let lower = message.to_ascii_lowercase();
    if PERMANENT_MARKERS.iter().any(|m| lower.contains(m)) {
        return None;
    }
    for (marker, kind) in TRANSIENT_MARKERS {
        if lower.contains(marker) {
            return Some(kind);
        }
    }
    if has_server_status_code(&lower) {
        return Some("server-error");
    }
    None
}

/// [`transient_provider_error`] as a yes/no.
pub fn is_transient_provider_error(message: &str) -> bool {
    transient_provider_error(message).is_some()
}

/// Errors a retry cannot fix. Checked first: a wrapper like
/// `RetriableError: [unauthenticated]` is still an auth failure.
const PERMANENT_MARKERS: &[&str] = &[
    // Authentication / authorization.
    "[unauthenticated]",
    "[permission_denied]",
    "unauthenticated",
    "unauthorized",
    "authentication failed",
    "authentication required",
    "authentication_error",
    "failed to initialize session services",
    "isn't signed in",
    "not signed in",
    "not logged in",
    "sign in to",
    "log in to",
    "invalid api key",
    "api key",
    "forbidden",
    " 401",
    " 403",
    // Quota / billing: resets on the provider's clock, not ours.
    "quota",
    "usage limit",
    "usage balance exhausted",
    "balance exhausted",
    "payment required",
    "http 402",
    "status 402",
    "(402)",
    "add a payment method",
    "billing",
    "insufficient_quota",
    "insufficient credits",
    "out of credits",
    "plan limit",
    // Invalid request: the same prompt fails the same way.
    "[invalid_argument]",
    "[failed_precondition]",
    "[not_found]",
    "invalid_request",
    "invalid request",
    "rejected as invalid",
    "bad request",
    " 400",
    " 404",
    "context length",
    "context window",
    "prompt is too long",
    "maximum output length",
    "model_not_found",
    "isn't available",
    "unsupported",
    // The agent process itself died or never came up (see `crash_message`).
    "exited unexpectedly",
    "killed by signal",
    "exit code",
    "harness binary not found",
    "failed to load",
    "enoent",
    "stream ended without done",
    "stopped before completing this turn",
    "still running in another process",
    "hit the maximum number of turns",
    "cost budget",
];

/// Markers of a connection or backend hiccup, with the log label each earns.
/// Order matters only for the label: the first match names the kind.
const TRANSIENT_MARKERS: &[(&str, &'static str)] = &[
    // Cursor's connect-rpc wrapper: the SDK itself calls it retriable.
    ("retriableerror", "retriable"),
    ("retriable", "retriable"),
    ("retryable", "retriable"),
    // gRPC / connect status codes a healthy session recovers from.
    ("[canceled]", "grpc-canceled"),
    ("[cancelled]", "grpc-canceled"),
    ("[unavailable]", "grpc-unavailable"),
    ("[deadline_exceeded]", "grpc-deadline"),
    ("[resource_exhausted]", "rate-limited"),
    ("[aborted]", "grpc-aborted"),
    // Transport.
    ("http/2 stream closed", "http2-stream-closed"),
    ("http2 stream closed", "http2-stream-closed"),
    ("stream closed with error code", "http2-stream-closed"),
    ("goaway", "http2-goaway"),
    ("econnreset", "connection-reset"),
    ("connection reset", "connection-reset"),
    ("connection closed", "connection-closed"),
    ("connection was closed", "connection-closed"),
    ("connection terminated", "connection-closed"),
    ("connection error", "connection-error"),
    ("socket hang up", "connection-closed"),
    ("broken pipe", "connection-closed"),
    ("epipe", "connection-closed"),
    ("econnrefused", "connection-refused"),
    ("unexpected eof", "eof"),
    ("unexpected end of", "eof"),
    ("premature close", "eof"),
    ("stream disconnected", "stream-disconnected"),
    ("stream ended unexpectedly", "stream-disconnected"),
    ("incomplete chunked", "stream-disconnected"),
    ("fetch failed", "connection-error"),
    ("network error", "connection-error"),
    ("dns", "connection-error"),
    ("enotfound", "connection-error"),
    ("ehostunreach", "connection-error"),
    ("enetunreach", "connection-error"),
    // Timeouts at the provider boundary (the turn already ended, so this
    // is never a tool's own timeout).
    ("etimedout", "timeout"),
    ("timed out", "timeout"),
    ("timeout", "timeout"),
    // Backpressure / backend trouble that resets on its own.
    ("too many requests", "rate-limited"),
    ("rate limit", "rate-limited"),
    ("rate_limit", "rate-limited"),
    (" 429", "rate-limited"),
    ("overloaded", "overloaded"),
    ("server error", "server-error"),
    ("server_error", "server-error"),
    ("internal server error", "server-error"),
    ("internal error", "server-error"),
    ("bad gateway", "server-error"),
    ("service unavailable", "server-error"),
    ("gateway timeout", "server-error"),
    ("temporarily unavailable", "server-error"),
    ("try again", "server-error"),
];

/// A `5xx` status in the message, in a position that reads as an HTTP status
/// (`status 502`, `HTTP 503`, `code 529`, `(500)`): a bare three-digit number
/// elsewhere is not one.
fn has_server_status_code(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i + 3 <= bytes.len() {
        let token = &bytes[i..i + 3];
        let bounded_before = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        let bounded_after = i + 3 == bytes.len() || !bytes[i + 3].is_ascii_alphanumeric();
        if token[0] == b'5'
            && token[1].is_ascii_digit()
            && token[2].is_ascii_digit()
            && bounded_before
            && bounded_after
        {
            let context = &lower[i.saturating_sub(16)..i];
            if ["status", "http", "code", "error", "response", "("]
                .iter()
                .any(|m| context.contains(m))
            {
                return true;
            }
        }
        i += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_cursor_retriable_errors_are_transient() {
        // Chat f697cb55, 2026-11-06T22:38:30Z (the trailing-text form the
        // transcript showed) and the shim's own `turn` frame wording.
        for message in [
            "Error: RetriableError: [canceled] http/2 stream closed with error code CANCEL (0x8)",
            "RetriableError: [canceled] http/2 stream closed with error code CANCEL (0x8)",
            "RetriableError: [canceled] http/2 stream closed with error code CANCEL (0x8) [code=canceled, requestId=req_01]",
            "RetriableError: [unavailable] PING timed out",
            "RetriableError: [unavailable] PING timed out [code=unavailable]",
            "[unavailable] upstream connect error or disconnect/reset before headers",
            "[deadline_exceeded] the operation timed out",
            "[resource_exhausted] too many requests",
        ] {
            assert!(
                transient_provider_error(message).is_some(),
                "should be transient: {message}"
            );
        }
        assert_eq!(
            transient_provider_error(
                "RetriableError: [canceled] http/2 stream closed with error code CANCEL (0x8)"
            ),
            Some("retriable")
        );
        assert_eq!(
            transient_provider_error("[unavailable] PING timed out"),
            Some("grpc-unavailable")
        );
    }

    #[test]
    fn transient_transport_and_backend_errors_are_transient() {
        for (message, kind) in [
            ("read ECONNRESET", "connection-reset"),
            ("Connection reset by peer (os error 54)", "connection-reset"),
            ("socket hang up", "connection-closed"),
            ("unexpected EOF during chunked read", "eof"),
            (
                "stream disconnected before completion",
                "stream-disconnected",
            ),
            (
                "error sending request: connection closed before message completed",
                "connection-closed",
            ),
            ("TypeError: fetch failed", "connection-error"),
            (
                "getaddrinfo ENOTFOUND api.anthropic.com",
                "connection-error",
            ),
            ("connect ETIMEDOUT 104.18.1.1:443", "timeout"),
            (
                "Claude is overloaded right now — try again shortly.",
                "overloaded",
            ),
            ("Claude had a server error — try again.", "server-error"),
            ("429 Too Many Requests", "rate-limited"),
            (
                "HTTP 429: rate limit exceeded, retry after 2s",
                "rate-limited",
            ),
            ("API error (status 502): Bad Gateway", "http-5xx-or-named"),
            ("Request failed with status code 503", "server-error"),
            ("upstream returned HTTP 529", "server-error"),
            ("Internal Server Error", "server-error"),
            ("overloaded_error: Overloaded", "overloaded"),
        ] {
            let got = transient_provider_error(message);
            assert!(got.is_some(), "should be transient: {message}");
            if kind != "http-5xx-or-named" {
                assert_eq!(got, Some(kind), "{message}");
            }
        }
    }

    #[test]
    fn transient_classifier_rejects_permanent_failures() {
        for message in [
            // Auth.
            "Authentication failed — sign in to Claude again.",
            "RetriableError: [unauthenticated] invalid token",
            "[permission_denied] this account cannot use this model",
            "Not signed in to Cursor. Run `zeron` to sign in.",
            "HTTP 401 Unauthorized",
            "403 Forbidden",
            "Invalid API key provided",
            r#"harness protocol error: session/new: Internal error (code -32603): {"message":"Failed to initialize session services"}"#,
            r#"harness protocol error: Cursor could not restore session 6112710f-3399-42c0-a355-3170f93805db; the next message tries again: harness protocol error: session/load: Internal error (code -32603): {"message":"Failed to initialize session services"}"#,
            // Quota / billing.
            "Claude usage limit reached — try again after the limit resets.",
            "Billing error — check your Claude plan or payment method.",
            "You exceeded your current quota, please check your plan and billing details",
            "insufficient_quota: You have run out of credits",
            "Grok: API error (status 402 Payment Required): Grok Build usage balance exhausted",
            "Add a payment method to continue",
            "Grok: API error (status 402 Payment Required): Grok Build usage balance exhausted — try again after adding a payment method",
            // Invalid request.
            "The request was rejected as invalid.",
            "[invalid_argument] model 'foo' is not available",
            "400 Bad Request: invalid_request_error",
            "prompt is too long: 213000 tokens > 200000 maximum context length",
            "The selected model isn't available.",
            // Harness binary crash / startup.
            "cursor shim exited unexpectedly (exit code 1): Error: Cannot find module '@cursor/sdk'",
            "claude exited unexpectedly (killed by signal 9)",
            "codex app-server exited unexpectedly (exit code 137)",
            "harness stream ended without Done",
            "harness binary not found: /usr/local/bin/claude",
            "@cursor/sdk failed to load: Cannot find package",
            "The previous Zeron process stopped before completing this turn.",
            "This Cursor conversation is still running in another process. Stop that run before retrying.",
            "The run hit the maximum number of turns.",
            // Plain failures with no transient signal.
            "The run ended with an error.",
            "Claude returned an unspecified error.",
            "",
        ] {
            assert_eq!(
                transient_provider_error(message),
                None,
                "should NOT be transient: {message}"
            );
        }
    }

    #[test]
    fn transient_status_code_needs_http_context() {
        assert!(has_server_status_code("api error (status 502)"));
        assert!(has_server_status_code("http 503 service unavailable"));
        assert!(has_server_status_code("error code 529"));
        assert!(has_server_status_code("response (500)"));
        assert!(!has_server_status_code("read 512 bytes from the file"));
        assert!(!has_server_status_code("line 540 of main.rs"));
        assert!(!has_server_status_code("port 5432 refused"));
        assert!(!has_server_status_code("x5000"));
    }
}
