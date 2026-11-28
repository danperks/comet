//! The latest agent `notify_user` ping, relayed through the registry so the
//! user's other devices can show it. One row, one field holding the whole
//! event: per-field LWW must never mix the title of one ping with the body of
//! another.

use super::*;

pub const KIND_AGENT_NOTIFY: &str = "agentNotify";
pub const AGENT_NOTIFY_ID: &str = "latest";
const EVENT_FIELD: &str = "event";

impl RegistryDoc {
    /// The latest relayed ping (a JSON object), `None` when never written.
    pub fn agent_notify(&self) -> Option<Value> {
        self.overlay_row(KIND_AGENT_NOTIFY, AGENT_NOTIFY_ID)
            .and_then(|row| row.fields.get(EVENT_FIELD).cloned())
            .filter(Value::is_object)
    }

    /// LWW upsert of the relayed ping. `false` when `payload` is not an
    /// object or the overlay already holds an identical one.
    pub fn set_agent_notify(&mut self, payload: &Value) -> bool {
        if !payload.is_object() || self.agent_notify().as_ref() == Some(payload) {
            return false;
        }
        self.write(
            KIND_AGENT_NOTIFY,
            AGENT_NOTIFY_ID,
            OpKind::Upsert,
            fields([(EVENT_FIELD, payload.clone())]),
        );
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_notify_round_trips_and_skips_identical_writes() {
        let mut doc = RegistryDoc::new("dev-a");
        assert_eq!(doc.agent_notify(), None);
        assert!(!doc.set_agent_notify(&json!("not an object")));
        let ping = json!({ "generation": 1, "title": "Blocked", "body": "VPN down" });
        assert!(doc.set_agent_notify(&ping));
        assert_eq!(doc.agent_notify(), Some(ping.clone()));
        assert!(!doc.set_agent_notify(&ping), "identical payload is a no-op");
        let next = json!({ "generation": 2, "title": "Done", "body": "Deploy finished" });
        assert!(doc.set_agent_notify(&next));
        assert_eq!(doc.agent_notify(), Some(next));
    }
}
