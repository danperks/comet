//! Host telemetry — `GetHostMetrics` / `GetHostMetricsHistory` wire types.
//!
//! Rates (CPU usage, network bps) are deltas between two real samples. A first
//! sample on a fresh sampler leaves those fields `None`; they are never
//! invented. History points keep the same honesty: a missing probe is a gap,
//! not a zero.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Host-metrics RPC methods. Both relay-forwardable (`targetDeviceId` picks
/// the device): the numbers describe the machine that answers.
pub mod methods {
    /// `{ workspacePath? }` → `HostMetrics`, a fresh full sample of this host.
    pub const GET_HOST_METRICS: &str = "GetHostMetrics";
    /// `{ range: "5m" | "1h" | "24h" }` → `HostHistory` from the in-memory
    /// rings (reset when the engine restarts).
    pub const GET_HOST_METRICS_HISTORY: &str = "GetHostMetricsHistory";
}

/// One probe of the engine's own host. Optional fields stay `None` when the
/// platform has no probe — remotes that only heartbeat must not invent them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HostMetrics {
    pub sampled_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<CpuSample>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<ByteGauge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk: Option<ByteGauge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_disk: Option<ByteGauge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<NetworkSample>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load: Option<LoadSample>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uptime_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_count: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CpuSample {
    /// 0.0–1.0 non-idle fraction since the previous sample.
    pub usage: f32,
    pub user: f32,
    pub system: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ByteGauge {
    pub used_bytes: u64,
    pub total_bytes: u64,
}

impl ByteGauge {
    pub fn ratio(self) -> f32 {
        if self.total_bytes == 0 {
            0.0
        } else {
            (self.used_bytes as f64 / self.total_bytes as f64) as f32
        }
    }

    /// Same capacity usually means the same mount — skip a duplicate panel.
    pub fn same_volume(self, other: Self) -> bool {
        self.total_bytes == other.total_bytes && self.total_bytes > 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkSample {
    pub rx_bps: u64,
    pub tx_bps: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadSample {
    pub one: f32,
    pub five: f32,
    pub fifteen: f32,
}

/// Window a `GetHostMetricsHistory` call asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HostRange {
    #[serde(rename = "5m")]
    FiveMinutes,
    #[serde(rename = "1h")]
    Hour,
    #[serde(rename = "24h")]
    Day,
}

impl HostRange {
    pub const ALL: [Self; 3] = [Self::FiveMinutes, Self::Hour, Self::Day];

    pub fn label(self) -> &'static str {
        match self {
            Self::FiveMinutes => "5m",
            Self::Hour => "1h",
            Self::Day => "24h",
        }
    }

    pub fn span_ms(self) -> i64 {
        match self {
            Self::FiveMinutes => 5 * 60_000,
            Self::Hour => 60 * 60_000,
            Self::Day => 24 * 60 * 60_000,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostHistoryParams {
    pub range: HostRange,
}

/// One compact history point. Every gauge is optional: a probe that did not
/// answer is a gap in the chart, never a zero.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostPoint {
    /// Sample time, unix ms.
    pub t: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_used: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_total: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_used: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_total: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rx_bps: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_bps: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load1: Option<f32>,
}

impl HostPoint {
    pub fn from_metrics(m: &HostMetrics) -> Self {
        Self {
            t: m.sampled_at_ms,
            cpu: m.cpu.as_ref().map(|c| c.usage),
            mem_used: m.memory.map(|g| g.used_bytes),
            mem_total: m.memory.map(|g| g.total_bytes),
            disk_used: m.disk.map(|g| g.used_bytes),
            disk_total: m.disk.map(|g| g.total_bytes),
            rx_bps: m.network.map(|n| n.rx_bps),
            tx_bps: m.network.map(|n| n.tx_bps),
            load1: m.load.as_ref().map(|l| l.one),
        }
    }

    pub fn memory(&self) -> Option<ByteGauge> {
        Some(ByteGauge {
            used_bytes: self.mem_used?,
            total_bytes: self.mem_total?,
        })
    }

    pub fn disk(&self) -> Option<ByteGauge> {
        Some(ByteGauge {
            used_bytes: self.disk_used?,
            total_bytes: self.disk_total?,
        })
    }

    /// Mean of `points`, stamped `t`. Each field averages only the points that
    /// carry it, so a bucket with no CPU readings stays a gap. `None` for an
    /// empty slice.
    pub fn mean(t: i64, points: &[HostPoint]) -> Option<Self> {
        if points.is_empty() {
            return None;
        }
        fn avg_f(values: impl Iterator<Item = Option<f32>>) -> Option<f32> {
            let (sum, n) = values
                .flatten()
                .fold((0.0f64, 0u32), |(s, n), v| (s + v as f64, n + 1));
            (n > 0).then(|| (sum / n as f64) as f32)
        }
        fn avg_u(values: impl Iterator<Item = Option<u64>>) -> Option<u64> {
            let (sum, n) = values
                .flatten()
                .fold((0u128, 0u128), |(s, n), v| (s + v as u128, n + 1));
            (n > 0).then(|| (sum / n) as u64)
        }
        Some(Self {
            t,
            cpu: avg_f(points.iter().map(|p| p.cpu)),
            mem_used: avg_u(points.iter().map(|p| p.mem_used)),
            mem_total: avg_u(points.iter().map(|p| p.mem_total)),
            disk_used: avg_u(points.iter().map(|p| p.disk_used)),
            disk_total: avg_u(points.iter().map(|p| p.disk_total)),
            rx_bps: avg_u(points.iter().map(|p| p.rx_bps)),
            tx_bps: avg_u(points.iter().map(|p| p.tx_bps)),
            load1: avg_f(points.iter().map(|p| p.load1)),
        })
    }
}

/// `GetHostMetricsHistory` reply: points oldest→newest, `step_ms` apart
/// (nominally — the host may have slept between two of them).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostHistory {
    pub step_ms: i64,
    pub points: Vec<HostPoint>,
}

/// In-session ring of live samples. Cap drops the oldest; never pads with
/// invented points.
#[derive(Debug, Clone)]
pub struct MetricRing<T> {
    samples: std::collections::VecDeque<T>,
    cap: usize,
}

impl<T> MetricRing<T> {
    pub fn new(cap: usize) -> Self {
        Self {
            samples: std::collections::VecDeque::new(),
            cap: cap.max(1),
        }
    }

    pub fn cap(&self) -> usize {
        self.cap
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn push(&mut self, sample: T) {
        if self.samples.len() >= self.cap {
            self.samples.pop_front();
        }
        self.samples.push_back(sample);
    }

    pub fn last(&self) -> Option<&T> {
        self.samples.back()
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.samples.iter()
    }

    pub fn series<F, U>(&self, f: F) -> Vec<U>
    where
        F: FnMut(&T) -> Option<U>,
    {
        self.samples.iter().filter_map(f).collect()
    }
}

impl<T> Default for MetricRing<T> {
    fn default() -> Self {
        Self::new(90)
    }
}

/// CPU fraction from two raw tick snapshots. `None` when the counter did not
/// advance (first sample, or a stalled clock).
pub fn cpu_from_ticks(prev: CpuTicks, next: CpuTicks) -> Option<CpuSample> {
    let user = next.user.saturating_sub(prev.user);
    let system = next.system.saturating_sub(prev.system);
    let idle = next.idle.saturating_sub(prev.idle);
    let nice = next.nice.saturating_sub(prev.nice);
    let irq = next.irq.saturating_sub(prev.irq);
    let total = user
        .saturating_add(system)
        .saturating_add(idle)
        .saturating_add(nice)
        .saturating_add(irq);
    if total == 0 {
        return None;
    }
    let t = total as f32;
    let user_f = (user + nice) as f32 / t;
    let system_f = (system + irq) as f32 / t;
    Some(CpuSample {
        usage: (user_f + system_f).clamp(0.0, 1.0),
        user: user_f,
        system: system_f,
    })
}

/// Kernel tick counters shared by the macOS / Linux probes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CpuTicks {
    pub user: u64,
    pub nice: u64,
    pub system: u64,
    pub idle: u64,
    pub irq: u64,
}

/// Network byte counters for a rate calculation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NetCounters {
    pub rx: u64,
    pub tx: u64,
}

/// Bytes/sec between two counter snapshots. `None` when `dt` is too small or
/// counters went backwards (interface reset).
pub fn network_bps(prev: NetCounters, next: NetCounters, dt_secs: f64) -> Option<NetworkSample> {
    if dt_secs < 0.05 {
        return None;
    }
    if next.rx < prev.rx || next.tx < prev.tx {
        return None;
    }
    let rx = ((next.rx - prev.rx) as f64 / dt_secs).round() as u64;
    let tx = ((next.tx - prev.tx) as f64 / dt_secs).round() as u64;
    Some(NetworkSample {
        rx_bps: rx,
        tx_bps: tx,
    })
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

pub fn format_bps(bps: u64) -> String {
    format!("{}/s", format_bytes(bps))
}

pub fn format_percent(ratio: f32) -> String {
    format!("{:.0}%", (ratio * 100.0).clamp(0.0, 100.0))
}

pub fn format_uptime(secs: u64) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    let rem = secs % 60;
    if days > 0 {
        if hours > 0 {
            format!("{days}d {hours}h")
        } else {
            format!("{days}d")
        }
    } else if hours > 0 {
        if mins > 0 {
            format!("{hours}h {mins}m")
        } else {
            format!("{hours}h")
        }
    } else if mins > 0 {
        if rem > 0 {
            format!("{mins}m {rem}s")
        } else {
            format!("{mins}m")
        }
    } else {
        format!("{rem}s")
    }
}

/// Boot instant inferred from a real uptime sample (not a clock we invent).
pub fn boot_at(sampled_at_ms: i64, uptime_secs: u64) -> Option<DateTime<Utc>> {
    DateTime::<Utc>::from_timestamp_millis(sampled_at_ms - (uptime_secs as i64) * 1000)
}

pub fn format_boot_since(sampled_at_ms: i64, uptime_secs: u64) -> Option<String> {
    let at = boot_at(sampled_at_ms, uptime_secs)?;
    Some(at.format("%d %b %H:%M").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_from_ticks_idle_and_busy() {
        let prev = CpuTicks {
            user: 10,
            nice: 0,
            system: 5,
            idle: 85,
            irq: 0,
        };
        assert!(cpu_from_ticks(prev, prev).is_none());
        let next = CpuTicks {
            user: 20,
            nice: 0,
            system: 15,
            idle: 85,
            irq: 0,
        };
        let sample = cpu_from_ticks(prev, next).expect("advanced");
        assert!((sample.usage - 1.0).abs() < 1e-5);
        assert!((sample.user - 0.5).abs() < 1e-5);
        assert!((sample.system - 0.5).abs() < 1e-5);

        let mixed = CpuTicks {
            user: 20,
            nice: 0,
            system: 5,
            idle: 175,
            irq: 0,
        };
        let sample = cpu_from_ticks(prev, mixed).expect("advanced");
        assert!((sample.usage - 0.1).abs() < 1e-5);
        assert!((sample.user - 0.1).abs() < 1e-5);
        assert!(sample.system.abs() < 1e-5);
    }

    #[test]
    fn network_bps_needs_time_and_monotonic_counters() {
        let a = NetCounters { rx: 1_000, tx: 100 };
        let b = NetCounters {
            rx: 3_000,
            tx: 1_100,
        };
        assert!(network_bps(a, b, 0.01).is_none());
        let rate = network_bps(a, b, 2.0).expect("dt ok");
        assert_eq!(rate.rx_bps, 1_000);
        assert_eq!(rate.tx_bps, 500);
        assert!(network_bps(b, a, 2.0).is_none());
    }

    #[test]
    fn format_helpers() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1024), "1.0 KB");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(1 << 20), "1.0 MB");
        assert_eq!(format_bps(1500), "1.5 KB/s");
        assert_eq!(format_percent(0.234), "23%");
        assert_eq!(format_uptime(0), "0s");
        assert_eq!(format_uptime(45), "45s");
        assert_eq!(format_uptime(90), "1m 30s");
        assert_eq!(format_uptime(3600), "1h");
        assert_eq!(format_uptime(3660), "1h 1m");
        assert_eq!(format_uptime(90_000), "1d 1h");
        let boot = boot_at(1_700_000_000_000, 3_600).expect("boot");
        assert_eq!(boot.timestamp(), 1_700_000_000 - 3_600);
        assert!(format_boot_since(1_700_000_000_000, 3_600).is_some());
    }

    #[test]
    fn metric_ring_caps_and_drops_none_in_series() {
        let mut ring = MetricRing::new(3);
        ring.push(1u32);
        ring.push(2);
        ring.push(3);
        ring.push(4);
        assert_eq!(ring.len(), 3);
        let values: Vec<u32> = ring.iter().copied().collect();
        assert_eq!(values, vec![2, 3, 4]);
        let even: Vec<u32> = ring.series(|n| (*n % 2 == 0).then_some(*n));
        assert_eq!(even, vec![2, 4]);
    }

    #[test]
    fn host_metrics_wire_is_camel_case_without_history() {
        let latest = HostMetrics {
            sampled_at_ms: 3,
            app_version: Some("1.0".into()),
            memory: Some(ByteGauge {
                used_bytes: 1,
                total_bytes: 2,
            }),
            ..HostMetrics::default()
        };
        let json = serde_json::to_value(&latest).expect("json");
        assert_eq!(json["sampledAtMs"], 3);
        assert_eq!(json["appVersion"], "1.0");
        assert_eq!(json["memory"]["usedBytes"], 1);
        assert!(json.get("history").is_none());
        assert!(json.get("cpu").is_none(), "missing probes are omitted");
        // Older hosts' extra fields are tolerated.
        let mut old = json.clone();
        old["history"] = serde_json::json!([]);
        old["daemonInstalled"] = serde_json::json!(true);
        let decoded: HostMetrics = serde_json::from_value(old).expect("decode");
        assert_eq!(decoded, latest);
    }

    #[test]
    fn host_range_and_history_wire() {
        for (range, wire) in [
            (HostRange::FiveMinutes, "5m"),
            (HostRange::Hour, "1h"),
            (HostRange::Day, "24h"),
        ] {
            assert_eq!(serde_json::to_value(range).unwrap(), wire);
            assert_eq!(range.label(), wire);
            let p: HostHistoryParams =
                serde_json::from_value(serde_json::json!({ "range": wire })).unwrap();
            assert_eq!(p.range, range);
        }
        assert!(
            serde_json::from_value::<HostHistoryParams>(serde_json::json!({ "range": "7d" }))
                .is_err()
        );
        let history = HostHistory {
            step_ms: 5_000,
            points: vec![HostPoint {
                t: 10,
                cpu: Some(0.5),
                rx_bps: Some(9),
                ..HostPoint::default()
            }],
        };
        let json = serde_json::to_value(&history).unwrap();
        assert_eq!(json["stepMs"], 5_000);
        assert_eq!(json["points"][0]["rxBps"], 9);
        assert!(json["points"][0].get("memUsed").is_none());
    }

    #[test]
    fn host_point_mean_skips_gaps_per_field() {
        assert!(HostPoint::mean(0, &[]).is_none());
        let points = [
            HostPoint {
                t: 1,
                cpu: Some(0.2),
                mem_used: Some(10),
                mem_total: Some(100),
                ..HostPoint::default()
            },
            HostPoint {
                t: 2,
                cpu: None,
                mem_used: Some(30),
                mem_total: Some(100),
                ..HostPoint::default()
            },
            HostPoint {
                t: 3,
                cpu: Some(0.4),
                ..HostPoint::default()
            },
        ];
        let mean = HostPoint::mean(60_000, &points).expect("mean");
        assert_eq!(mean.t, 60_000);
        assert!((mean.cpu.unwrap() - 0.3).abs() < 1e-5);
        assert_eq!(mean.mem_used, Some(20));
        assert_eq!(mean.memory().map(|g| g.total_bytes), Some(100));
        assert!(mean.rx_bps.is_none(), "no readings stays a gap");
        assert!(mean.disk().is_none());
    }

    #[test]
    fn host_point_from_metrics_carries_gauges() {
        let m = HostMetrics {
            sampled_at_ms: 7,
            cpu: Some(CpuSample {
                usage: 0.25,
                user: 0.2,
                system: 0.05,
            }),
            disk: Some(ByteGauge {
                used_bytes: 5,
                total_bytes: 50,
            }),
            load: Some(LoadSample {
                one: 1.5,
                five: 1.0,
                fifteen: 0.5,
            }),
            ..HostMetrics::default()
        };
        let p = HostPoint::from_metrics(&m);
        assert_eq!(p.t, 7);
        assert_eq!(p.cpu, Some(0.25));
        assert_eq!(p.disk().map(|g| g.used_bytes), Some(5));
        assert_eq!(p.load1, Some(1.5));
        assert!(p.memory().is_none());
        assert!(p.rx_bps.is_none());
    }

    #[test]
    fn byte_gauge_ratio_and_same_volume() {
        let a = ByteGauge {
            used_bytes: 25,
            total_bytes: 100,
        };
        assert!((a.ratio() - 0.25).abs() < 1e-5);
        let b = ByteGauge {
            used_bytes: 10,
            total_bytes: 100,
        };
        assert!(a.same_volume(b));
        assert!(!a.same_volume(ByteGauge {
            used_bytes: 25,
            total_bytes: 200,
        }));
        assert_eq!(
            ByteGauge {
                used_bytes: 1,
                total_bytes: 0,
            }
            .ratio(),
            0.0
        );
    }
}
