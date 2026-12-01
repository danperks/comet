//! The phone's PR-link glyphs (the desktop's `crates/ui/src/pr_ref.rs`): a
//! link to a GitHub or Cursor Origin pull request gets a pull-request mark in
//! front of it, tinted by what the PR is doing — green open, violet merged,
//! red closed, grey draft.
//!
//! The phone has no `gh` or `origin`, so it asks the chat's host device
//! (`PullRequestState` / `OriginPullRequestState` over the relay). The cache
//! and its refresh policy match the desktop's: merged and closed are never
//! asked again, open and draft at most every [`OPEN_TTL`] while the
//! transcript is open, misses back off for [`MISS_TTL`], and a rate-limited
//! host parks every lookup.
//!
//! The mark only appears once the state is known, so a PR whose state can't
//! be read never leaves a gap in front of its link.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use zeron_proto::pr::{PrRef, PrState, PrStateReply, methods};

use super::display::ColorRole;

/// The icon a mark draws (the app's own pull-request glyph).
pub(crate) const ICON: &str = "pr-glyph";

const OPEN_TTL: Duration = Duration::from_secs(5 * 60);
const MISS_TTL: Duration = Duration::from_secs(15 * 60);
/// A lookup whose answer never came stops blocking its key after this.
const PENDING_TTL: Duration = Duration::from_secs(60);
const RATE_LIMIT_MAX_BACKOFF: Duration = Duration::from_secs(30 * 60);
/// How often an open transcript re-asks the open PRs it shows.
const REFRESH_TICK: Duration = Duration::from_secs(60);

/// The mark's tint. The phone's merged violet is its accent, as on the PR
/// badges.
pub(crate) fn tint(state: PrState) -> ColorRole {
    match state {
        PrState::Open => ColorRole::Success,
        PrState::Draft => ColorRole::TextSecondary,
        PrState::Merged => ColorRole::Accent,
        PrState::Closed => ColorRole::Danger,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Probe {
    Pending,
    Known(PrState),
    Miss,
}

struct Cache {
    entries: HashMap<PrRef, (Probe, Instant)>,
    parked_until: Option<Instant>,
}

fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(Cache {
            entries: HashMap::new(),
            parked_until: None,
        })
    })
}

fn lock() -> std::sync::MutexGuard<'static, Cache> {
    cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `pr`'s state, once known. Never blocks and never asks.
pub(crate) fn state(pr: &PrRef) -> Option<PrState> {
    match lock().entries.get(pr) {
        Some((Probe::Known(state), _)) => Some(*state),
        _ => None,
    }
}

/// Claim the right to ask about `pr`: on first sight, or once the answer held
/// is old enough to re-ask. A merged or closed PR never qualifies.
fn begin_probe(pr: &PrRef, now: Instant) -> bool {
    let mut cache = lock();
    if cache.parked_until.is_some_and(|until| until > now) {
        return false;
    }
    let age = |at: &Instant| now.saturating_duration_since(*at);
    match cache.entries.get(pr) {
        None => {}
        Some((Probe::Known(state), _)) if state.is_terminal() => return false,
        Some((Probe::Known(_), at)) if age(at) < OPEN_TTL => return false,
        Some((Probe::Miss, at)) if age(at) < MISS_TTL => return false,
        Some((Probe::Pending, at)) if age(at) < PENDING_TTL => return false,
        Some(_) => {}
    }
    cache.entries.insert(pr.clone(), (Probe::Pending, now));
    true
}

/// Fold one host reply into the cache; true when it changed what a mark
/// would show.
fn settle(pr: &PrRef, reply: Option<PrStateReply>) -> bool {
    let mut cache = lock();
    let probe = match reply {
        Some(PrStateReply {
            state: Some(state), ..
        }) => Probe::Known(state),
        Some(PrStateReply {
            retry_after_secs: Some(secs),
            ..
        }) => {
            let until = Instant::now() + Duration::from_secs(secs).min(RATE_LIMIT_MAX_BACKOFF);
            cache.parked_until = Some(cache.parked_until.map_or(until, |at| at.max(until)));
            // Not a verdict on this PR: ask again once the park expires.
            cache.entries.remove(pr);
            return false;
        }
        _ => Probe::Miss,
    };
    let was_known = matches!(cache.entries.get(pr), Some((Probe::Known(_), _)));
    let previous = cache.entries.insert(pr.clone(), (probe, Instant::now()));
    match probe {
        Probe::Known(state) => !matches!(previous, Some((Probe::Known(old), _)) if old == state),
        // A PR that stops answering keeps no mark it had.
        _ => was_known,
    }
}

/// Where one transcript's lookups go, and which PRs it has shown.
pub(crate) struct PrWatcher {
    source: Mutex<Option<(zeron_client::Client, String)>>,
    seen: Mutex<HashSet<PrRef>>,
    /// Ask the transcript to lay out rows referencing this PR again.
    changed: Box<dyn Fn(PrRef) + Send + Sync>,
    closed: AtomicBool,
    ticking: AtomicBool,
}

