//! Device-local agent tool policy: `{data_dir}/agent-tools.json`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use zeron_proto::agent_tools::{AgentToolPolicy, AgentToolPolicyPatch};

const FILE: &str = "agent-tools.json";

struct Inner {
    path: Option<PathBuf>,
    policy: Mutex<AgentToolPolicy>,
}

/// Handle to the policy; cheap to clone (shared inner).
#[derive(Clone)]
pub struct AgentToolStore {
    inner: Arc<Inner>,
}

impl Default for AgentToolStore {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl AgentToolStore {
    /// Load `{data_dir}/agent-tools.json`; a missing or corrupt file is the
    /// default policy.
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join(FILE);
        let policy = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Self {
            inner: Arc::new(Inner {
                path: Some(path),
                policy: Mutex::new(policy),
            }),
        }
    }

    /// A store that never touches disk.
    pub fn in_memory() -> Self {
        Self {
            inner: Arc::new(Inner {
                path: None,
                policy: Mutex::new(AgentToolPolicy::default()),
            }),
        }
    }

    fn guard(&self) -> MutexGuard<'_, AgentToolPolicy> {
        self.inner
            .policy
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub fn policy(&self) -> AgentToolPolicy {
        self.guard().clone()
    }

    /// Apply a patch and persist (temp + rename). Returns the saved policy.
    pub fn update(&self, patch: AgentToolPolicyPatch) -> Result<AgentToolPolicy, String> {
        let mut guard = self.guard();
        let next = guard.clone().apply(patch);
        if let Some(path) = &self.inner.path {
            let json = serde_json::to_string_pretty(&next).map_err(|e| e.to_string())?;
            let tmp = path.with_extension("json.tmp");
            std::fs::write(&tmp, json).map_err(|e| format!("write {}: {e}", tmp.display()))?;
            std::fs::rename(&tmp, path).map_err(|e| format!("rename {}: {e}", path.display()))?;
        }
        *guard = next.clone();
        Ok(next)
    }
}

/// Each engine core's store by device id, for `agent_mcp::injects` (which
/// runs inside `drive_run` with only the device id at hand).
fn registry() -> &'static Mutex<HashMap<String, AgentToolStore>> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, AgentToolStore>>> = OnceLock::new();
    REGISTRY.get_or_init(Default::default)
}

pub(crate) fn register(device_id: &str, store: &AgentToolStore) {
    registry()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(device_id.to_owned(), store.clone());
}

/// The policy of the engine core serving `device_id`, if one registered.
pub fn policy_for(device_id: &str) -> Option<AgentToolPolicy> {
    registry()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(device_id)
        .map(AgentToolStore::policy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_is_the_default() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            AgentToolStore::load(dir.path()).policy(),
            AgentToolPolicy::default()
        );
    }

    #[test]
    fn update_persists_and_reloads() {
        let dir = tempfile::tempdir().unwrap();
        let store = AgentToolStore::load(dir.path());
        let saved = store
            .update(AgentToolPolicyPatch {
                chat_history: Some(false),
                ..Default::default()
            })
            .unwrap();
        assert!(!saved.chat_history);
        assert!(!AgentToolStore::load(dir.path()).policy().chat_history);
        assert!(!dir.path().join("agent-tools.json.tmp").exists());
    }

    #[test]
    fn corrupt_file_falls_back_to_default() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE), "{not json").unwrap();
        assert_eq!(
            AgentToolStore::load(dir.path()).policy(),
            AgentToolPolicy::default()
        );
    }

    #[test]
    fn registry_serves_the_live_store() {
        let store = AgentToolStore::in_memory();
        register("dev-policy-test", &store);
        store
            .update(AgentToolPolicyPatch {
                inject: Some(false),
                ..Default::default()
            })
            .unwrap();
        assert!(!policy_for("dev-policy-test").unwrap().inject);
        assert_eq!(policy_for("dev-unknown"), None);
    }
}
