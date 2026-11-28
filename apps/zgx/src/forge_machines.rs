//! Forge (`machines`): a machine's vitals, for the Machines page
//! (ui/account/forge_machines.luau, ui/screens/machines). The GPUI app's
//! crates/ui/src/shell/{machines,host_charts}.rs, over the same two calls
//! the phone makes (crates/client/src/machines.rs).
//!
//! Both are the machine's own engine's (crates/engine host_metrics.rs,
//! `zeron_proto::host_metrics`), forwarded to the machine the page shows
//! (`targetDeviceId`; none for this one):
//!
//!   forge.machines.metrics({ device?, path? })
//!       one probe of it, now: { t, hostname?, os?, arch?, version?,
//!       cores?, cpu?, cpu_user?, cpu_system?, mem_used?, mem_total?,
//!       disk_used?, disk_total?, work_used?, work_total?, rx?, tx?,
//!       load1?, load5?, load15?, uptime?, processes? }. `path`: a folder
//!       there whose volume is measured too (`work_*`).
//!   forge.machines.history({ device?, range })
//!       what it kept of the last "5m", "1h" or "24h": { step, points },
//!       `points` oldest first, each { t, cpu?, mem_used?, mem_total?,
//!       disk_used?, disk_total?, rx?, tx?, load1? }, `step` ms apart.
//!
//! A gauge its platform has no probe for is absent (nil), never a zero: a
//! gap in the chart. Times are unix ms, sizes bytes, rates bytes a second,
//! `cpu` and its parts 0 to 1, `uptime` seconds.
//!
//! Each rejects with an outcome word: `unsupported` (a machine whose Zeron
//! has no metrics: an older engine), `invalid` (a range that isn't one),
//! `offline`, `signed_out` or `failed`. Both only read, so a template shown
//! as a preview may ask.

use serde_json::{Value as Json, json};
use zeron_proto::host_metrics::{ByteGauge, HostHistory, HostMetrics, HostPoint, HostRange};
use zgx_script::{ScriptHost, Value};

use crate::agents::addressed_to;
use crate::auth::text;
use crate::engine;

pub(crate) fn install(host: &ScriptHost) {
    host.async_action("forge.machines.metrics", |args| {
        let device = device(&args);
        let params = metrics_params(args.field("path").map(text));
        async move { sample(call("GetHostMetrics", device, params).await?) }
    });
    host.async_action("forge.machines.history", |args| {
        let device = device(&args);
        let range = args.field("range").map(text).unwrap_or_default();
        async move {
            let params = history_params(&range).ok_or("invalid")?;
            history(call("GetHostMetricsHistory", device, params).await?)
        }
    });
}

/// The machine asked about: none for this one.
fn device(args: &Value) -> Option<String> {
    args.field("device").map(text).filter(|device| !device.is_empty())
}

/// `GetHostMetrics`' params: the folder whose volume is measured too.
fn metrics_params(path: Option<String>) -> Json {
    match path.filter(|path| !path.is_empty()) {
        Some(path) => json!({ "workspacePath": path }),
        None => json!({}),
    }
}

/// `GetHostMetricsHistory`'s params, or none for a range that isn't one.
fn history_params(range: &str) -> Option<Json> {
    HostRange::ALL.into_iter().find(|known| known.label() == range).map(|range| json!({ "range": range.label() }))
}

async fn call(method: &str, device: Option<String>, params: Json) -> Result<Json, String> {
    // (This Mac's own id, as the page names every machine: not forwarded.)
    let target = crate::files::route_to(device).await;
    engine::get().call(method, addressed_to(target.as_deref(), params)).await.map_err(|error| problem(&error).to_owned())
}

/// Why a call failed, as its outcome word.
fn problem(error: &str) -> &'static str {
    let lower = error.to_ascii_lowercase();
    if lower.contains("unknown method") || lower.contains("unknownmethod") { "unsupported" } else { engine::outcome(error) }
}

fn number(value: Option<f64>) -> Value {
    value.map_or(Value::Nil, Value::from)
}

fn word(value: &Option<String>) -> Value {
    value.as_deref().filter(|word| !word.is_empty()).map_or(Value::Nil, Value::from)
}

