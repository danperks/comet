use crate::HarnessError;
pub(crate) use crate::catalog::Catalog;
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};

/// The SDK's saved login (`Cursor.auth.login`'s default store).
pub(crate) fn sdk_auth_file() -> std::path::PathBuf {
    sdk_auth_file_in(&crate::executable::home_or_current_dir())
}

/// The SDK's saved login path under `home`.
pub(crate) fn sdk_auth_file_in(home: &std::path::Path) -> std::path::PathBuf {
    home.join(".cursor/sdk/auth.json")
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

/// Parse an unexpired `apiKey` from a Cursor SDK `auth.json` payload.
/// Returns `None` when malformed, empty, or `apiKeyExpiresAtMs` is not in the
/// future. Never logs the key.
pub(crate) fn parse_sdk_api_key(bytes: &[u8], now_ms: u128) -> Option<String> {
    let value = serde_json::from_slice::<serde_json::Value>(bytes).ok()?;
    let api_key = value
        .get("apiKey")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    if let Some(expires_at) = value.get("apiKeyExpiresAtMs").and_then(|v| v.as_i64())
        && i128::from(expires_at) <= now_ms as i128
    {
        return None;
    }
    Some(api_key.to_owned())
}

/// Read an unexpired `apiKey` from `$HOME/.cursor/sdk/auth.json` under `home`.
/// Returns `None` when missing, unreadable, malformed, empty, or expired.
pub(crate) fn read_sdk_api_key_in(home: &std::path::Path) -> Option<String> {
    let bytes = crate::bounded_file::read(&sdk_auth_file_in(home), 1024 * 1024).ok()?;
    parse_sdk_api_key(&bytes, now_ms())
}

/// Hash (never log) the SDK's auth inputs. Contents, not mtime, detect atomic
/// account swaps. Expiry crossing also invalidates the prior account's cache.
pub(crate) fn credential_context() -> Result<[u8; 32], HarnessError> {
    let bytes = match std::fs::read(sdk_auth_file()) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e.into()),
    };
    let expiry = serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()
        .and_then(|v| v.get("apiKeyExpiresAtMs").and_then(|v| v.as_u64()));
    let expired = expiry.is_some_and(|at| now_ms() >= u128::from(at));
    let mut hash = Sha256::new();
    hash.update(bytes);
    hash.update([u8::from(expired)]);
    let mut env: Vec<_> = std::env::vars_os()
        .filter(|(key, _)| key.to_string_lossy().starts_with("CURSOR_"))
        .collect();
    env.sort();
    for (key, value) in env {
        hash.update(key.as_encoded_bytes());
        hash.update([0]);
        hash.update(value.as_encoded_bytes());
        hash.update([0]);
    }
    Ok(hash.finalize().into())
}
