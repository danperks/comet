//! Direct connections for a device that only reaches out — a phone. It joins
//! the same signaling as every engine (advertising no services) and pairs
//! with the user's other devices on demand; anything a peer tries to open on
//! it is refused.
//!
//! Signaling itself is on demand too: the coordinator socket (and its 10 s
//! keepalive) is open only while something holds a [`DirectLease`] — a
//! terminal on screen, a warm-up ahead of one — and for [`SIGNALING_IDLE`]
//! after the last lease drops. A phone with no terminal open keeps no
//! socket here at all.
//!
//! A phone's network changes under it (Wi-Fi to cellular, a dead zone) and
//! the OS suspends it in the background. [`ViewerPeers::network_changed`] and
//! [`ViewerPeers::foreground`] drop the connections that can't have survived
//! (their streams end at once, so whatever rides them falls back without
//! waiting for silence detection), redial signaling, and tell the users of
//! [`ViewerPeers::changed`] to try the direct path again now.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

use crate::catalog::Catalog;
use crate::mux::{BoxIo, Connector, Stream};
use crate::peer::Peers;
use crate::signaling;

/// Back from the background after this long, a suspended phone's
/// connections are presumed dead (NAT bindings and ICE consent lapse).
const SUSPENSION_SURVIVES: Duration = Duration::from_secs(8);
/// Signaling stays up this long after the last lease drops (a terminal
/// closed and reopened inside it pairs instantly).
pub const SIGNALING_IDLE: Duration = Duration::from_secs(30);
/// How long a [`ViewerPeers::warm`] holds signaling open on its own.
const WARM_HOLD: Duration = Duration::from_secs(60);

/// Serves nothing: a viewer device only opens streams.
struct Refuse;

#[async_trait::async_trait]
impl Connector for Refuse {
    async fn connect(&self, _service: &str) -> anyhow::Result<BoxIo> {
        anyhow::bail!("this device doesn't serve streams")
    }
}

/// Who wants signaling up right now (lease count → the gate the signaling
/// loop watches).
struct Demand {
    leases: AtomicUsize,
    wanted: watch::Sender<bool>,
    /// Bumped on every release so a stale idle timer stands down.
    release_gen: AtomicU64,
    runtime: tokio::runtime::Handle,
    wake: Arc<Notify>,
    idle: Duration,
}

impl Demand {
    fn acquire(self: &Arc<Self>) -> DirectLease {
        if self.leases.fetch_add(1, Ordering::AcqRel) == 0 {
            self.release_gen.fetch_add(1, Ordering::AcqRel);
            self.wanted.send_replace(true);
            // Skip the reconnect pacing: demand just arrived.
            self.wake.notify_one();
        }
        DirectLease {
            demand: self.clone(),
        }
    }

    fn release(self: &Arc<Self>) {
        if self.leases.fetch_sub(1, Ordering::AcqRel) != 1 {
            return;
        }
        let generation = self.release_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let demand = self.clone();
        self.runtime.spawn(async move {
            tokio::time::sleep(demand.idle).await;
            if demand.release_gen.load(Ordering::Acquire) == generation
                && demand.leases.load(Ordering::Acquire) == 0
            {
                demand.wanted.send_replace(false);
            }
        });
    }
}

/// Keeps signaling up while held (see the module docs).
pub struct DirectLease {
    demand: Arc<Demand>,
}

impl Drop for DirectLease {
    fn drop(&mut self) {
        self.demand.release();
    }
}

#[derive(Clone)]
pub struct ViewerPeers {
    /// Calls arrive from platform threads: background work goes here.
    runtime: tokio::runtime::Handle,
    peers: Peers,
    wake: Arc<Notify>,
    changes: Arc<watch::Sender<u64>>,
    demand: Arc<Demand>,
    resting: Arc<watch::Sender<bool>>,
    stop: CancellationToken,
}

impl ViewerPeers {
    /// Join signaling as `device_id` on `runtime` — on demand (see
    /// [`Self::lease`]). `catalog_file` keeps the (unused) preview names a
    /// catalog needs.
    pub fn start(
        runtime: &tokio::runtime::Handle,
        device_id: String,
        device_name: String,
        catalog_file: PathBuf,
        signaling: signaling::Config,
    ) -> anyhow::Result<Self> {
        Self::start_with_idle(
            runtime,
            device_id,
            device_name,
            catalog_file,
            signaling,
            SIGNALING_IDLE,
        )
    }

