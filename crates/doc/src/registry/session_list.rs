//! The account's session-list display choices on a `preferences` row beside
//! the transcript density and sidebar-pin state. One LWW clock per choice, so
//! two devices changing different switches never overwrite each other.

use zeron_proto::session_list::SessionListDisplay;

use super::*;

pub const SESSION_LIST_PREFERENCES_ID: &str = "sessionList";

impl RegistryDoc {
    /// The choices any device has written; unwritten ones are `None`.
    pub fn session_list_display(&self) -> SessionListDisplay {
        self.overlay_row(KIND_PREFERENCES, SESSION_LIST_PREFERENCES_ID)
            .filter(|row| !row.deleted)
            .map(|row| SessionListDisplay::from_fields(&row.fields.into_iter().collect()))
            .unwrap_or_default()
    }

    /// LWW upsert of the choices in `patch` that differ from the account's.
    /// `false` when nothing differs (no write, so no echo).
    pub fn set_session_list_display(&mut self, patch: &SessionListDisplay) -> bool {
        let changed = patch.changed_from(&self.session_list_display());
        if changed.is_empty() {
            return false;
        }
        self.write(
            KIND_PREFERENCES,
            SESSION_LIST_PREFERENCES_ID,
            OpKind::Upsert,
            changed.to_fields().into_iter().collect(),
        );
        true
    }
}

#[cfg(test)]
mod tests {
    use zeron_proto::session_list::SessionListOrganization;

    use super::*;

    type Server = HashMap<(String, String), RegistryRow>;

    fn relay(server: &mut Server, from: &mut RegistryDoc, to: &mut RegistryDoc, seq: &mut u64) {
        for batch in from.take_pushable() {
            *seq += 1;
            let mut rows = Vec::new();
            for op in &batch.ops {
                let key = (op.kind.clone(), op.id.clone());
                if let (Some(mut row), true) = apply_op(server.get(&key), op) {
                    row.seq = *seq;
                    server.insert(key, row.clone());
                    rows.push(row);
                }
            }
            let _ = to.apply_rows(*seq, rows.clone());
            let _ = from.apply_rows(*seq, rows);
            from.ack_batch(&batch.batch, *seq);
        }
    }

    #[test]
    fn writes_only_what_changed_and_skips_echo() {
        let mut doc = RegistryDoc::new("dev-a");
        assert!(doc.session_list_display().is_empty());
        let patch = SessionListDisplay {
            compact: Some(false),
            status_dot: Some(true),
            ..Default::default()
        };
        assert!(doc.set_session_list_display(&patch));
        assert_eq!(doc.session_list_display(), patch);
        assert!(
            !doc.set_session_list_display(&patch),
            "same values must not enqueue"
        );
    }

    /// Different switches changed on two devices both survive.
    #[test]
    fn two_devices_changing_different_switches_keep_both() {
        let mut a = RegistryDoc::new("dev-a");
        let mut b = RegistryDoc::new("dev-b");
        let mut server = Server::new();
        let mut seq = 0;
        assert!(a.set_session_list_display(&SessionListDisplay {
            organization: Some(SessionListOrganization::ByLastUpdated),
            ..Default::default()
        }));
        assert!(b.set_session_list_display(&SessionListDisplay {
            compact: Some(false),
            ..Default::default()
        }));
        relay(&mut server, &mut a, &mut b, &mut seq);
        relay(&mut server, &mut b, &mut a, &mut seq);
        let both = SessionListDisplay {
            organization: Some(SessionListOrganization::ByLastUpdated),
            compact: Some(false),
            ..Default::default()
        };
        assert_eq!(a.session_list_display(), both);
        assert_eq!(b.session_list_display(), both);
    }

    #[test]
    fn leaves_the_other_preference_rows_alone() {
        let mut doc = RegistryDoc::new("dev-a");
        doc.initialize_sidebar_pins();
        assert!(doc.set_transcript_density("compact"));
        assert!(doc.set_session_list_display(&SessionListDisplay {
            title_first: Some(true),
            ..Default::default()
        }));
        assert!(doc.sidebar_pins_initialized());
        assert_eq!(doc.transcript_density().as_deref(), Some("compact"));
        assert_eq!(doc.session_list_display().title_first, Some(true));
    }
}
