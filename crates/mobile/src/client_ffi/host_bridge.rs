//! The generic JSON host-RPC bridge over FFI (`zc::host_bridge`): any
//! ControlRpc method by name, params and replies as JSON text. Platform
//! features reach the host through this instead of a typed method each.

use std::sync::Arc;

use zeron_client as zc;

use super::{CoreClient, CoreError, CoreResult, on_runtime};

/// Items of a [`CoreClient::host_watch_json`] stream, on a client thread.
#[uniffi::export(with_foreign)]
pub trait HostStreamSink: Send + Sync {
    /// One stream item as JSON text.
    fn on_item(&self, json: String);
    /// The host finished the stream, the link dropped, or the client shut
    /// down. Never called after `HostWatch.cancel()`.
    fn on_end(&self);
}

/// A running host stream; cancel (or release) it to stop it on the host.
#[derive(uniffi::Object)]
pub struct HostWatch(pub(super) zc::host_bridge::HostWatch);

#[uniffi::export]
impl HostWatch {
    pub fn cancel(&self) {
        self.0.cancel();
    }
}

/// `""` means no params (`{}`); anything else must be JSON.
fn parse_params(params_json: &str) -> CoreResult<serde_json::Value> {
    if params_json.trim().is_empty() {
        return Ok(serde_json::json!({}));
    }
    serde_json::from_str(params_json).map_err(|e| CoreError::InvalidArgument {
        message: format!("params: {e}"),
    })
}

#[uniffi::export]
impl CoreClient {
    /// One unary host call; returns the reply as JSON text. An engine
    /// without `method` throws `Unsupported`.
    pub async fn host_call_json(
        &self,
        device_id: String,
        method: String,
        params_json: String,
    ) -> CoreResult<String> {
        let params = parse_params(&params_json)?;
        let client = self.client.clone();
        let reply =
            on_runtime(async move { client.host_call(&device_id, &method, params).await }).await?;
        Ok(reply.to_string())
    }

    /// Open a host stream. Returns once the host acknowledged it (an engine
    /// without `method` throws `Unsupported`); items then go to `sink`.
    pub async fn host_watch_json(
        &self,
        device_id: String,
        method: String,
        params_json: String,
        sink: Arc<dyn HostStreamSink>,
    ) -> CoreResult<Arc<HostWatch>> {
        let params = parse_params(&params_json)?;
        let client = self.client.clone();
        let watch = on_runtime(async move {
            let ended = sink.clone();
            client
                .host_watch(
                    &device_id,
                    &method,
                    params,
                    move |item| sink.on_item(item.to_string()),
                    move || ended.on_end(),
                )
                .await
        })
        .await?;
        Ok(Arc::new(HostWatch(watch)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_default_to_an_empty_object() {
        assert_eq!(parse_params("").unwrap(), serde_json::json!({}));
        assert_eq!(parse_params("  ").unwrap(), serde_json::json!({}));
        assert_eq!(
            parse_params(r#"{"chatId":"c1"}"#).unwrap(),
            serde_json::json!({ "chatId": "c1" })
        );
        assert!(matches!(
            parse_params("{nope"),
            Err(CoreError::InvalidArgument { .. })
        ));
    }

    struct Sink;

    impl HostStreamSink for Sink {
        fn on_item(&self, _json: String) {}
        fn on_end(&self) {}
    }

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        zc::runtime::shared().block_on(fut)
    }

    #[test]
    fn demo_mode_answers_unsupported_through_ffi() {
        let dir = std::env::temp_dir().join(format!("zeron-host-bridge-{}", std::process::id()));
        let mut config = zc::ClientConfig::new("https://edge.invalid", &dir);
        config.device_id = "ios-bridge".into();
        let client = zc::Client::new(
            config,
            zc::Credentials::Demo(zc::DemoOptions::default()),
            Arc::new(zc::events::NullListener),
        )
        .unwrap();
        let core = CoreClient { client };

        let call = block_on(core.host_call_json("dev-mac".into(), "Echo".into(), String::new()));
        assert!(
            matches!(call, Err(CoreError::Unsupported { .. })),
            "{call:?}"
        );
        let watch = block_on(core.host_watch_json(
            "dev-mac".into(),
            "Ticks".into(),
            String::new(),
            Arc::new(Sink),
        ));
        assert!(matches!(watch, Err(CoreError::Unsupported { .. })));
        let bad = block_on(core.host_call_json("dev-mac".into(), "Echo".into(), "{".into()));
        assert!(matches!(bad, Err(CoreError::InvalidArgument { .. })));

        core.client.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }
}
