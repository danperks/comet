//! Per-workspace command and skill catalogs for the composer's `/` and `$`
//! popups. A provider probe spawns its CLI and opens a session (Cursor: ~5s
//! cold, longer in large repos), so a known catalog is answered immediately
//! and refreshed in the background; concurrent opens share one probe.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use tokio::time::Instant;
use zeron_harness::HarnessError;
use zeron_proto::HarnessId;

/// How long a catalog is served without starting a background refresh.
/// Provider plugin, account and workspace changes appear on the next open
/// after the refresh lands.
const FRESH_FOR: Duration = Duration::from_secs(30);

pub(crate) type CatalogResult<T> = Result<T, Arc<HarnessError>>;
type Probe<T> = Shared<BoxFuture<'static, CatalogResult<T>>>;
type Key = (HarnessId, PathBuf);

struct Slot<T> {
    /// Last successful catalog, the update generation it was probed under,
    /// and when it landed. A failed refresh keeps it.
    value: Option<(Instant, u64, T)>,
    probe: Option<Probe<T>>,
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self {
            value: None,
            probe: None,
        }
    }
}

pub(crate) struct CatalogCache<T> {
    slots: Mutex<HashMap<Key, Slot<T>>>,
}

impl<T> Default for CatalogCache<T> {
    fn default() -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
        }
    }
}

impl<T: Clone + Send + Sync + 'static> CatalogCache<T> {
    /// The catalog for `key`: cached when one was probed under `generation`
    /// (refreshing it in the background once stale), else the in-flight or a
    /// new probe. The probe runs detached, so a cancelled caller still fills
    /// the cache for the next open.
    pub(crate) async fn get(
        self: &Arc<Self>,
        key: Key,
        generation: u64,
        probe: impl FnOnce() -> BoxFuture<'static, Result<T, HarnessError>>,
    ) -> CatalogResult<T> {
        let pending = {
            let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            let slot = slots.entry(key.clone()).or_default();
            if let Some((at, probed, value)) = &slot.value
                && *probed == generation
            {
                let value = value.clone();
                if at.elapsed() >= FRESH_FOR && slot.probe.is_none() {
                    slot.probe = Some(self.start(key, generation, probe));
                }
                return Ok(value);
            }
            match &slot.probe {
                Some(pending) => pending.clone(),
                None => {
                    let pending = self.start(key, generation, probe);
                    slot.probe = Some(pending.clone());
                    pending
                }
            }
        };
        pending.await
    }

    fn start(
        self: &Arc<Self>,
        key: Key,
        generation: u64,
        probe: impl FnOnce() -> BoxFuture<'static, Result<T, HarnessError>>,
    ) -> Probe<T> {
        let probe = probe();
        let cache = self.clone();
        let task = tokio::spawn(async move {
            let result = probe.await.map_err(Arc::new);
            let mut slots = cache.slots.lock().unwrap_or_else(PoisonError::into_inner);
            let slot = slots.entry(key).or_default();
            slot.probe = None;
            if let Ok(value) = &result {
                slot.value = Some((Instant::now(), generation, value.clone()));
            }
            result
        });
        async move {
            task.await.unwrap_or_else(|error| {
                Err(Arc::new(HarnessError::Protocol(format!(
                    "catalog discovery task failed: {error}"
                ))))
            })
        }
        .boxed()
        .shared()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn counting(
        calls: &Arc<AtomicUsize>,
        result: Result<u32, &'static str>,
        delay: Duration,
    ) -> impl FnOnce() -> BoxFuture<'static, Result<u32, HarnessError>> + use<> {
        let calls = calls.clone();
        move || {
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(delay).await;
                result.map_err(|e| HarnessError::Protocol(e.into()))
            }
            .boxed()
        }
    }

    fn key() -> Key {
        (HarnessId::Cursor, PathBuf::from("/repo"))
    }

    #[tokio::test]
    async fn concurrent_cold_opens_share_one_probe() {
        let cache = Arc::new(CatalogCache::default());
        let calls = Arc::new(AtomicUsize::new(0));
        let (a, b) = tokio::join!(
            cache.get(key(), 0, counting(&calls, Ok(1), Duration::from_millis(20))),
            cache.get(key(), 0, counting(&calls, Ok(2), Duration::from_millis(20))),
        );
        assert_eq!((a.unwrap(), b.unwrap()), (1, 1));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn stale_catalog_answers_immediately_and_refreshes_once() {
        let cache = Arc::new(CatalogCache::default());
        let calls = Arc::new(AtomicUsize::new(0));
        let slow = Duration::from_secs(5);
        assert_eq!(
            cache
                .get(key(), 0, counting(&calls, Ok(1), Duration::ZERO))
                .await
                .unwrap(),
            1
        );
        // Fresh: no probe at all.
        assert_eq!(
            cache
                .get(key(), 0, counting(&calls, Ok(9), slow))
                .await
                .unwrap(),
            1
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        tokio::time::advance(FRESH_FOR).await;
        for _ in 0..3 {
            let started = tokio::time::Instant::now();
            assert_eq!(
                cache
                    .get(key(), 0, counting(&calls, Ok(2), slow))
                    .await
                    .unwrap(),
                1
            );
            assert_eq!(started.elapsed(), Duration::ZERO);
        }
        tokio::time::sleep(slow + Duration::from_millis(1)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            cache
                .get(key(), 0, counting(&calls, Ok(3), slow))
                .await
                .unwrap(),
            2
        );
    }

    #[tokio::test(start_paused = true)]
    async fn failed_refresh_keeps_the_last_catalog_and_cold_failure_is_not_cached() {
        let cache = Arc::new(CatalogCache::default());
        let calls = Arc::new(AtomicUsize::new(0));
        assert!(
            cache
                .get(key(), 0, counting(&calls, Err("down"), Duration::ZERO))
                .await
                .is_err()
        );
        assert_eq!(
            cache
                .get(key(), 0, counting(&calls, Ok(1), Duration::ZERO))
                .await
                .unwrap(),
            1
        );
        tokio::time::advance(FRESH_FOR).await;
        cache
            .get(key(), 0, counting(&calls, Err("down"), Duration::ZERO))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(
            cache
                .get(key(), 0, counting(&calls, Ok(5), Duration::ZERO))
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn harness_update_invalidates_and_workspaces_are_separate() {
        let cache = Arc::new(CatalogCache::default());
        let calls = Arc::new(AtomicUsize::new(0));
        let other = (HarnessId::Cursor, PathBuf::from("/other"));
        cache
            .get(key(), 0, counting(&calls, Ok(1), Duration::ZERO))
            .await
            .unwrap();
        assert_eq!(
            cache
                .get(other, 0, counting(&calls, Ok(2), Duration::ZERO))
                .await
                .unwrap(),
            2
        );
        assert_eq!(
            cache
                .get(key(), 1, counting(&calls, Ok(3), Duration::ZERO))
                .await
                .unwrap(),
            3
        );
    }

    #[tokio::test]
    async fn cancelled_caller_still_fills_the_cache() {
        let cache = Arc::new(CatalogCache::default());
        let calls = Arc::new(AtomicUsize::new(0));
        let caller = tokio::spawn({
            let cache = cache.clone();
            let probe = counting(&calls, Ok(7), Duration::from_millis(20));
            async move { cache.get(key(), 0, probe).await }
        });
        tokio::time::sleep(Duration::from_millis(5)).await;
        caller.abort();
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(
            cache
                .get(key(), 0, counting(&calls, Ok(8), Duration::ZERO))
                .await
                .unwrap(),
            7
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
