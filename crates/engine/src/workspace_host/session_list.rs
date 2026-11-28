//! The account's session-list display choices on the synced registry:
//! `SetSessionListDisplay` writes the ones that changed,
//! `WatchSessionListDisplay` follows them, so the sidebar looks the same on
//! every device the user signs in to.

use std::sync::Arc;

use futures::StreamExt;
use futures::stream::BoxStream;
use zeron_proto::session_list::{SessionListDisplay, SessionListFrame, methods};
use zeron_rpc::{RpcError, RpcReply, parse_params};

use super::{WorkspaceHost, WorkspaceHostInner, lock};

pub fn handles(method: &str) -> bool {
    matches!(
        method,
        methods::SET_SESSION_LIST_DISPLAY | methods::WATCH_SESSION_LIST_DISPLAY
    )
}

pub fn handle_rpc(
    workspace: &WorkspaceHost,
    method: &str,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    match method {
        methods::SET_SESSION_LIST_DISPLAY => {
            let patch: SessionListDisplay = parse_params(params)?;
            workspace.set_session_list_display(&patch);
            RpcReply::value(&session_list_frame(&workspace.inner))
        }
        methods::WATCH_SESSION_LIST_DISPLAY => {
            let frames = workspace
                .watch_session_list_display()
                .filter_map(|frame| async move { serde_json::to_value(frame).ok() });
            Ok(RpcReply::Stream(frames.boxed()))
        }
        other => Err(RpcError::UnknownMethod(other.to_string())),
    }
}

impl WorkspaceHost {
    /// LWW write of the choices in `patch` that differ from the account's.
    pub fn set_session_list_display(&self, patch: &SessionListDisplay) -> bool {
        self.mutate(|doc| doc.set_session_list_display(patch))
    }

    /// The current frame, then one per change. Ends when the host is dropped.
    pub fn watch_session_list_display(&self) -> BoxStream<'static, SessionListFrame> {
        let changes = self.inner.changed_tx.subscribe();
        let weak = Arc::downgrade(&self.inner);
        futures::stream::unfold(
            (changes, weak, None::<SessionListFrame>),
            |(mut changes, weak, last)| async move {
                loop {
                    if last.is_some() && changes.changed().await.is_err() {
                        return None;
                    }
                    let inner = weak.upgrade()?;
                    let current = session_list_frame(&inner);
                    drop(inner);
                    if last.as_ref() != Some(&current) {
                        return Some((current, (changes, weak, Some(current))));
                    }
                }
            },
        )
        .boxed()
    }
}

/// Ready = an edge-less replica (the local table is the whole truth) or one
/// that has applied a server state this boot.
fn session_list_frame(inner: &WorkspaceHostInner) -> SessionListFrame {
    let ready = inner.config.edge.is_none()
        || lock(&inner.room)
            .as_ref()
            .is_some_and(|room| room.stats().synced);
    SessionListFrame {
        display: lock(&inner.reg).session_list_display(),
        ready,
    }
}
