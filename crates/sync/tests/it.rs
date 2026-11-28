//! Consolidated integration tests for `zeron-sync` (one test binary instead
//! of five). Run a single file's suite with `cargo test -p zeron-sync --test it <file>::`.

#[cfg(feature = "mock-server")]
mod registry_client;
mod registry_edge;
mod relay_edge;
mod store_recovery;
#[cfg(feature = "mock-server")]
mod transport_reliability;
