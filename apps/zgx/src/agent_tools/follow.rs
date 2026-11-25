//! Following a watch that each chat's host answers (`WatchSecureInput`,
//! `WatchSleeps`): what it lists lives in that host's engine, so this
//! device's engine only knows about the chats this device hosts. (The GPUI
//! app's crates/ui/src/host_follow.rs.)
//!
//! Each is followed on this device's engine always and, through it
//! (`targetDeviceId`), on the other devices the scripts name
//! (`fork.agent_tools.follow`, ui/screens/agent_tools.luau `remote_hosts`:
//! the open chat's host and any host running a turn). A host no longer named
//! is let go, and what it listed goes with it.
//!
//! A host's stream that ends (it went away, or it's from before the watch
//! existed) is asked for again while the host is still named: after 2 s if
//! it had listed anything, else doubling to 30 s. That's a reconnect's
//! back-off, not a poll: nothing is asked while a stream is open.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::time::Duration;

use serde_json::{Value as Json, json};

use crate::engine::{self, rpc::{Rpc, Watch}};

const RETRY_DELAY: Duration = Duration::from_secs(2);
/// Ceiling on the wait for a host that has yet to list anything.
const REMOTE_RETRY_MAX: Duration = Duration::from_secs(30);

/// Hears each frame with the engine it came from (`None`: this device's),
/// and `None` in place of a frame when that engine's stream ends or it is
/// no longer followed.
type Listed = Rc<dyn Fn(Option<&str>, Option<Json>)>;

struct Follow {
    method: &'static str,
    listed: Listed,
    rpc: RefCell<Option<Rpc>>,
    local: RefCell<Option<Watch>>,
    /// Each host followed: which try this is (a retry from an older one does
    /// nothing), and its stream while it's open.
    remote: RefCell<BTreeMap<String, (u64, Option<Watch>)>>,
    tries: Cell<u64>,
}

thread_local! {
    /// The hosts each window names (by its number).
    static NAMED: RefCell<BTreeMap<u64, BTreeSet<String>>> = const { RefCell::new(BTreeMap::new()) };
    static FOLLOWS: RefCell<Vec<Rc<Follow>>> = const { RefCell::new(Vec::new()) };
}

/// Follow `method` for the life of the app, across the engine's restarts.
pub(crate) fn install(method: &'static str, listed: impl Fn(Option<&str>, Option<Json>) + 'static) {
    let follow = Rc::new(Follow {
        method,
        listed: Rc::new(listed),
        rpc: RefCell::default(),
        local: RefCell::default(),
        remote: RefCell::default(),
        tries: Cell::new(0),
    });
    FOLLOWS.with(|follows| follows.borrow_mut().push(follow.clone()));
    let weak = Rc::downgrade(&follow);
    engine::get().on_connect(move |rpc| {
        if let Some(follow) = weak.upgrade() {
            follow.connected(rpc);
        }
    });
}

/// A watch only this device's engine answers (what it says is about this
/// Mac: `WatchOpenUrl`, `WatchNotifyUser`), followed for the life of the
/// app. `heard(first, frame)`: `first` for the frame a subscription opens
/// with, which is the latest thing already said, not something new.
///
/// One that ends while its connection stands (the registry's relay, signed
/// out) is asked for again as a host's is: after 2 s if it had said
/// anything, else doubling to 30 s.
pub(crate) fn local(method: &'static str, heard: impl Fn(bool, Json) + 'static) {
    let local = Rc::new(Local { method, heard: Box::new(heard), watch: RefCell::default(), tries: Cell::new(0) });
    engine::get().on_connect(move |rpc| local.start(rpc, RETRY_DELAY));
}

struct Local {
    method: &'static str,
    heard: Box<dyn Fn(bool, Json)>,
    watch: RefCell<Option<Watch>>,
    /// Which try this is: a retry from an older one does nothing.
    tries: Cell<u64>,
}

impl Local {
    fn start(self: &Rc<Self>, rpc: &Rpc, delay: Duration) {
        let try_id = self.tries.get() + 1;
        self.tries.set(try_id);
        let first = Cell::new(true);
        let answered = Rc::new(Cell::new(false));
        let (on_item, said) = (self.clone(), answered.clone());
        let (on_end, connection) = (self.clone(), rpc.clone());
        let watch = rpc.watch_ending(
            self.method,
            json!({}),
            move |frame| {
                said.set(true);
                (on_item.heard)(first.replace(false), frame);
            },
            move |why| {
                // (Its next connection follows it again.)
                if why == "closed" {
                    return;
                }
                let delay = next_delay(delay, answered.get());
                engine::get().spawn(async move {
                    zgx::timer::sleep(delay).await;
                    if on_end.tries.get() == try_id && !connection.is_closed() {
                        on_end.start(&connection, delay);
                    }
                });
            },
        );
        *self.watch.borrow_mut() = Some(watch);
    }
}

/// The other devices `window` names from now on: every window's are followed.
pub(crate) fn set_hosts(window: u64, hosts: BTreeSet<String>) {
    let changed = NAMED.with(|named| {
        let mut named = named.borrow_mut();
        let before = wanted_of(&named);
        named.insert(window, hosts);
        before != wanted_of(&named)
    });
    if changed {
        let follows = FOLLOWS.with(|follows| follows.borrow().clone());
        for follow in follows {
            follow.sync();
        }
    }
}

/// Every window's hosts, as one set.
fn wanted_of(named: &BTreeMap<u64, BTreeSet<String>>) -> BTreeSet<String> {
    named.values().flatten().cloned().collect()
}

