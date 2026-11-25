//! The account's transcript density, on a `preferences` row next to the
//! sidebar-pin state so it follows the user across devices. One field with
//! its own LWW clock.

use super::*;

pub const TRANSCRIPT_PREFERENCES_ID: &str = "transcript";
const DENSITY_FIELD: &str = "density";

impl RegistryDoc {
    /// The synced density key, `None` when no device ever wrote one.
    pub fn transcript_density(&self) -> Option<String> {
        self.overlay_row(KIND_PREFERENCES, TRANSCRIPT_PREFERENCES_ID)
            .and_then(|row| {
                row.fields
                    .get(DENSITY_FIELD)
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .filter(|key| !key.is_empty())
    }

    /// LWW upsert of the density key. `false` when `density` is blank or the
    /// overlay already holds it (no write, so no echo).
    pub fn set_transcript_density(&mut self, density: &str) -> bool {
        let density = density.trim();
        if density.is_empty() || self.transcript_density().as_deref() == Some(density) {
            return false;
        }
        self.write(
            KIND_PREFERENCES,
            TRANSCRIPT_PREFERENCES_ID,
            OpKind::Upsert,
            fields([(DENSITY_FIELD, json!(density))]),
        );
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Server = HashMap<(String, String), RegistryRow>;

    /// Merge `from`'s pending writes on the server and deliver the touched
    /// rows to both replicas (a one-way server round).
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
    fn transcript_density_round_trips_and_skips_echo() {
        let mut doc = RegistryDoc::new("dev-a");
        assert_eq!(doc.transcript_density(), None);
        assert!(doc.set_transcript_density("compact"));
        assert_eq!(doc.transcript_density().as_deref(), Some("compact"));
        assert!(
            !doc.set_transcript_density("compact"),
            "same density must not enqueue"
        );
        assert!(doc.set_transcript_density("detailed"));
        assert_eq!(doc.transcript_density().as_deref(), Some("detailed"));
        assert!(!doc.set_transcript_density("  "));
    }

    /// The density row sits beside the sidebar-pin readiness row and never
    /// disturbs it.
    #[test]
    fn transcript_density_leaves_sidebar_pin_state_alone() {
        let mut doc = RegistryDoc::new("dev-a");
        doc.initialize_sidebar_pins();
        assert!(doc.set_transcript_density("compact"));
        assert!(doc.sidebar_pins_initialized());
        assert_eq!(doc.transcript_density().as_deref(), Some("compact"));
    }

    #[test]
    fn transcript_density_follows_the_latest_writer_across_replicas() {
        let mut a = RegistryDoc::new("dev-a");
        let mut b = RegistryDoc::new("dev-b");
        let mut server = Server::new();
        let mut seq = 0;
        assert!(a.set_transcript_density("compact"));
        relay(&mut server, &mut a, &mut b, &mut seq);
        assert_eq!(b.transcript_density().as_deref(), Some("compact"));
        assert!(b.set_transcript_density("detailed"));
        relay(&mut server, &mut b, &mut a, &mut seq);
        assert_eq!(a.transcript_density().as_deref(), Some("detailed"));
        assert_eq!(b.transcript_density().as_deref(), Some("detailed"));
    }
}
