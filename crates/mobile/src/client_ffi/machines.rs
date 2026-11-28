//! Machines (`zc::machines`): the Home list, one machine's page, and its
//! live vitals and history charts.

use std::sync::Arc;

use zeron_client as zc;

use super::{ChatIndicator, CoreClient, SessionRow};
use super::CoreResult;

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MachineRowView {
    pub id: String,
    pub name: String,
    /// SF Symbol for the platform.
    pub symbol: String,
    pub online: bool,
    pub session_count: u32,
}

impl From<zc::machines::MachineRow> for MachineRowView {
    fn from(r: zc::machines::MachineRow) -> Self {
        Self {
            id: r.id,
            name: r.name,
            symbol: r.symbol.to_owned(),
            online: r.online,
            session_count: r.session_count,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MachineProjectView {
    pub id: String,
    pub name: String,
    /// "code/zeron · Git · 3 sessions".
    pub detail: String,
    pub attention: Option<ChatIndicator>,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct MachinePageView {
    pub id: String,
    pub name: String,
    pub symbol: String,
    /// "macOS · Online".
    pub meta: String,
    pub online: bool,
    pub version: Option<String>,
    /// A Mac: its screen can be viewed.
    pub can_show_screen: bool,
    /// "2 working · 1 needs input · 4 idle".
    pub sessions_label: Option<String>,
    pub projects: Vec<MachineProjectView>,
    /// Working or waiting on the user, most urgent first.
    pub active: Vec<SessionRow>,
}

impl From<zc::machines::MachinePage> for MachinePageView {
    fn from(p: zc::machines::MachinePage) -> Self {
        Self {
            symbol: zc::machines::platform_symbol(&p.platform).to_owned(),
            sessions_label: p.counts.label(),
            id: p.id,
            name: p.name,
            meta: p.meta,
            online: p.online,
            version: p.version,
            can_show_screen: p.can_show_screen,
            projects: p
                .projects
                .into_iter()
                .map(|m| MachineProjectView {
                    id: m.id,
                    name: m.name,
                    detail: m.detail,
                    attention: m.attention.map(Into::into),
                })
                .collect(),
            active: p.active.iter().map(|r| (&**r).into()).collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum MetricsFeed {
    Waiting,
    Live,
    Unsupported,
    Unreachable,
}

impl From<zc::machines::FeedStatus> for MetricsFeed {
    fn from(s: zc::machines::FeedStatus) -> Self {
        use zc::machines::FeedStatus as S;
        match s {
            S::Waiting => Self::Waiting,
            S::Live => Self::Live,
            S::Unsupported => Self::Unsupported,
            S::Unreachable => Self::Unreachable,
        }
    }
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct VitalView {
    pub id: String,
    pub label: String,
    pub value: String,
    pub detail: Option<String>,
    /// Gauge fill, 0–1.
    pub ratio: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct MetricPoint {
    pub t_ms: i64,
    /// `None`: the probe didn't answer (a gap, not a zero).
    pub value: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct MetricSeriesView {
    pub id: String,
    pub label: String,
    /// Values are 0–1 (draw against 100%).
    pub is_ratio: bool,
    pub points: Vec<MetricPoint>,
    /// The newest value, formatted.
    pub latest: Option<String>,
    /// The peak in the window, formatted (the chart's ceiling for rates).
    pub peak: Option<String>,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct MachineVitalsView {
    pub status: MetricsFeed,
    /// Shown instead of numbers until they flow.
    pub note: Option<String>,
    pub tiles: Vec<VitalView>,
    pub series: Vec<MetricSeriesView>,
    /// `5m` / `1h` / `24h`.
    pub range: String,
    pub ranges: Vec<String>,
}

fn vitals_view(feed: &zc::machines::HostFeed) -> MachineVitalsView {
    use zc::machines::{MetricUnit, format_metric};
    let tiles = feed
        .latest
        .as_ref()
        .map(zc::machines::vitals)
        .unwrap_or_default()
        .into_iter()
        .map(|v| VitalView {
            id: v.id.to_owned(),
            label: v.label.to_owned(),
            value: v.value,
            detail: v.detail,
            ratio: v.ratio,
        })
        .collect();
    let series = zc::machines::series(&feed.points)
        .into_iter()
        .map(|s| {
            let values = s.points.iter().filter_map(|(_, v)| *v);
            let latest = s.points.iter().rev().find_map(|(_, v)| *v);
            let peak = values.fold(None, |m: Option<f32>, v| Some(m.map_or(v, |m| m.max(v))));
            MetricSeriesView {
                id: s.id.to_owned(),
                label: s.label.to_owned(),
                is_ratio: s.unit == MetricUnit::Ratio,
                latest: latest.map(|v| format_metric(s.unit, v)),
                peak: peak.map(|v| format_metric(s.unit, v)),
                points: s
                    .points
                    .into_iter()
                    .map(|(t_ms, value)| MetricPoint { t_ms, value })
                    .collect(),
            }
        })
        .collect();
    MachineVitalsView {
        status: feed.status.into(),
        note: feed.status.note().map(str::to_owned),
        tiles,
        series,
        range: feed.range.label().to_owned(),
        ranges: zeron_proto::host_metrics::HostRange::ALL
            .iter()
            .map(|r| r.label().to_owned())
            .collect(),
    }
}

/// One machine's vitals while its page is up.
#[derive(uniffi::Object)]
pub struct MachineMonitor(Arc<zc::machines::MachineMonitor>);

#[uniffi::export]
impl CoreClient {
    /// The Home list's machines: online first, then by name.
    pub fn machines(&self) -> Vec<MachineRowView> {
        self.client.machines().into_iter().map(Into::into).collect()
    }

    /// One machine's page (`None` for an unknown device or a phone).
    pub fn machine_page(&self, device_id: String) -> Option<MachinePageView> {
        self.client.machine_page(&device_id).map(Into::into)
    }

    /// Remove a device from the account (it returns if it boots again).
    pub fn remove_device(&self, device_id: String) -> CoreResult<()> {
        Ok(self.client.remove_device(&device_id)?)
    }

    pub fn machine_monitor(&self, device_id: String) -> Arc<MachineMonitor> {
        Arc::new(MachineMonitor(Arc::new(zc::machines::MachineMonitor::new(
            self.client.clone(),
            device_id,
        ))))
    }
}

#[uniffi::export]
impl MachineMonitor {
    /// One reading (history first when the chart is empty). Call every ~2s
    /// while the page is visible; failures show up in `vitals().status`.
    pub async fn poll(&self) {
        let monitor = self.0.clone();
        let _ = zc::runtime::run(async move {
            monitor.poll().await;
            Ok::<_, zc::ClientError>(())
        })
        .await;
    }

    /// Switch the chart to `5m` / `1h` / `24h` and fetch that history.
    pub async fn set_range(&self, range: String) {
        let Some(range) = zc::machines::parse_range(&range) else {
            return;
        };
        let monitor = self.0.clone();
        let _ = zc::runtime::run(async move {
            monitor.set_range(range).await;
            Ok::<_, zc::ClientError>(())
        })
        .await;
    }

    pub fn vitals(&self) -> MachineVitalsView {
        vitals_view(&self.0.feed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeron_proto::host_metrics::{CpuSample, HostMetrics, HostPoint};

    #[test]
    fn the_vitals_view_formats_series_and_tiles() {
        let mut feed = zc::machines::HostFeed::default();
        assert_eq!(
            vitals_view(&feed).note.as_deref(),
            Some("Waiting for the first reading…")
        );
        feed.points = vec![
            HostPoint {
                t: 1,
                cpu: Some(0.2),
                rx_bps: Some(1024),
                ..HostPoint::default()
            },
            HostPoint {
                t: 2,
                cpu: Some(0.6),
                rx_bps: None,
                ..HostPoint::default()
            },
        ];
        feed.apply_sample(HostMetrics {
            sampled_at_ms: 10_000,
            cpu: Some(CpuSample {
                usage: 0.4,
                user: 0.4,
                system: 0.0,
            }),
            ..HostMetrics::default()
        });
        let view = vitals_view(&feed);
        assert_eq!(view.status, MetricsFeed::Live);
        assert_eq!(view.note, None);
        assert_eq!(view.tiles.len(), 1);
        let cpu = &view.series[0];
        assert!(cpu.is_ratio);
        assert_eq!(cpu.latest.as_deref(), Some("40%"));
        assert_eq!(cpu.peak.as_deref(), Some("60%"));
        let rx = view.series.iter().find(|s| s.id == "network").unwrap();
        assert!(!rx.is_ratio);
        assert_eq!(rx.latest.as_deref(), Some("1.0 KB/s"));
        assert_eq!(view.ranges, ["5m", "1h", "24h"]);
    }
}
