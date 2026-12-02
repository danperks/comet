//! Consolidated integration tests for `zeron-client` (one test binary instead
//! of six). Run one suite with `cargo test -p zeron-client --test it <file>::`.

mod support;

mod browser_proxy;
mod cloud_attachments;
mod companions;
mod cursor_cloud;
mod demo;
mod host_bridge;
mod live;
mod relay;
