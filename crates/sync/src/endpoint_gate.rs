//! Back off from sync endpoints an edge can't serve.
//!
//! An edge from an older release answers the newer HTTP sync routes with
//! 404/405/501, or answers 200 with a body this client can't parse, or
//! serves a checkpoint the local doc can't import. None of those change on
//! the next attempt, and the next attempt comes at the socket's reconnect
//! cadence (≤16 s) — so a mismatched client/edge pair cost the edge a
//! request per endpoint every few seconds, multi-MB checkpoint and registry
//! downloads included, for as long as the app ran.
//!
//! A gate closes its endpoint for a window that starts at 30 s and doubles
//! up to 30 min, and resets on the first success. Retries inside a window
//! are skipped, so the caller's per-failure warning fires once per window. A
//! healthy edge never closes a gate.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;

use crate::chat_frames::StateHeader;
use crate::types::SyncError;

const BASE: Duration = Duration::from_secs(30);
const CAP: Duration = Duration::from_secs(30 * 60);

/// Whether `err` is an HTTP status saying the edge has no such route, in the
/// shape the HTTP transports report non-success statuses
/// (`Protocol("chat push http 404 Not Found")`).
pub(crate) fn is_unsupported(err: &SyncError) -> bool {
    let SyncError::Protocol(message) = err else {
        return false;
    };
    message
        .split_once(" http ")
        .and_then(|(_, status)| status.get(..3))
        .and_then(|code| code.parse::<u16>().ok())
        .is_some_and(|code| matches!(code, 404 | 405 | 501))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Default)]
struct Window {
    failures: u32,
    until: Option<Instant>,
}

impl Window {
    fn remaining(&self) -> Duration {
        self.until.map_or(Duration::ZERO, |until| {
            until.saturating_duration_since(Instant::now())
        })
    }

    fn extend(&mut self) -> Duration {
        let window = BASE.saturating_mul(1 << self.failures.min(16)).min(CAP);
        self.failures = self.failures.saturating_add(1);
        self.until = Some(Instant::now() + window);
        window
    }
}

/// One HTTP sync endpoint (`chat2 push`, `registry pull`, …).
pub(crate) struct EndpointGate {
    name: &'static str,
    window: Mutex<Window>,
}

impl EndpointGate {
    pub(crate) fn new(name: &'static str) -> Self {
        Self {
            name,
            window: Mutex::new(Window::default()),
        }
    }

    /// Whether a request to this endpoint may go out now.
    pub(crate) fn open(&self) -> bool {
        lock(&self.window).remaining().is_zero()
    }

    /// Close the gate if `err` says the edge doesn't serve this endpoint.
    pub(crate) fn note(&self, err: &SyncError) {
        if is_unsupported(err) {
            self.close(err);
        }
    }

    /// Close the gate for the next window (e.g. an unparseable body).
    pub(crate) fn close(&self, reason: &dyn std::fmt::Display) {
        let window = lock(&self.window).extend();
        tracing::info!(
            endpoint = self.name,
            %reason,
            retry_in_secs = window.as_secs(),
            "sync: edge can't serve this endpoint; backing off"
        );
    }

    /// The endpoint answered: forget earlier failures.
    pub(crate) fn reset(&self) {
        *lock(&self.window) = Window::default();
    }
}

/// The last checkpoint an edge advertised that the local doc couldn't
/// import. Refetching the same bytes can't succeed, so the same
/// `(checkpointSeq, checkpointSize)` isn't fetched again until its window
/// elapses; a different checkpoint is fetched at once.
#[derive(Default)]
pub(crate) struct CheckpointGate {
    failed: Mutex<Option<((u64, u64), Window)>>,
    /// A checkpoint that imported cleanly yet left rows parked on history it
    /// doesn't hold (the host never pushed it). Fetching it again can't fill
    /// the hole either, so it isn't downloaded again; a newer one is.
    left_gap: Mutex<Option<(u64, u64)>>,
}

fn version(state: &StateHeader) -> (u64, u64) {
    (state.checkpoint_seq, state.checkpoint_size)
}

impl CheckpointGate {
    /// Whether to skip fetching the checkpoint `state` advertises.
    pub(crate) fn skip(&self, state: &StateHeader) -> bool {
        lock(&self.failed).as_ref().is_some_and(|(failed, window)| {
            *failed == version(state) && !window.remaining().is_zero()
        })
    }

    pub(crate) fn failed(&self, state: &StateHeader) {
        let mut failed = lock(&self.failed);
        if failed.as_ref().is_none_or(|(v, _)| *v != version(state)) {
            *failed = Some((version(state), Window::default()));
        }
        let window = failed.as_mut().expect("set above").1.extend();
        tracing::info!(
            checkpoint_seq = state.checkpoint_seq,
            checkpoint_size = state.checkpoint_size,
            retry_in_secs = window.as_secs(),
            "chat2: not refetching a checkpoint that failed to import"
        );
    }

    pub(crate) fn imported(&self) {
        *lock(&self.failed) = None;
    }

    /// The checkpoint `state` advertises was imported and rows still park on
    /// history missing from the room.
    pub(crate) fn left_gap(&self, state: &StateHeader) {
        let mut left = lock(&self.left_gap);
        if *left != Some(version(state)) {
            tracing::info!(
                checkpoint_seq = state.checkpoint_seq,
                checkpoint_size = state.checkpoint_size,
                "chat2: checkpoint doesn't hold the missing history; not refetching it"
            );
        }
        *left = Some(version(state));
    }

    /// Whether `state`'s checkpoint is the one that already left a gap.
    pub(crate) fn is_futile(&self, state: &StateHeader) -> bool {
        *lock(&self.left_gap) == Some(version(state))
    }

    /// Sit out what's left of a failed checkpoint's window before the next
    /// dial — every dial would re-read the same state and skip the same
    /// fetch. Not cut short by wake events: those don't change the
    /// checkpoint. True if shutdown was requested meanwhile.
    pub(crate) async fn hold(&self, shutdown: &mut watch::Receiver<bool>) -> bool {
        let wait = lock(&self.failed)
            .as_ref()
            .map_or(Duration::ZERO, |(_, window)| window.remaining());
        if wait.is_zero() {
            return false;
        }
        tokio::select! {
            _ = tokio::time::sleep(wait) => false,
            _ = shutdown.wait_for(|stop| *stop) => true,
        }
    }
}

/// A chat client's gates over the chat2 HTTP surface.
pub(crate) struct ChatGates {
    pub(crate) push: EndpointGate,
    pub(crate) pull: EndpointGate,
    pub(crate) checkpoint: CheckpointGate,
}

impl Default for ChatGates {
    fn default() -> Self {
        Self {
            push: EndpointGate::new("chat2 push"),
            pull: EndpointGate::new("chat2 pull"),
            checkpoint: CheckpointGate::default(),
        }
    }
}

/// A registry client's gates over the registry HTTP surface.
pub(crate) struct RegistryGates {
    pub(crate) push: EndpointGate,
    pub(crate) pull: EndpointGate,
}

impl Default for RegistryGates {
    fn default() -> Self {
        Self {
            push: EndpointGate::new("registry push"),
            pull: EndpointGate::new("registry pull"),
        }
    }
}

#[cfg(test)]
mod tests;
