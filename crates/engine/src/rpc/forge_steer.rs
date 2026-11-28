//! Steering a queued message into a chat a Forge engine hosts.
//!
//! A Forge host serves send-now and remove for the synced queue, but has no
//! `SteerQueuedMessageNow`. Its `Steer` command does the same job: it steers
//! the prompt into a turn that reads mid-turn, and otherwise sends it next.
//! So Steer now takes the row off the host's queue, then issues that command
//! with the row's id as the message id. If the command can't be written the
//! text goes back on the queue (under a new row id).

use super::*;

impl EngineRpc {
    /// `None` when the call is not addressed to a Forge host, so the ordinary
    /// path (forward, or run here) handles it.
    pub(super) async fn steer_forge_host(
        &self,
        params: &serde_json::Value,
    ) -> Option<Result<RpcReply, RpcError>> {
        let target = params.get("targetDeviceId")?.as_str()?;
        if target == self.doc_host.device_id() || !self.is_forge_host(target) {
            return None;
        }
        Some(self.steer_forge_host_inner(target, params.clone()).await)
    }

    fn is_forge_host(&self, device_id: &str) -> bool {
        self.workspace.read_devices().is_ok_and(|devices| {
            devices.iter().any(|device| {
                device.id == device_id
                    && zeron_proto::forge_host::is_forge_host(
                        device.version.as_deref(),
                        &device.capabilities,
                    )
            })
        })
    }

    async fn steer_forge_host_inner(
        &self,
        target: &str,
        params: serde_json::Value,
    ) -> Result<RpcReply, RpcError> {
        let p: QueuedMessageParams = parse_params(params.clone())?;
        let item = self
            .doc_host
            .open(&p.chat_id)
            .and_then(|handle| Ok(handle.doc().read_queue()?))
            .map_err(|e| RpcError::Failed(e.to_string()))?
            .into_iter()
            .find(|row| row.id == p.id);
        let Some(item) = item else {
            return RpcReply::value(&serde_json::json!({ "sent": false }));
        };
        // The host's removal is the arbiter between devices racing for the row.
        let removed = match self
            .forward(target, methods::REMOVE_QUEUED_MESSAGE, params)
            .await?
        {
            RpcReply::Value(value) => value.get("removed").and_then(serde_json::Value::as_bool),
            RpcReply::Stream(_) => None,
        };
        if removed != Some(true) {
            return RpcReply::value(&serde_json::json!({ "sent": false }));
        }
        let steer = SessionCommandPayload::Steer {
            prompt: item.text.clone(),
            message_id: Some(item.id.clone()),
            interrupt: false,
        };
        if let Err(err) = self.doc_host.queue_command(&p.chat_id, steer) {
            // Hand the row back rather than lose what the user typed.
            let _ = self.doc_host.queue_message_with_behavior(
                &p.chat_id,
                &item.text,
                item.attachments.clone(),
                true,
            );
            return Err(RpcError::Failed(err.to_string()));
        }
        RpcReply::value(&serde_json::json!({ "sent": true }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, version: &str) -> zeron_proto::Device {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": id, "platform": "macos", "version": version,
        }))
        .expect("device row")
    }

    #[tokio::test]
    async fn only_calls_addressed_to_a_forge_host_are_taken() {
        let temp = tempfile::tempdir().unwrap();
        let core = crate::EngineCore::assemble_with_profile(
            crate::EngineProfile::local(temp.path()).unwrap(),
            std::sync::Arc::new(HarnessRegistry::new()),
            zeron_proto::HarnessId::Codex,
            None,
        )
        .unwrap();
        let rpc = core.rpc_service();
        rpc.workspace
            .upsert_device_row(&device("forge-host", "0.1.41.202610081025"));
        rpc.workspace
            .upsert_device_row(&device("zeron-host", "0.2.105"));
        let id = rpc
            .doc_host
            .queue_message_with_behavior("chat", "steer me", Vec::new(), true)
            .unwrap();
        let call = |target: Option<&str>| {
            let mut params = serde_json::json!({ "chatId": "chat", "id": id });
            if let Some(target) = target {
                params["targetDeviceId"] = target.into();
            }
            params
        };

        assert!(rpc.steer_forge_host(&call(None)).await.is_none());
        assert!(
            rpc.steer_forge_host(&call(Some("zeron-host")))
                .await
                .is_none()
        );
        // Taken, and with no route to the host it fails before touching the row.
        let taken = rpc.steer_forge_host(&call(Some("forge-host"))).await;
        assert!(matches!(taken, Some(Err(_))));
        let queued = rpc
            .doc_host
            .open("chat")
            .unwrap()
            .doc()
            .read_queue()
            .unwrap();
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].id, id);
    }
}