/// Which hosts to let go and which to start on, to follow `wanted`.
fn plan<'a>(wanted: &'a BTreeSet<String>, followed: impl Iterator<Item = &'a String>) -> (Vec<String>, Vec<String>) {
    let followed: BTreeSet<&String> = followed.collect();
    let stop = followed.iter().filter(|host| !wanted.contains(**host)).map(|host| (*host).clone()).collect();
    let start = wanted.iter().filter(|host| !followed.contains(host)).cloned().collect();
    (stop, start)
}

/// The wait before a host's ended stream is asked for again.
fn next_delay(delay: Duration, answered: bool) -> Duration {
    if answered { RETRY_DELAY } else { (delay * 2).min(REMOTE_RETRY_MAX) }
}

impl Follow {
    fn connected(self: &Rc<Self>, rpc: &Rpc) {
        *self.rpc.borrow_mut() = Some(rpc.clone());
        // (The last connection's streams ended with it, each saying so.)
        self.remote.borrow_mut().clear();
        let local = self.watch(rpc, None, RETRY_DELAY);
        *self.local.borrow_mut() = Some(local);
        self.sync();
    }

    fn sync(self: &Rc<Self>) {
        let Some(rpc) = self.rpc.borrow().clone().filter(|rpc| !rpc.is_closed()) else {
            return;
        };
        let wanted = NAMED.with(|named| wanted_of(&named.borrow()));
        let (stop, start) = plan(&wanted, self.remote.borrow().keys());
        for host in stop {
            let gone = self.remote.borrow_mut().remove(&host);
            drop(gone);
            (self.listed)(Some(&host), None);
        }
        for host in start {
            self.start(&rpc, host, RETRY_DELAY);
        }
    }

    fn start(self: &Rc<Self>, rpc: &Rpc, host: String, delay: Duration) {
        let try_id = self.tries.get() + 1;
        self.tries.set(try_id);
        // (Its place first: a stream that ends at once finds its try there.)
        self.remote.borrow_mut().insert(host.clone(), (try_id, None));
        let watch = self.watch(rpc, Some((host.clone(), try_id)), delay);
        if let Some(entry) = self.remote.borrow_mut().get_mut(&host).filter(|entry| entry.0 == try_id) {
            entry.1 = Some(watch);
        }
    }

    fn watch(self: &Rc<Self>, rpc: &Rpc, host: Option<(String, u64)>, delay: Duration) -> Watch {
        let params = match &host {
            Some((host, _)) => json!({ "targetDeviceId": host }),
            None => json!({}),
        };
        let answered = Rc::new(Cell::new(false));
        let (heard, on_item, name) = (answered.clone(), Rc::downgrade(self), host.as_ref().map(|(host, _)| host.clone()));
        let (on_end, connection) = (Rc::downgrade(self), rpc.clone());
        rpc.watch_ending(
            self.method,
            params,
            move |item| {
                heard.set(true);
                if let Some(follow) = on_item.upgrade() {
                    (follow.listed)(name.as_deref(), Some(item));
                }
            },
            move |why| {
                let Some(follow) = on_end.upgrade() else { return };
                (follow.listed)(host.as_ref().map(|(host, _)| host.as_str()), None);
                // (This device's own is followed again by its next connection.)
                let Some((host, try_id)) = host else { return };
                if why == "closed" {
                    return;
                }
                let delay = next_delay(delay, answered.get());
                let again = follow.clone();
                engine::get().spawn(async move {
                    zgx::timer::sleep(delay).await;
                    let current = again.rpc.borrow().as_ref().is_some_and(|rpc| rpc.same(&connection) && !rpc.is_closed());
                    let wanted = again.remote.borrow().get(&host).is_some_and(|entry| entry.0 == try_id);
                    if current && wanted {
                        again.start(&connection, host, delay);
                    }
                });
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(hosts: &[&str]) -> BTreeSet<String> {
        hosts.iter().map(|host| (*host).to_owned()).collect()
    }

    /// A host no longer named is let go, a new one started on, and one
    /// already followed left as it is.
    #[test]
    fn only_the_hosts_that_changed_are_started_or_let_go() {
        let followed = set(&["laptop", "server"]);
        let (stop, start) = plan(&set(&["server", "studio"]), followed.iter());
        assert_eq!(stop, ["laptop"]);
        assert_eq!(start, ["studio"]);
        let (stop, start) = plan(&followed, followed.iter());
        assert!(stop.is_empty() && start.is_empty());
        let (stop, start) = plan(&set(&[]), followed.iter());
        assert_eq!(stop, ["laptop", "server"]);
        assert!(start.is_empty());
    }

    /// Each window names its own hosts; all of them are followed, and one
    /// window naming fewer lets go only what no other window names.
    #[test]
    fn every_windows_hosts_are_followed() {
        let mut named = BTreeMap::new();
        named.insert(0, set(&["laptop", "server"]));
        named.insert(1, set(&["server", "studio"]));
        assert_eq!(wanted_of(&named), set(&["laptop", "server", "studio"]));
        named.insert(0, set(&[]));
        assert_eq!(wanted_of(&named), set(&["server", "studio"]));
    }

    /// A host that listed something and dropped is asked again soon; one
    /// that never answered (out of reach, or from before the watch existed)
    /// less and less often, to every 30 s.
    #[test]
    fn a_host_that_never_answered_is_asked_less_often() {
        assert_eq!(next_delay(Duration::from_secs(16), true), RETRY_DELAY);
        let mut delay = RETRY_DELAY;
        let mut waits = Vec::new();
        for _ in 0..6 {
            delay = next_delay(delay, false);
            waits.push(delay.as_secs());
        }
        assert_eq!(waits, [4, 8, 16, 30, 30, 30]);
    }
}
