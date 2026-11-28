//! The account's transcript density on the synced registry: `SetDensity`
//! writes it, `WatchDensity` follows it, so a choice made on one device
//! reaches the user's others.

use std::sync::Arc;

use futures::StreamExt;
use futures::stream::BoxStream;
use zeron_proto::density::{DensitySettings, SetDensityParams, is_density_key, methods};
use zeron_rpc::{RpcError, RpcReply, parse_params};

use super::{WorkspaceHost, WorkspaceHostInner, lock};
use crate::EngineError;

pub fn handles(method: &str) -> bool {
    matches!(method, methods::SET_DENSITY | methods::WATCH_DENSITY)
}

pub fn handle_rpc(
    workspace: &WorkspaceHost,
    method: &str,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    match method {
        methods::SET_DENSITY => {
            let p: SetDensityParams = parse_params(params)?;
            workspace
                .set_transcript_density(&p.density)
                .map_err(|e| RpcError::BadParams(e.to_string()))?;
            RpcReply::value(&workspace.density_settings())
        }
        methods::WATCH_DENSITY => {
            let frames = workspace
                .watch_density()
                .filter_map(|frame| async move { serde_json::to_value(frame).ok() });
            Ok(RpcReply::Stream(frames.boxed()))
        }
        other => Err(RpcError::UnknownMethod(other.to_string())),
    }
}

impl WorkspaceHost {
    /// The synced density plus whether this replica is ready to be seeded.
    pub fn density_settings(&self) -> DensitySettings {
        density_frame(&self.inner)
    }

    /// LWW write of the account density. `false` when the registry already
    /// holds it; an unknown key is an error.
    pub fn set_transcript_density(&self, density: &str) -> Result<bool, EngineError> {
        let density = density.trim();
        if !is_density_key(density) {
            return Err(EngineError::Other(format!(
                "unknown transcript density {density:?}"
            )));
        }
        Ok(self.mutate(|doc| doc.set_transcript_density(density)))
    }

    /// The current frame, then one per change. Ends when the host is dropped.
    pub fn watch_density(&self) -> BoxStream<'static, DensitySettings> {
        let changes = self.inner.changed_tx.subscribe();
        let weak = Arc::downgrade(&self.inner);
        futures::stream::unfold(
            (changes, weak, None::<DensitySettings>),
            |(mut changes, weak, last)| async move {
                loop {
                    if last.is_some() && changes.changed().await.is_err() {
                        return None;
                    }
                    let inner = weak.upgrade()?;
                    let current = density_frame(&inner);
                    drop(inner);
                    if last.as_ref() != Some(&current) {
                        return Some((current.clone(), (changes, weak, Some(current))));
                    }
                }
            },
        )
        .boxed()
    }
}

/// Ready = an edge-less replica (the local table is the whole truth) or one
/// that has applied a server state this boot.
fn density_frame(inner: &WorkspaceHostInner) -> DensitySettings {
    let ready = inner.config.edge.is_none()
        || lock(&inner.room)
            .as_ref()
            .is_some_and(|room| room.stats().synced);
    DensitySettings {
        density: lock(&inner.reg).transcript_density(),
        ready,
    }
}