/// A gauge's two halves; one that measured nothing (no capacity) is absent.
fn gauge(gauge: Option<ByteGauge>) -> (Value, Value) {
    match gauge.filter(|gauge| gauge.total_bytes > 0) {
        Some(gauge) => (Value::from(gauge.used_bytes as f64), Value::from(gauge.total_bytes as f64)),
        None => (Value::Nil, Value::Nil),
    }
}

/// One probe, as the page takes it.
fn sample(reply: Json) -> Result<Value, String> {
    let m: HostMetrics = serde_json::from_value(reply).map_err(|_| "failed")?;
    let (mem_used, mem_total) = gauge(m.memory);
    let (disk_used, disk_total) = gauge(m.disk);
    // (The same capacity is the same volume: said once, as the disk.)
    let work = m.workspace_disk.filter(|work| !m.disk.is_some_and(|disk| disk.same_volume(*work)));
    let (work_used, work_total) = gauge(work);
    Ok(Value::record([
        ("t", Value::from(m.sampled_at_ms as f64)),
        ("hostname", word(&m.hostname)),
        ("os", word(&m.os)),
        ("arch", word(&m.arch)),
        ("version", word(&m.app_version)),
        ("cores", number(m.cpu_count.map(f64::from))),
        ("cpu", number(m.cpu.as_ref().map(|cpu| f64::from(cpu.usage)))),
        ("cpu_user", number(m.cpu.as_ref().map(|cpu| f64::from(cpu.user)))),
        ("cpu_system", number(m.cpu.as_ref().map(|cpu| f64::from(cpu.system)))),
        ("mem_used", mem_used),
        ("mem_total", mem_total),
        ("disk_used", disk_used),
        ("disk_total", disk_total),
        ("work_used", work_used),
        ("work_total", work_total),
        ("rx", number(m.network.map(|net| net.rx_bps as f64))),
        ("tx", number(m.network.map(|net| net.tx_bps as f64))),
        ("load1", number(m.load.as_ref().map(|load| f64::from(load.one)))),
        ("load5", number(m.load.as_ref().map(|load| f64::from(load.five)))),
        ("load15", number(m.load.as_ref().map(|load| f64::from(load.fifteen)))),
        ("uptime", number(m.uptime_secs.map(|secs| secs as f64))),
        ("processes", number(m.process_count.map(f64::from))),
    ]))
}

/// A point of the history, as a sample's chart point is.
fn point(p: &HostPoint) -> Value {
    Value::record([
        ("t", Value::from(p.t as f64)),
        ("cpu", number(p.cpu.map(f64::from))),
        ("mem_used", number(p.mem_used.map(|bytes| bytes as f64))),
        ("mem_total", number(p.mem_total.map(|bytes| bytes as f64))),
        ("disk_used", number(p.disk_used.map(|bytes| bytes as f64))),
        ("disk_total", number(p.disk_total.map(|bytes| bytes as f64))),
        ("rx", number(p.rx_bps.map(|bps| bps as f64))),
        ("tx", number(p.tx_bps.map(|bps| bps as f64))),
        ("load1", number(p.load1.map(f64::from))),
    ])
}

