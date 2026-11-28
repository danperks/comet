//! Turn recovery for the platform composer (`zc::turn_recovery`): a swallowed
//! prompt comes back to the box, a stopped answer offers Continue. The
//! platform polls on session changes and paints the result.

use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use zc::turn_recovery::{RESUME_PROMPT, TurnObservation, TurnRecovery};
use zeron_client as zc;

use super::{CoreClient, CoreResult};

/// What the composer shows for recovery right now.
#[derive(Debug, Clone, Default, PartialEq, Eq, uniffi::Record)]
pub struct TurnRecoveryView {
    /// Put this back in the (empty) box — reported once.
    pub hand_back: Option<String>,
    /// The line above the box.
    pub caption: Option<String>,
    /// Show Continue beside the caption.
    pub offer_continue: bool,
    /// Poll again after this long even if nothing changes (the grace period).
    pub recheck_after_ms: Option<u64>,
}

/// One chat's recovery state; lives as long as its screen.
#[derive(uniffi::Object)]
pub struct TurnRecoveryTracker {
    client: zc::Client,
    session: zc::SessionHandle,
    state: Mutex<TurnRecovery>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

#[uniffi::export]
impl CoreClient {
    /// Recovery for an open chat (`None` for an unknown one). Whatever was
    /// sent before this call is not watched.
    pub fn turn_recovery(&self, chat_id: String) -> Option<Arc<TurnRecoveryTracker>> {
        let session = self.client.open_session(&chat_id).ok()?;
        let first = TurnObservation::read(&self.client, &session);
        Some(Arc::new(TurnRecoveryTracker {
            client: self.client.clone(),
            session,
            state: Mutex::new(TurnRecovery::new(&first)),
        }))
    }
}

#[uniffi::export]
impl TurnRecoveryTracker {
    /// `draft` is the box's text; `box_empty` also accounts for staged
    /// images.
    pub fn poll(&self, draft: String, box_empty: bool) -> TurnRecoveryView {
        let obs = TurnObservation::read(&self.client, &self.session);
        let now = now_ms();
        let view = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .poll(&obs, &draft, box_empty, now);
        TurnRecoveryView {
            hand_back: view.hand_back,
            caption: view.caption,
            offer_continue: view.offer_continue,
            recheck_after_ms: view.recheck_at_ms.map(|at| (at - now).max(0) as u64),
        }
    }

    /// Send Continue on the stopped turn's session. It isn't the user's
    /// words, so a silent reply to it is not handed back.
    pub fn continue_turn(&self) -> CoreResult<()> {
        let outcome = self.session.send(zc::SendRequest::text(RESUME_PROMPT))?;
        if let zc::SendOutcome::Started { message_id } | zc::SendOutcome::Steered { message_id } =
            outcome
        {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .unwatch(&message_id);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_demo_chat_gets_a_quiet_tracker_and_an_unknown_one_none() {
        let dir = std::env::temp_dir().join(format!("zeron-turn-recovery-{}", std::process::id()));
        let mut config = zc::ClientConfig::new("https://edge.invalid", &dir);
        config.device_id = "ios-recovery".into();
        let client = zc::Client::new(
            config,
            zc::Credentials::Demo(zc::DemoOptions::default()),
            Arc::new(zc::events::NullListener),
        )
        .unwrap();
        let chat = client.workspace().front.recent.first().unwrap().id.clone();
        let core = CoreClient { client };

        assert!(core.turn_recovery("no-such-chat".into()).is_none());
        let tracker = core.turn_recovery(chat).unwrap();
        let view = tracker.poll(String::new(), true);
        assert_eq!(view.hand_back, None);
        assert_eq!(view.recheck_after_ms, None);

        core.client.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }
}
