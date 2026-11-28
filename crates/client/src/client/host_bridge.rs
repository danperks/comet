//! Untyped host RPC for platform code: any ControlRpc method by name, JSON in
//! and out, unary or streamed, over the same device-relay links as the typed
//! calls. Features that live outside this crate (the iOS app's own screens)
//! drive the host through this instead of each growing a typed method here.
//!
//! Demo mode answers only the Agent RPCs (its demo Agents); every other
//! method is `Unsupported` there.

use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::{Backend, Client};
use crate::error::Result;

/// A running [`Client::host_watch`] stream. Cancelling (or dropping) it stops
/// delivery and cancels the stream on the host.
#[derive(Debug)]
pub struct HostWatch {
    cancel: CancellationToken,
}

impl HostWatch {
    /// Stop the stream. An item callback already running finishes; nothing
    /// else is delivered, `on_end` included.
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

impl Drop for HostWatch {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Where a [`Client::host_watch`] stream's items come from.
enum Items {
    Live(zeron_rpc::RpcSubscription),
    Demo(tokio::sync::mpsc::UnboundedReceiver<Value>),
}

impl Items {
    async fn recv(&mut self) -> Option<Value> {
        match self {
            Self::Live(subscription) => subscription.recv().await,
            Self::Demo(items) => items.recv().await,
        }
    }
}

impl Client {
    /// One unary call to `device_id`'s engine (method deadline, one retry on
    /// a stale link). An engine without `method` answers `Unsupported`.
    pub async fn host_call(&self, device_id: &str, method: &str, params: Value) -> Result<Value> {
        match self.inner.backend() {
            Backend::Demo(demo) => demo.host_call(device_id, method, params).await,
            Backend::Live(live) => live.relay.call(device_id, method, params).await,
        }
    }

    /// Open a stream on `device_id`'s engine. Returns once the host has
    /// acknowledged it (an engine without `method` fails with
    /// `Unsupported`); items then arrive on `on_item` from a client thread.
    /// `on_end` runs once when the host finishes the stream, the link drops,
    /// or the client shuts down, but never after [`HostWatch::cancel`].
    pub async fn host_watch<F, E>(
        &self,
        device_id: &str,
        method: &str,
        params: Value,
        mut on_item: F,
        on_end: E,
    ) -> Result<HostWatch>
    where
        F: FnMut(Value) + Send + 'static,
        E: FnOnce() + Send + 'static,
    {
        let mut subscription = match self.inner.backend() {
            Backend::Demo(demo) => Items::Demo(demo.host_watch(device_id, method, &params)?),
            Backend::Live(live) => {
                Items::Live(live.relay.subscribe(device_id, method, params).await?)
            }
        };
        let cancel = CancellationToken::new();
        let consumer = cancel.clone();
        let shutdown = self.inner.cancel.clone();
        crate::runtime::shared().spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = consumer.cancelled() => return,
                    _ = shutdown.cancelled() => break,
                    item = subscription.recv() => match item {
                        Some(item) => on_item(item),
                        None => break,
                    },
                }
            }
            drop(subscription);
            if !consumer.is_cancelled() {
                on_end();
            }
        });
        Ok(HostWatch { cancel })
    }
}