/// What the machine kept, as the page takes it. A step that's no time at
/// all would chart nothing: refused.
fn history(reply: Json) -> Result<Value, String> {
    let h: HostHistory = serde_json::from_value(reply).map_err(|_| "failed")?;
    if h.step_ms <= 0 {
        return Err("failed".into());
    }
    Ok(Value::record([
        ("step", Value::from(h.step_ms as f64)),
        ("points", Value::List(h.points.iter().map(point).collect::<Vec<_>>().into())),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(value: &Value, key: &str) -> Value {
        value.field(key).cloned().unwrap_or(Value::Nil)
    }

    #[test]
    fn a_call_is_for_the_machine_the_page_shows() {
        assert_eq!(device(&Value::Nil), None);
        assert_eq!(device(&Value::record([("device", Value::from(""))])), None);
        assert_eq!(device(&Value::record([("device", Value::from("srv"))])), Some("srv".to_owned()));
        assert_eq!(metrics_params(None), json!({}));
        assert_eq!(metrics_params(Some(String::new())), json!({}));
        assert_eq!(metrics_params(Some("/srv/app".into())), json!({ "workspacePath": "/srv/app" }));
        assert_eq!(addressed_to(Some("srv"), metrics_params(None)), json!({ "targetDeviceId": "srv" }));
    }

    /// The three ranges the engine keeps, by the engine's own names.
    #[test]
    fn a_history_is_asked_for_by_its_range() {
        assert_eq!(history_params("5m"), Some(json!({ "range": "5m" })));
        assert_eq!(history_params("1h"), Some(json!({ "range": "1h" })));
        assert_eq!(history_params("24h"), Some(json!({ "range": "24h" })));
        for range in ["", "7d", "5M", "24"] {
            assert_eq!(history_params(range), None, "{range}");
        }
        // What's sent is what the engine's own params read.
        let sent = history_params("24h").unwrap();
        let read: zeron_proto::host_metrics::HostHistoryParams = serde_json::from_value(sent).unwrap();
        assert_eq!(read.range, HostRange::Day);
    }

    /// The engine's reply (crates/engine/tests/it/host_metrics.rs), read
    /// whole.
    #[test]
    fn a_sample_is_read_as_the_engine_says_it() {
        let out = sample(json!({
            "sampledAtMs": 1_700_000_000_000_i64,
            "hostname": "devbox",
            "os": "linux",
            "arch": "x86_64",
            "appVersion": "0.9.1",
            "cpuCount": 16,
            "cpu": { "usage": 0.5, "user": 0.25, "system": 0.125 },
            "memory": { "usedBytes": 8_000_000_000_u64, "totalBytes": 32_000_000_000_u64 },
            "disk": { "usedBytes": 100, "totalBytes": 400 },
            "workspaceDisk": { "usedBytes": 10, "totalBytes": 80 },
            "network": { "rxBps": 2048, "txBps": 512 },
            "load": { "one": 1.5, "five": 1.0, "fifteen": 0.5 },
            "uptimeSecs": 90_000,
            "processCount": 412
        }))
        .unwrap();
        assert_eq!(field(&out, "t"), Value::from(1_700_000_000_000.0));
        assert_eq!(field(&out, "hostname"), Value::from("devbox"));
        assert_eq!(field(&out, "os"), Value::from("linux"));
        assert_eq!(field(&out, "arch"), Value::from("x86_64"));
        assert_eq!(field(&out, "version"), Value::from("0.9.1"));
        assert_eq!(field(&out, "cores"), Value::from(16.0));
        assert_eq!(field(&out, "cpu"), Value::from(0.5));
        assert_eq!(field(&out, "cpu_user"), Value::from(0.25));
        assert_eq!(field(&out, "cpu_system"), Value::from(0.125));
        assert_eq!(field(&out, "mem_used"), Value::from(8_000_000_000.0));
        assert_eq!(field(&out, "mem_total"), Value::from(32_000_000_000.0));
        assert_eq!(field(&out, "disk_used"), Value::from(100.0));
        assert_eq!(field(&out, "disk_total"), Value::from(400.0));
        assert_eq!(field(&out, "work_used"), Value::from(10.0));
        assert_eq!(field(&out, "work_total"), Value::from(80.0));
        assert_eq!(field(&out, "rx"), Value::from(2048.0));
        assert_eq!(field(&out, "tx"), Value::from(512.0));
        assert_eq!(field(&out, "load1"), Value::from(1.5));
        assert_eq!(field(&out, "load5"), Value::from(1.0));
        assert_eq!(field(&out, "load15"), Value::from(0.5));
        assert_eq!(field(&out, "uptime"), Value::from(90_000.0));
        assert_eq!(field(&out, "processes"), Value::from(412.0));
    }

    /// A probe a platform doesn't have is a gap, never a zero.
    #[test]
    fn what_a_machine_does_not_measure_is_absent() {
        let out = sample(json!({ "sampledAtMs": 5 })).unwrap();
        assert_eq!(field(&out, "t"), Value::from(5.0));
        for key in [
            "hostname",
            "os",
            "version",
            "cores",
            "cpu",
            "cpu_user",
            "mem_used",
            "mem_total",
            "disk_used",
            "work_used",
            "work_total",
            "rx",
            "tx",
            "load1",
            "uptime",
            "processes",
        ] {
            assert_eq!(field(&out, key), Value::Nil, "{key}");
        }
        // A gauge with no capacity measured nothing.
        let empty = sample(json!({ "sampledAtMs": 5, "memory": { "usedBytes": 0, "totalBytes": 0 } })).unwrap();
        assert_eq!(field(&empty, "mem_used"), Value::Nil);
        assert_eq!(field(&empty, "mem_total"), Value::Nil);
        // The project's volume is the disk's own: said once.
        let same = sample(json!({
            "sampledAtMs": 5,
            "disk": { "usedBytes": 100, "totalBytes": 400 },
            "workspaceDisk": { "usedBytes": 100, "totalBytes": 400 }
        }))
        .unwrap();
        assert_eq!(field(&same, "disk_total"), Value::from(400.0));
        assert_eq!(field(&same, "work_total"), Value::Nil);
        // Not a sample at all.
        assert_eq!(sample(json!({ "ok": true })), Err("failed".to_owned()));
        assert_eq!(sample(json!("soon")), Err("failed".to_owned()));
    }

    #[test]
    fn a_history_keeps_its_points_in_order_and_their_gaps() {
        let out = history(json!({
            "stepMs": 5000,
            "points": [
                { "t": 1000, "cpu": 0.25, "memUsed": 4, "memTotal": 8, "diskUsed": 1, "diskTotal": 2, "rxBps": 10, "txBps": 20, "load1": 0.75 },
                { "t": 6000 },
                { "t": 11000, "cpu": 0.5 }
            ]
        }))
        .unwrap();
        assert_eq!(field(&out, "step"), Value::from(5000.0));
        let Value::List(points) = field(&out, "points") else {
            panic!("no points");
        };
        assert_eq!(points.len(), 3);
        assert_eq!(field(&points[0], "t"), Value::from(1000.0));
        assert_eq!(field(&points[0], "cpu"), Value::from(0.25));
        assert_eq!(field(&points[0], "mem_used"), Value::from(4.0));
        assert_eq!(field(&points[0], "mem_total"), Value::from(8.0));
        assert_eq!(field(&points[0], "disk_used"), Value::from(1.0));
        assert_eq!(field(&points[0], "disk_total"), Value::from(2.0));
        assert_eq!(field(&points[0], "rx"), Value::from(10.0));
        assert_eq!(field(&points[0], "tx"), Value::from(20.0));
        assert_eq!(field(&points[0], "load1"), Value::from(0.75));
        // A sample that answered nothing is a point with nothing in it.
        assert_eq!(field(&points[1], "t"), Value::from(6000.0));
        for key in ["cpu", "mem_used", "rx", "load1"] {
            assert_eq!(field(&points[1], key), Value::Nil, "{key}");
        }
        assert_eq!(field(&points[2], "cpu"), Value::from(0.5));
        // An empty history is one; a step of no time isn't.
        let none = history(json!({ "stepMs": 60000, "points": [] })).unwrap();
        assert_eq!(field(&none, "points"), Value::List(Vec::new().into()));
        assert_eq!(history(json!({ "stepMs": 0, "points": [] })), Err("failed".to_owned()));
        assert_eq!(history(json!({ "points": [] })), Err("failed".to_owned()));
    }

    /// A failure is said as a word: an older engine's is that it has none.
    #[test]
    fn a_failure_is_an_outcome_word() {
        assert_eq!(problem("unknown method: GetHostMetrics"), "unsupported");
        assert_eq!(problem("UnknownMethod(\"GetHostMetricsHistory\")"), "unsupported");
        assert_eq!(problem("offline"), "offline");
        assert_eq!(problem("device unreachable"), "offline");
        assert_eq!(problem("not signed in"), "failed");
        assert_eq!(problem("signed out"), "signed_out");
        assert_eq!(problem("boom"), "failed");
    }

    /// Reads only: nothing here is in a preview's refused list, and nothing
    /// here acts for the person.
    #[test]
    fn a_preview_may_read_a_machine_s_vitals() {
        for name in ["forge.machines.metrics", "forge.machines.history"] {
            assert!(!crate::plugins::preview::BLOCKED.contains(&name), "{name}");
        }
    }
}
