//! Per-chat computer-use approval, granted only by the user at the host.
//!
//! An agent asks with `ComputerUnlock`, which parks a request here and blocks.
//! The desktop UI follows `WatchComputerUse` (request metadata and approved
//! chats, nothing a caller could use to grant) and shows Approve / Deny. The
//! answer comes back through [`approve_from_desktop`] / [`deny_from_desktop`]:
//! plain Rust functions, not RPC methods, so they are reachable only from code
//! running in the engine's own process, and from a window in another process
//! through [`super::desktop_socket`], which answers only the app itself. The
//! IPC socket (which any local process, including the agent's own shell, can
//! dial), the relay, and `zeron mcp` have no path to them.
//!
//! Approvals are device-local (`{data_dir}/computer-use.json`), keyed by chat
//! id, and last until the user revokes them. They never enter the workspace
//! doc or the registry, so no other device or client has to decode them.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, watch};
use zeron_proto::computer_use::{ComputerApprovalRequest, ComputerUseState};

const FILE: &str = "computer-use.json";

/// The user's answer to one request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Approved,
    Denied,
}

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    approved: BTreeSet<String>,
}

struct Pending {
    request: ComputerApprovalRequest,
    resolver: oneshot::Sender<Decision>,
}

#[derive(Default)]
struct State {
    approved: BTreeSet<String>,
    pending: HashMap<String, Pending>,
}

struct Inner {
    path: Option<PathBuf>,
    state: Mutex<State>,
    tx: watch::Sender<ComputerUseState>,
}

/// This engine's approvals and open requests. Cheap to clone.
#[derive(Clone)]
pub struct ComputerApprovals {
    inner: Arc<Inner>,
}

impl Default for ComputerApprovals {
    /// In memory only, and not reachable from the desktop functions.
    fn default() -> Self {
        Self::build(None, BTreeSet::new())
    }
}

/// Every live engine's approvals in this process, for the desktop functions.
fn registry() -> &'static Mutex<Vec<Weak<Inner>>> {
    static REGISTRY: Mutex<Vec<Weak<Inner>>> = Mutex::new(Vec::new());
    &REGISTRY
}

fn live() -> Vec<ComputerApprovals> {
    let mut registry = registry().lock().unwrap_or_else(PoisonError::into_inner);
    registry.retain(|weak| weak.strong_count() > 0);
    registry
        .iter()
        .filter_map(Weak::upgrade)
        .map(|inner| ComputerApprovals { inner })
        .collect()
}

