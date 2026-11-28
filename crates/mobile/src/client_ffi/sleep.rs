//! A sleeping chat's wording for the platform's banner (`zc::sleep`). The
//! sleep list itself comes from the host (`WatchSleeps`, through the host
//! bridge); wake badges are drawn by the layout engine.

use zeron_client as zc;

/// "Sleeping · wakes in 5 minutes", or "Waking up…" once the wake is due.
#[uniffi::export]
pub fn sleep_trailer_label(remaining_ms: i64) -> String {
    zc::sleep::trailer_label(remaining_ms)
}