impl PrWatcher {
    pub fn new(changed: impl Fn(PrRef) + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            source: Mutex::new(None),
            seen: Mutex::new(HashSet::new()),
            changed: Box::new(changed),
            closed: AtomicBool::new(false),
            ticking: AtomicBool::new(false),
        })
    }

    /// Ask `device` (the chat's host) from now on, starting with every PR
    /// already shown.
    pub fn set_source(self: &Arc<Self>, client: zeron_client::Client, device: String) {
        *self.source.lock().unwrap() = Some((client, device));
        if !self.ticking.swap(true, Ordering::AcqRel) {
            let weak = Arc::downgrade(self);
            zeron_client::runtime::shared().spawn(refresh_loop(weak));
        }
        self.probe_due();
    }

    /// PRs a layout pass just prepared; new ones are asked at once.
    pub fn observe(self: &Arc<Self>, prs: Vec<PrRef>) {
        if prs.is_empty() {
            return;
        }
        let fresh: Vec<PrRef> = {
            let mut seen = self.seen.lock().unwrap();
            prs.into_iter()
                .filter(|pr| seen.insert(pr.clone()))
                .collect()
        };
        for pr in fresh {
            self.ask(pr);
        }
    }

    pub fn shutdown(&self) {
        self.closed.store(true, Ordering::Release);
    }

    fn probe_due(self: &Arc<Self>) {
        let seen: Vec<PrRef> = self.seen.lock().unwrap().iter().cloned().collect();
        for pr in seen {
            self.ask(pr);
        }
    }

    fn ask(self: &Arc<Self>, pr: PrRef) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        let Some((client, device)) = self.source.lock().unwrap().clone() else {
            return;
        };
        if !begin_probe(&pr, Instant::now()) {
            return;
        }
        let weak = Arc::downgrade(self);
        zeron_client::runtime::shared().spawn(async move {
            let params = serde_json::to_value(&pr).unwrap_or_default();
            let raw = client
                .host_call(&device, methods::for_forge(pr.forge), params)
                .await;
            let reply = raw
                .ok()
                .and_then(|value| serde_json::from_value::<PrStateReply>(value).ok());
            if settle(&pr, reply)
                && let Some(watcher) = weak.upgrade()
                && !watcher.closed.load(Ordering::Acquire)
            {
                (watcher.changed)(pr);
            }
        });
    }
}

async fn refresh_loop(weak: Weak<PrWatcher>) {
    loop {
        tokio::time::sleep(REFRESH_TICK).await;
        let Some(watcher) = weak.upgrade() else {
            return;
        };
        if watcher.closed.load(Ordering::Acquire) {
            return;
        }
        watcher.probe_due();
    }
}

/// Seed a state without asking a host. Tests use refs unique to themselves —
/// the cache is process-global.
#[cfg(test)]
pub(crate) fn insert_for_test(pr: &PrRef, state: PrState) {
    lock()
        .entries
        .insert(pr.clone(), (Probe::Known(state), Instant::now()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(name: &str) -> PrRef {
        zeron_proto::pr::parse_pr_url(&format!("https://cursor.com/codebase/marks/{name}/pull/1"))
            .unwrap()
    }

    #[test]
    fn only_what_can_change_is_asked_again() {
        let now = Instant::now();
        let merged = pr("merged");
        assert!(begin_probe(&merged, now));
        assert!(
            !begin_probe(&merged, now),
            "a lookup in flight is not repeated"
        );
        assert!(settle(
            &merged,
            Some(PrStateReply {
                state: Some(PrState::Merged),
                retry_after_secs: None
            })
        ));
        assert_eq!(state(&merged), Some(PrState::Merged));
        assert!(
            !begin_probe(&merged, now + OPEN_TTL * 100),
            "merged stays merged"
        );

        let open = pr("open");
        assert!(begin_probe(&open, now));
        let reply = || {
            Some(PrStateReply {
                state: Some(PrState::Open),
                retry_after_secs: None,
            })
        };
        assert!(settle(&open, reply()));
        assert!(
            !settle(&open, reply()),
            "an unchanged answer changes nothing"
        );
        assert!(!begin_probe(&open, Instant::now()));
        assert!(
            begin_probe(&open, Instant::now() + OPEN_TTL),
            "a stale open PR is re-asked"
        );

        let missing = pr("missing");
        assert!(begin_probe(&missing, now));
        assert!(!settle(&missing, None), "a first miss shows nothing new");
        assert_eq!(state(&missing), None);
        assert!(!begin_probe(&missing, Instant::now() + OPEN_TTL));
    }

    #[test]
    fn tints_match_the_pr_badges() {
        assert_eq!(tint(PrState::Open), ColorRole::Success);
        assert_eq!(tint(PrState::Merged), ColorRole::Accent);
        assert_eq!(tint(PrState::Closed), ColorRole::Danger);
        assert_eq!(tint(PrState::Draft), ColorRole::TextSecondary);
    }
}