impl ComputerApprovals {
    /// Read this device's approvals and make them answerable from the desktop.
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join(FILE);
        let stored: Stored = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let approvals = Self::build(Some(path), stored.approved);
        registry()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Arc::downgrade(&approvals.inner));
        approvals
    }

    fn build(path: Option<PathBuf>, approved: BTreeSet<String>) -> Self {
        let tx = watch::channel(ComputerUseState {
            pending: Vec::new(),
            approved: approved.iter().cloned().collect(),
        })
        .0;
        Self {
            inner: Arc::new(Inner {
                path,
                state: Mutex::new(State {
                    approved,
                    pending: HashMap::new(),
                }),
                tx,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_approved(&self, chat_id: &str) -> bool {
        self.lock().approved.contains(chat_id)
    }

    pub fn subscribe(&self) -> watch::Receiver<ComputerUseState> {
        self.inner.tx.subscribe()
    }

    /// Park a request for `chat_id`. The request is withdrawn when the
    /// returned guard drops, however the wait ends.
    pub fn request(
        &self,
        chat_id: &str,
        reason: &str,
        now_ms: i64,
    ) -> (PendingGuard, oneshot::Receiver<Decision>) {
        let (resolver, decision) = oneshot::channel();
        let request = ComputerApprovalRequest {
            request_id: crate::new_id(),
            chat_id: chat_id.to_owned(),
            reason: reason.to_owned(),
            requested_at_ms: now_ms,
        };
        let request_id = request.request_id.clone();
        self.lock()
            .pending
            .insert(request_id.clone(), Pending { request, resolver });
        self.publish();
        let guard = PendingGuard {
            approvals: self.clone(),
            request_id,
        };
        (guard, decision)
    }

    /// Answer `request_id` and every other open request for the same chat.
    /// `false` when the request is gone or belongs to another chat.
    fn decide(&self, chat_id: &str, request_id: &str, decision: Decision) -> bool {
        let (resolved, approved) = {
            let mut state = self.lock();
            if state
                .pending
                .get(request_id)
                .is_none_or(|p| p.request.chat_id != chat_id)
            {
                return false;
            }
            let ids: Vec<String> = state
                .pending
                .iter()
                .filter(|(_, p)| p.request.chat_id == chat_id)
                .map(|(id, _)| id.clone())
                .collect();
            let resolved: Vec<Pending> = ids
                .iter()
                .filter_map(|id| state.pending.remove(id))
                .collect();
            if decision == Decision::Approved {
                state.approved.insert(chat_id.to_owned());
            }
            (resolved, state.approved.clone())
        };
        if decision == Decision::Approved {
            self.persist(&approved);
        }
        self.publish();
        for pending in resolved {
            let _ = pending.resolver.send(decision);
        }
        true
    }

    /// Withdraw a chat's approval. `false` when it had none.
    fn revoke(&self, chat_id: &str) -> bool {
        let approved = {
            let mut state = self.lock();
            if !state.approved.remove(chat_id) {
                return false;
            }
            state.approved.clone()
        };
        self.persist(&approved);
        self.publish();
        true
    }

    fn persist(&self, approved: &BTreeSet<String>) {
        let Some(path) = &self.inner.path else {
            return;
        };
        let stored = Stored {
            approved: approved.clone(),
        };
        let write = || -> std::io::Result<()> {
            let bytes = serde_json::to_vec_pretty(&stored).map_err(std::io::Error::other)?;
            let tmp = path.with_extension("json.tmp");
            std::fs::write(&tmp, bytes)?;
            std::fs::rename(&tmp, path)
        };
        if let Err(err) = write() {
            tracing::warn!(error = %err, path = %path.display(), "computer-use approvals not saved");
        }
    }

    fn publish(&self) {
        let state = {
            let state = self.lock();
            let mut pending: Vec<ComputerApprovalRequest> =
                state.pending.values().map(|p| p.request.clone()).collect();
            pending.sort_by(|a, b| {
                (a.requested_at_ms, &a.request_id).cmp(&(b.requested_at_ms, &b.request_id))
            });
            ComputerUseState {
                pending,
                approved: state.approved.iter().cloned().collect(),
            }
        };
        self.inner.tx.send_replace(state);
    }
}

/// Withdraws its request when dropped (answered, timed out, turn ended, or
/// the `ComputerUnlock` call was dropped because the agent went away).
pub struct PendingGuard {
    approvals: ComputerApprovals,
    request_id: String,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        let removed = self
            .approvals
            .lock()
            .pending
            .remove(&self.request_id)
            .is_some();
        if removed {
            self.approvals.publish();
        }
    }
}

/// The user clicked Approve on `request_id` in the host's desktop UI.
///
/// Only the desktop UI running in the same process as the engine may call
/// this: it is the approval, and nothing an agent can reach (IPC, relay, MCP)
/// leads here. `false` when no engine in this process has that request open.
pub fn approve_from_desktop(chat_id: &str, request_id: &str) -> bool {
    live()
        .iter()
        .any(|approvals| approvals.decide(chat_id, request_id, Decision::Approved))
}

/// The user clicked Deny on `request_id` in the host's desktop UI.
pub fn deny_from_desktop(chat_id: &str, request_id: &str) -> bool {
    live()
        .iter()
        .any(|approvals| approvals.decide(chat_id, request_id, Decision::Denied))
}

/// The user withdrew `chat_id`'s approval in the host's desktop UI.
pub fn revoke_from_desktop(chat_id: &str) -> bool {
    live()
        .iter()
        .fold(false, |any, approvals| approvals.revoke(chat_id) || any)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn approval_answers_every_request_for_the_chat_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let approvals = ComputerApprovals::load(dir.path());
        assert!(!approvals.is_approved("chat-a"));

        let (_first_guard, first) = approvals.request("chat-a", "drag the window", 1);
        let (_second_guard, second) = approvals.request("chat-a", "and again", 2);
        let (_other_guard, other) = approvals.request("chat-b", "unrelated", 3);
        let state = approvals.subscribe().borrow().clone();
        assert_eq!(state.pending.len(), 3);
        assert_eq!(state.pending[0].reason, "drag the window");
        let request_id = state.pending[0].request_id.clone();

        assert!(
            !approve_from_desktop("chat-b", &request_id),
            "a request only answers for its own chat"
        );
        assert!(approve_from_desktop("chat-a", &request_id));
        assert_eq!(first.await.unwrap(), Decision::Approved);
        assert_eq!(second.await.unwrap(), Decision::Approved);
        assert!(approvals.is_approved("chat-a"));
        assert!(!approvals.is_approved("chat-b"));
        let state = approvals.subscribe().borrow().clone();
        assert_eq!(state.approved, vec!["chat-a".to_owned()]);
        assert_eq!(state.pending.len(), 1, "chat-b is still waiting");
        drop(other);

        assert!(
            !approve_from_desktop("chat-a", &request_id),
            "an answered request cannot be answered again"
        );

        let reopened = ComputerApprovals::load(dir.path());
        assert!(
            reopened.is_approved("chat-a"),
            "approval survives a restart"
        );
    }

    #[tokio::test]
    async fn denial_and_revocation_leave_the_chat_unapproved() {
        let dir = tempfile::tempdir().unwrap();
        let approvals = ComputerApprovals::load(dir.path());
        let (_guard, decision) = approvals.request("chat-d", "why", 1);
        let request_id = approvals.subscribe().borrow().pending[0].request_id.clone();
        assert!(deny_from_desktop("chat-d", &request_id));
        assert_eq!(decision.await.unwrap(), Decision::Denied);
        assert!(!approvals.is_approved("chat-d"));

        let (_guard, decision) = approvals.request("chat-d", "why", 2);
        let request_id = approvals.subscribe().borrow().pending[0].request_id.clone();
        assert!(approve_from_desktop("chat-d", &request_id));
        assert_eq!(decision.await.unwrap(), Decision::Approved);
        assert!(revoke_from_desktop("chat-d"));
        assert!(!approvals.is_approved("chat-d"));
        assert!(!ComputerApprovals::load(dir.path()).is_approved("chat-d"));
        assert!(!revoke_from_desktop("chat-d"));
    }

    #[test]
    fn a_dropped_wait_withdraws_its_request() {
        let approvals = ComputerApprovals::default();
        let (guard, _decision) = approvals.request("chat-w", "why", 1);
        let request_id = approvals.subscribe().borrow().pending[0].request_id.clone();
        drop(guard);
        assert!(approvals.subscribe().borrow().pending.is_empty());
        assert!(!approve_from_desktop("chat-w", &request_id));
        assert!(!approvals.is_approved("chat-w"));
    }

    #[test]
    fn an_unregistered_hub_is_out_of_the_desktop_functions_reach() {
        let approvals = ComputerApprovals::default();
        let (_guard, _decision) = approvals.request("chat-u", "why", 1);
        let request_id = approvals.subscribe().borrow().pending[0].request_id.clone();
        assert!(!approve_from_desktop("chat-u", &request_id));
        assert!(approvals.decide("chat-u", &request_id, Decision::Approved));
        assert!(approvals.is_approved("chat-u"));
    }
}