    /// [`Self::start`] with the post-lease idle window (tests).
    pub fn start_with_idle(
        runtime: &tokio::runtime::Handle,
        device_id: String,
        device_name: String,
        catalog_file: PathBuf,
        signaling: signaling::Config,
        idle: Duration,
    ) -> anyhow::Result<Self> {
        let catalog = Catalog::open(catalog_file, device_id.clone(), device_name)?;
        let stop = CancellationToken::new();
        let (mut peers, outgoing) = {
            let _entered = runtime.enter();
            Peers::new(device_id, Arc::new(Refuse), stop.child_token())
        };
        let _ = peers.set_relay_config(signaling.clone());
        let wake = Arc::new(Notify::new());
        let (wanted_tx, wanted_rx) = watch::channel(false);
        let demand = Arc::new(Demand {
            leases: AtomicUsize::new(0),
            wanted: wanted_tx,
            release_gen: AtomicU64::new(0),
            runtime: runtime.clone(),
            wake: wake.clone(),
            idle,
        });
        let (resting, rest) = watch::channel(false);
        runtime.spawn(signaling::run_gated(
            signaling,
            catalog,
            peers.clone(),
            outgoing,
            stop.child_token(),
            wake.clone(),
            wanted_rx,
            rest,
        ));
        Ok(Self {
            runtime: runtime.clone(),
            peers,
            wake,
            changes: Arc::new(watch::channel(0).0),
            demand,
            resting: Arc::new(resting),
            stop,
        })
    }

    /// Hold signaling open (a terminal on screen). Signaling closes
    /// [`SIGNALING_IDLE`] after the last lease drops.
    pub fn lease(&self) -> DirectLease {
        self.demand.acquire()
    }

    /// Whether the coordinator socket is wanted right now (tests,
    /// diagnostics).
    pub fn signaling_wanted(&self) -> bool {
        *self.demand.wanted.borrow()
    }

    /// A direct connection to `device` is open right now.
    pub async fn ready(&self, device: &str) -> bool {
        self.peers.ready(device).await.is_some()
    }

    /// Open `service` on `device`, pairing first when needed (bounded).
    pub async fn open(&self, device: &str, service: &str) -> anyhow::Result<Stream> {
        self.peers.open(device, service, false).await
    }

    /// Pair with `device` in the background, so a stream opened shortly
    /// after finds the connection up. Holds signaling for [`WARM_HOLD`].
    pub fn warm(&self, device: &str) {
        let lease = self.lease();
        let peers = self.peers.clone();
        let device = device.to_owned();
        self.runtime.spawn(async move {
            if let Err(error) = peers.connect(&device).await {
                tracing::debug!(%error, "direct connection warm-up failed");
            }
            tokio::time::sleep(WARM_HOLD).await;
            drop(lease);
        });
    }

    /// Nothing is using the connection to `device`: close it, so its ICE keepalives
    /// stop waking the radio. A later [`Self::open`] pairs again. Left alone if
    /// another stream (a terminal) still rides it.
    pub fn release_if_idle(&self, device: &str) {
        let peers = self.peers.clone();
        let device = device.to_owned();
        self.runtime.spawn(async move {
            if peers.ready(&device).await.is_some_and(|mux| mux.stream_count() == 0) {
                peers.remove(&device).await;
            }
        });
    }

    /// The device's network changed: every connection's path is gone.
    pub fn network_changed(&self) {
        let peers = self.peers.clone();
        self.runtime.spawn(async move { peers.clear().await });
        self.wake.notify_one();
        self.changes.send_modify(|n| *n += 1);
    }

    /// Back in front after `away` in the background.
    pub fn foreground(&self, away: Duration) {
        if away >= SUSPENSION_SURVIVES {
            let peers = self.peers.clone();
            self.runtime.spawn(async move { peers.clear().await });
        }
        self.wake.notify_one();
        self.changes.send_modify(|n| *n += 1);
    }

    /// Nobody's using this device: close signaling and every connection, and open
    /// nothing until told otherwise. Each one would otherwise keep the radio up.
    pub fn rest(&self, rest: bool) {
        self.resting.send_replace(rest);
    }

    /// Resolves at the next network change or return to the foreground.
    pub async fn changed(&self) {
        let mut changes = self.changes.subscribe();
        let _ = changes.changed().await;
    }

    pub fn stop(&self) {
        self.stop.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoToken;

    #[async_trait::async_trait]
    impl signaling::TokenSource for NoToken {
        async fn token(&self) -> anyhow::Result<String> {
            anyhow::bail!("unreachable in this test")
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn signaling_is_wanted_only_while_leased_plus_the_idle_window() {
        let dir = tempfile::tempdir().unwrap();
        let peers = ViewerPeers::start_with_idle(
            &tokio::runtime::Handle::current(),
            "ios-test".into(),
            "iPhone".into(),
            dir.path().join("catalog.json"),
            signaling::Config {
                edge_url: "http://127.0.0.1:9".into(),
                org_id: "org".into(),
                tokens: Arc::new(NoToken),
            },
            Duration::from_millis(200),
        )
        .unwrap();
        assert!(!peers.signaling_wanted(), "nothing wants it at start");
        let a = peers.lease();
        let b = peers.lease();
        assert!(peers.signaling_wanted());
        drop(a);
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(peers.signaling_wanted(), "a lease is still held");
        drop(b);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(peers.signaling_wanted(), "idle window still running");
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!peers.signaling_wanted(), "released after the idle window");
        // Re-leasing inside a pending idle timer keeps it up.
        let c = peers.lease();
        drop(c);
        let _d = peers.lease();
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(peers.signaling_wanted(), "a stale idle timer stands down");
        peers.stop();
    }
}
