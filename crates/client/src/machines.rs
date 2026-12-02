//! Machines for viewer devices: the phone's shape of the desktop's Machines
//! page (`crates/ui/src/shell/machines.rs`). The list and each machine's page
//! are read from the workspace (devices, projects, sessions); the vitals come
//! from the machine itself (`GetHostMetrics` / `GetHostMetricsHistory`, the
//! engine's host sampler) through [`MachineMonitor`].
//!
//! Numbers stay honest the way the sampler's are: a probe that didn't answer
//! is a gap, never a zero, and an engine without the RPCs says so.

use std::sync::{Arc, Mutex};

use serde_json::json;
use zeron_proto::ChatIndicator;
use zeron_proto::host_metrics::{
    HostHistory, HostMetrics, HostPoint, HostRange, format_boot_since, format_bps, format_bytes,
    format_percent, format_uptime, methods,
};

use crate::error::{ClientError, Result};
use crate::workspace::{DeviceView, ProjectView, SessionRow, relative_time_label};
use crate::{Client, lock, now_ms};

// ── the list ────────────────────────────────────────────────────────────────

/// One machine in the Home list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineRow {
    pub id: String,
    pub name: String,
    /// SF Symbol for the platform.
    pub symbol: &'static str,
    pub online: bool,
    pub session_count: u32,
}

/// Machines are the devices that run sessions (desktops, laptops, servers).
pub fn is_machine(device: &DeviceView) -> bool {
    device.is_execution_host && !matches!(device.platform.as_str(), "web")
}

/// Online first, then by name.
pub fn machine_rows(devices: &[DeviceView]) -> Vec<MachineRow> {
    let mut machines: Vec<&DeviceView> = devices.iter().filter(|d| is_machine(d)).collect();
    machines.sort_by(|a, b| {
        b.online
            .cmp(&a.online)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
    machines
        .into_iter()
        .map(|d| MachineRow {
            id: d.id.clone(),
            name: d.name.clone(),
            symbol: platform_symbol(&d.platform),
            online: d.online,
            session_count: d.session_count,
        })
        .collect()
}

pub fn platform_symbol(platform: &str) -> &'static str {
    match platform {
        "macos" | "darwin" => "laptopcomputer",
        "linux" => "server.rack",
        "windows" => "pc",
        _ => "desktopcomputer",
    }
}

pub fn platform_label(platform: &str) -> String {
    match platform {
        "macos" | "darwin" => "macOS".into(),
        "linux" => "Linux".into(),
        "windows" => "Windows".into(),
        "" => "Unknown platform".into(),
        other => other.to_owned(),
    }
}

/// Screen capture exists on macOS hosts only.
pub fn can_show_screen(platform: &str) -> bool {
    matches!(platform, "macos" | "darwin")
}

// ── one machine's page ──────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionCounts {
    pub working: usize,
    pub awaiting: usize,
    pub idle: usize,
    pub errored: usize,
    pub completed: usize,
}

impl SessionCounts {
    pub fn of(statuses: impl IntoIterator<Item = ChatIndicator>) -> Self {
        let mut counts = Self::default();
        for status in statuses {
            match status {
                ChatIndicator::Working | ChatIndicator::Waiting => counts.working += 1,
                ChatIndicator::AwaitingInput => counts.awaiting += 1,
                ChatIndicator::Idle => counts.idle += 1,
                ChatIndicator::Errored => counts.errored += 1,
                ChatIndicator::Completed => counts.completed += 1,
            }
        }
        counts
    }

    pub fn total(self) -> usize {
        self.working + self.awaiting + self.idle + self.errored + self.completed
    }

    /// "2 working · 1 needs input · 4 idle", `None` with no sessions.
    pub fn label(self) -> Option<String> {
        let parts: Vec<String> = [
            (self.working, "working"),
            (self.awaiting, "needs input"),
            (self.errored, "errored"),
            (self.completed, "done"),
            (self.idle, "idle"),
        ]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, word)| format!("{n} {word}"))
        .collect();
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineProject {
    pub id: String,
    pub name: String,
    /// "code/zeron · Git · 3 sessions".
    pub detail: String,
    /// The most urgent live session in it (working or needs input).
    pub attention: Option<ChatIndicator>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MachinePage {
    pub id: String,
    pub name: String,
    pub platform: String,
    /// "macOS · Online" / "macOS · Last seen 4h ago".
    pub meta: String,
    pub online: bool,
    pub version: Option<String>,
    pub can_show_screen: bool,
    pub counts: SessionCounts,
    pub projects: Vec<MachineProject>,
    /// Working or waiting on the user, most urgent first.
    pub active: Vec<Arc<SessionRow>>,
}

fn attention_rank(status: ChatIndicator) -> u8 {
    match status {
        ChatIndicator::AwaitingInput => 0,
        ChatIndicator::Working | ChatIndicator::Waiting => 1,
        ChatIndicator::Errored => 2,
        ChatIndicator::Completed => 3,
        ChatIndicator::Idle => 4,
    }
}

fn is_live(status: ChatIndicator) -> bool {
    matches!(
        status,
        ChatIndicator::Working | ChatIndicator::AwaitingInput
    )
}

/// The last two path segments ("code/zeron").
pub fn project_path_label(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let parts: Vec<&str> = trimmed
        .split(['/', '\\'])
        .filter(|s| !s.is_empty())
        .collect();
    match parts.as_slice() {
        [] => trimmed.to_owned(),
        [one] => (*one).to_owned(),
        [.., a, b] => format!("{a}/{b}"),
    }
}

fn session_count_label(n: usize) -> String {
    match n {
        0 => "No sessions".into(),
        1 => "1 session".into(),
        n => format!("{n} sessions"),
    }
}

impl MachinePage {
    /// `sessions` is every chat row; the page keeps the device's live,
    /// top-level ones.
    pub fn build<'a>(
        device: &DeviceView,
        projects: &[ProjectView],
        sessions: impl IntoIterator<Item = &'a Arc<SessionRow>>,
        now_ms: i64,
    ) -> Self {
        let hosted: Vec<&Arc<SessionRow>> = sessions
            .into_iter()
            .filter(|s| s.device_id == device.id && !s.archived && s.parent_chat_id.is_none())
            .collect();
        let counts = SessionCounts::of(hosted.iter().map(|s| s.indicator));
        let mut active: Vec<Arc<SessionRow>> = hosted
            .iter()
            .filter(|s| is_live(s.indicator))
            .map(|s| Arc::clone(s))
            .collect();
        active.sort_by(|a, b| {
            attention_rank(a.indicator)
                .cmp(&attention_rank(b.indicator))
                .then_with(|| b.last_activity_ms.cmp(&a.last_activity_ms))
        });
        let mut on_device: Vec<&ProjectView> = projects
            .iter()
            .filter(|p| p.device_id == device.id)
            .collect();
        on_device.sort_by_key(|p| p.name.to_lowercase());
        let projects = on_device
            .into_iter()
            .map(|p| {
                let members = hosted
                    .iter()
                    .filter(|s| s.project.as_ref().is_some_and(|r| r.id == p.id));
                let attention = members
                    .clone()
                    .map(|s| s.indicator)
                    .filter(|s| is_live(*s))
                    .min_by_key(|s| attention_rank(*s));
                let mut detail = vec![project_path_label(&p.path)];
                if p.git_detected {
                    detail.push("Git".into());
                }
                detail.push(session_count_label(members.count()));
                MachineProject {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    detail: detail.join(" · "),
                    attention,
                }
            })
            .collect();
        let presence = if device.online {
            "Online".to_owned()
        } else {
            match device.last_seen_ms {
                Some(at) => match relative_time_label(at, now_ms).as_str() {
                    "now" => "Last seen just now".to_owned(),
                    ago => format!("Last seen {ago} ago"),
                },
                None => "Offline".to_owned(),
            }
        };
        Self {
            id: device.id.clone(),
            name: device.name.clone(),
            platform: device.platform.clone(),
            meta: format!("{} · {presence}", platform_label(&device.platform)),
            online: device.online,
            version: device.version.clone(),
            can_show_screen: can_show_screen(&device.platform),
            counts,
            projects,
            active,
        }
    }
}

impl Client {
    /// The Home list's machines.
    pub fn machines(&self) -> Vec<MachineRow> {
        machine_rows(&self.workspace().devices)
    }

    /// Remove a device from the account's list (its row is tombstoned; its
    /// chats and projects stay). It comes back if that device boots again.
    /// This device can't remove itself.
    pub fn remove_device(&self, device_id: &str) -> Result<()> {
        if device_id == self.device_id() {
            return Err(ClientError::InvalidArgument("this device can't remove itself".into()));
        }
        if self.inner.registry_write(|doc| doc.delete_device(device_id))? {
            Ok(())
        } else {
            Err(ClientError::NotFound(device_id.to_owned()))
        }
    }

    /// One machine's page, or `None` for a device the registry doesn't know
    /// (or one that isn't a machine).
    pub fn machine_page(&self, device_id: &str) -> Option<MachinePage> {
        let workspace = self.workspace();
        let device = workspace
            .devices
            .iter()
            .find(|d| d.id == device_id && is_machine(d))?;
        Some(MachinePage::build(
            device,
            &workspace.projects,
            workspace.sessions.values(),
            now_ms(),
        ))
    }
}

// ── vitals ──────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FeedStatus {
    /// Asked, nothing back yet.
    #[default]
    Waiting,
    Live,
    /// The engine has no host sampler (older Zeron).
    Unsupported,
    Unreachable,
}

impl FeedStatus {
    /// The line shown instead of numbers, `None` once they flow.
    pub fn note(self) -> Option<&'static str> {
        match self {
            Self::Waiting => Some("Waiting for the first reading…"),
            Self::Live => None,
            Self::Unsupported => Some("This machine's Zeron doesn't report metrics."),
            Self::Unreachable => Some("Can't reach this machine right now."),
        }
    }
}

fn default_step(range: HostRange) -> i64 {
    match range {
        HostRange::FiveMinutes | HostRange::Hour => 5_000,
        HostRange::Day => 60_000,
    }
}

/// History seeded once per range, then extended by each poll (the desktop's
/// `HostFeed`).
#[derive(Debug, Clone, PartialEq)]
pub struct HostFeed {
    pub status: FeedStatus,
    pub latest: Option<HostMetrics>,
    pub points: Vec<HostPoint>,
    pub step_ms: i64,
    pub range: HostRange,
}

impl Default for HostFeed {
    fn default() -> Self {
        Self {
            status: FeedStatus::Waiting,
            latest: None,
            points: Vec::new(),
            step_ms: default_step(HostRange::FiveMinutes),
            range: HostRange::FiveMinutes,
        }
    }
}

impl HostFeed {
    /// Switch range: the old points belong to another window.
    pub fn set_range(&mut self, range: HostRange) {
        if self.range != range {
            self.range = range;
            self.step_ms = default_step(range);
            self.points.clear();
        }
    }

    /// History for `range` replaces the chart, keeping live points newer than
    /// its last one (a poll can land while history is in flight).
    pub fn seed(&mut self, range: HostRange, history: HostHistory) {
        if range != self.range {
            return;
        }
        let newest = history.points.last().map_or(i64::MIN, |p| p.t);
        let fresh: Vec<HostPoint> = self
            .points
            .iter()
            .filter(|p| p.t > newest)
            .copied()
            .collect();
        self.step_ms = if history.step_ms > 0 {
            history.step_ms
        } else {
            default_step(range)
        };
        self.points = history.points;
        self.points.extend(fresh);
    }

    /// A poll: the latest reading, and a chart point once a step has passed.
    pub fn apply_sample(&mut self, metrics: HostMetrics) {
        let point = HostPoint::from_metrics(&metrics);
        let step = self.step_ms.max(1);
        if self
            .points
            .last()
            .is_none_or(|last| point.t - last.t >= step)
        {
            self.points.push(point);
        }
        let floor = point.t - self.range.span_ms();
        self.points.retain(|p| p.t >= floor);
        self.latest = Some(metrics);
        self.status = FeedStatus::Live;
    }

    /// A failed poll only matters before the first reading: a live feed keeps
    /// its last numbers through a blip.
    pub fn apply_error(&mut self, error: &ClientError) {
        if self.status == FeedStatus::Live {
            return;
        }
        self.status = match error {
            ClientError::Unsupported(_) => FeedStatus::Unsupported,
            ClientError::HostError(m) if m.to_ascii_lowercase().contains("unknown method") => {
                FeedStatus::Unsupported
            }
            _ => FeedStatus::Unreachable,
        };
    }
}

/// One reading tile.
#[derive(Debug, Clone, PartialEq)]
pub struct Vital {
    /// `cpu`, `memory`, `disk`, `workspace-disk`, `network`, `load`,
    /// `uptime`, `processes`; the chartable ones match [`MetricSeries::id`].
    pub id: &'static str,
    pub label: &'static str,
    pub value: String,
    pub detail: Option<String>,
    /// Fill for a gauge (0–1).
    pub ratio: Option<f32>,
}

/// The tiles for a reading, only for probes that answered.
pub fn vitals(m: &HostMetrics) -> Vec<Vital> {
    let mut out = Vec::new();
    if let Some(cpu) = &m.cpu {
        out.push(Vital {
            id: "cpu",
            label: "CPU",
            value: format_percent(cpu.usage),
            detail: m.cpu_count.map(|n| format!("{n} cores")),
            ratio: Some(cpu.usage.clamp(0.0, 1.0)),
        });
    }
    if let Some(mem) = m.memory {
        out.push(Vital {
            id: "memory",
            label: "Memory",
            value: format_percent(mem.ratio()),
            detail: Some(format!(
                "{} of {}",
                format_bytes(mem.used_bytes),
                format_bytes(mem.total_bytes)
            )),
            ratio: Some(mem.ratio().clamp(0.0, 1.0)),
        });
    }
    if let Some(disk) = m.disk {
        out.push(Vital {
            id: "disk",
            label: "Disk",
            value: format_percent(disk.ratio()),
            detail: Some(format!(
                "{} free",
                format_bytes(disk.total_bytes.saturating_sub(disk.used_bytes))
            )),
            ratio: Some(disk.ratio().clamp(0.0, 1.0)),
        });
    }
    if let Some(ws) = m.workspace_disk
        && !m.disk.is_some_and(|d| d.same_volume(ws))
    {
        out.push(Vital {
            id: "workspace-disk",
            label: "Project disk",
            value: format_percent(ws.ratio()),
            detail: Some(format!(
                "{} free",
                format_bytes(ws.total_bytes.saturating_sub(ws.used_bytes))
            )),
            ratio: Some(ws.ratio().clamp(0.0, 1.0)),
        });
    }
    if let Some(net) = m.network {
        out.push(Vital {
            id: "network",
            label: "Network",
            value: format!("↓ {}", format_bps(net.rx_bps)),
            detail: Some(format!("↑ {}", format_bps(net.tx_bps))),
            ratio: None,
        });
    }
    if let Some(load) = &m.load {
        out.push(Vital {
            id: "load",
            label: "Load",
            value: format!("{:.2}", load.one),
            detail: Some(format!("{:.2} · {:.2}", load.five, load.fifteen)),
            ratio: m
                .cpu_count
                .filter(|n| *n > 0)
                .map(|n| (load.one / n as f32).clamp(0.0, 1.0)),
        });
    }
    if let Some(up) = m.uptime_secs {
        out.push(Vital {
            id: "uptime",
            label: "Uptime",
            value: format_uptime(up),
            detail: format_boot_since(m.sampled_at_ms, up).map(|at| format!("since {at}")),
            ratio: None,
        });
    }
    if let Some(n) = m.process_count {
        out.push(Vital {
            id: "processes",
            label: "Processes",
            value: n.to_string(),
            detail: None,
            ratio: None,
        });
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricUnit {
    /// 0–1, drawn against a fixed 100% ceiling.
    Ratio,
    BytesPerSecond,
    Load,
}

/// One chartable metric over the feed's window; `None` values are gaps.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricSeries {
    pub id: &'static str,
    pub label: &'static str,
    pub unit: MetricUnit,
    pub points: Vec<(i64, Option<f32>)>,
}

fn ratio_of(used: Option<u64>, total: Option<u64>) -> Option<f32> {
    match (used, total) {
        (Some(u), Some(t)) if t > 0 => Some((u as f64 / t as f64) as f32),
        _ => None,
    }
}

/// The charts for a window of points; a metric no point carries is left out.
pub fn series(points: &[HostPoint]) -> Vec<MetricSeries> {
    type Pick = fn(&HostPoint) -> Option<f32>;
    let specs: [(&'static str, &'static str, MetricUnit, Pick); 6] = [
        ("cpu", "CPU", MetricUnit::Ratio, |p| p.cpu),
        ("memory", "Memory", MetricUnit::Ratio, |p| {
            ratio_of(p.mem_used, p.mem_total)
        }),
        ("disk", "Disk", MetricUnit::Ratio, |p| {
            ratio_of(p.disk_used, p.disk_total)
        }),
        ("network", "Download", MetricUnit::BytesPerSecond, |p| {
            p.rx_bps.map(|v| v as f32)
        }),
        ("upload", "Upload", MetricUnit::BytesPerSecond, |p| {
            p.tx_bps.map(|v| v as f32)
        }),
        ("load", "Load", MetricUnit::Load, |p| p.load1),
    ];
    specs
        .into_iter()
        .filter_map(|(id, label, unit, pick)| {
            let values: Vec<(i64, Option<f32>)> = points.iter().map(|p| (p.t, pick(p))).collect();
            values
                .iter()
                .any(|(_, v)| v.is_some())
                .then_some(MetricSeries {
                    id,
                    label,
                    unit,
                    points: values,
                })
        })
        .collect()
}

/// Axis/readout label for a chart value.
pub fn format_metric(unit: MetricUnit, value: f32) -> String {
    match unit {
        MetricUnit::Ratio => format_percent(value),
        MetricUnit::BytesPerSecond => format_bps(value.max(0.0) as u64),
        MetricUnit::Load => format!("{value:.2}"),
    }
}

pub fn parse_range(range: &str) -> Option<HostRange> {
    HostRange::ALL.into_iter().find(|r| r.label() == range)
}

/// Follows one machine's vitals while its page is up: the platform polls
/// every couple of seconds and asks for history when the range changes.
pub struct MachineMonitor {
    client: Client,
    device_id: String,
    feed: Mutex<HostFeed>,
}

impl MachineMonitor {
    pub fn new(client: Client, device_id: impl Into<String>) -> Self {
        Self {
            client,
            device_id: device_id.into(),
            feed: Mutex::new(HostFeed::default()),
        }
    }

    pub fn feed(&self) -> HostFeed {
        lock(&self.feed).clone()
    }

    /// The first project on the machine, so the reading includes the disk
    /// its work lives on.
    fn workspace_path(&self) -> Option<String> {
        let workspace = self.client.workspace();
        let mut on_device: Vec<&ProjectView> = workspace
            .projects
            .iter()
            .filter(|p| p.device_id == self.device_id)
            .collect();
        on_device.sort_by_key(|p| p.created_at_ms);
        on_device.first().map(|p| p.path.clone())
    }

    /// One `GetHostMetrics`. History for the current range is fetched first
    /// when the chart has none.
    pub async fn poll(&self) {
        let needs_history = {
            let feed = lock(&self.feed);
            feed.points.is_empty() && feed.status != FeedStatus::Unsupported
        };
        if needs_history {
            self.load_history().await;
        }
        let params = match self.workspace_path() {
            Some(path) => json!({ "workspacePath": path }),
            None => json!({}),
        };
        let reply = self
            .client
            .host_call(&self.device_id, methods::GET_HOST_METRICS, params)
            .await
            .and_then(|v| {
                serde_json::from_value::<HostMetrics>(v)
                    .map_err(|e| ClientError::HostError(e.to_string()))
            });
        let mut feed = lock(&self.feed);
        match reply {
            Ok(metrics) => feed.apply_sample(metrics),
            Err(error) => feed.apply_error(&error),
        }
    }

    /// Change the chart's window and fetch its history.
    pub async fn set_range(&self, range: HostRange) {
        lock(&self.feed).set_range(range);
        self.load_history().await;
    }

    async fn load_history(&self) {
        let range = lock(&self.feed).range;
        let reply = self
            .client
            .host_call(
                &self.device_id,
                methods::GET_HOST_METRICS_HISTORY,
                json!({ "range": range.label() }),
            )
            .await
            .and_then(|v| {
                serde_json::from_value::<HostHistory>(v)
                    .map_err(|e| ClientError::HostError(e.to_string()))
            });
        let mut feed = lock(&self.feed);
        match reply {
            Ok(history) => feed.seed(range, history),
            Err(error) => feed.apply_error(&error),
        }
    }
}

#[cfg(test)]
mod tests {
    use zeron_proto::host_metrics::{ByteGauge, CpuSample, LoadSample, NetworkSample};

    use super::*;
    use crate::workspace::ProjectRef;

    fn device(id: &str, name: &str, platform: &str, online: bool) -> DeviceView {
        DeviceView {
            id: id.into(),
            name: name.into(),
            platform: platform.into(),
            online,
            last_seen_ms: Some(1_000_000),
            version: Some("0.2.94".into()),
            capabilities: Vec::new(),
            is_execution_host: !matches!(platform, "ios" | "android" | "ipados"),
            is_self: platform == "ios",
            session_count: 0,
        }
    }

    fn session(
        id: &str,
        device: &str,
        project: Option<&str>,
        indicator: ChatIndicator,
        at: i64,
    ) -> Arc<SessionRow> {
        Arc::new(SessionRow {
            id: id.into(),
            revision: 0,
            title: id.into(),
            has_title: true,
            preview: None,
            activity: None,
            project: project.map(|p| ProjectRef {
                id: p.into(),
                name: p.into(),
                color_index: 0,
            }),
            device_id: device.into(),
            device_name: None,
            device_online: true,
            is_cloud: false,
            harness: None,
            harness_label: None,
            model: None,
            model_label: None,
            reasoning: None,
            branch: None,
            cwd: None,
            indicator,
            host_indicator: indicator,
            working_since_ms: None,
            last_activity_ms: at,
            time_label: String::new(),
            created_at_ms: 0,
            unseen: false,
            archived: false,
            pinned: false,
            section_id: None,
            pull_request: None,
            send_state: None,
            parent_chat_id: None,
            delegated: false,
            waiting_on: Vec::new(),
            waiting_since_ms: None,
            child_asks: false,
            room_gen: 2,
            sleep_until_ms: None,
            waits_on_process: false,
            woke_at_ms: None,
            provider: None,
            cursor_url: None,
        })
    }

    fn project(id: &str, device: &str, path: &str) -> ProjectView {
        ProjectView {
            id: id.into(),
            name: id.into(),
            path: path.into(),
            color_index: 0,
            device_id: device.into(),
            device_name: None,
            device_online: true,
            git_detected: true,
            is_cloud: false,
            github_repo: None,
            created_at_ms: 0,
            provider: None,
            cursor_url: None,
            group_key: id.into(),
            group_name: id.into(),
            indicator: ChatIndicator::Idle,
            unseen_count: 0,
            sessions: Vec::new(),
        }
    }

    #[test]
    fn the_list_is_machines_only_online_first_then_by_name() {
        let rows = machine_rows(&[
            device("p", "Phone", "ios", true),
            device("w", "web", "web", true),
            device("z", "zeta", "linux", false),
            device("b", "Beta", "macos", true),
            device("a", "alpha", "windows", true),
        ]);
        assert_eq!(
            rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["a", "b", "z"]
        );
        assert_eq!(
            rows.iter().map(|r| r.symbol).collect::<Vec<_>>(),
            ["pc", "laptopcomputer", "server.rack"]
        );
    }

    #[test]
    fn a_page_lists_the_machines_projects_and_live_sessions() {
        let mac = device("mac", "Studio", "macos", true);
        let sessions = [
            session("idle", "mac", Some("zeron"), ChatIndicator::Idle, 5),
            session("work-old", "mac", Some("zeron"), ChatIndicator::Working, 1),
            session("work-new", "mac", None, ChatIndicator::Working, 9),
            session("ask", "mac", Some("site"), ChatIndicator::AwaitingInput, 2),
            session(
                "elsewhere",
                "other",
                Some("zeron"),
                ChatIndicator::Working,
                7,
            ),
        ];
        let mut archived = (*session("gone", "mac", None, ChatIndicator::Working, 8)).clone();
        archived.archived = true;
        let mut child = (*session("child", "mac", None, ChatIndicator::Working, 8)).clone();
        child.parent_chat_id = Some("work-new".into());
        let all: Vec<Arc<SessionRow>> = sessions
            .iter()
            .cloned()
            .chain([Arc::new(archived), Arc::new(child)])
            .collect();
        let projects = [
            project("zeron", "mac", "/Users/me/code/zeron/"),
            project("site", "mac", "/srv/site"),
            project("remote", "other", "/x"),
        ];
        let page = MachinePage::build(&mac, &projects, &all, 0);
        assert_eq!(page.meta, "macOS · Online");
        assert!(page.can_show_screen);
        assert_eq!(
            page.active
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            ["ask", "work-new", "work-old"],
            "needs input first, then the freshest"
        );
        assert_eq!(
            page.counts.label().as_deref(),
            Some("2 working · 1 needs input · 1 idle")
        );
        assert_eq!(
            page.projects,
            [
                MachineProject {
                    id: "site".into(),
                    name: "site".into(),
                    detail: "srv/site · Git · 1 session".into(),
                    attention: Some(ChatIndicator::AwaitingInput),
                },
                MachineProject {
                    id: "zeron".into(),
                    name: "zeron".into(),
                    detail: "code/zeron · Git · 2 sessions".into(),
                    attention: Some(ChatIndicator::Working),
                },
            ]
        );
    }

    #[test]
    fn an_offline_machine_says_when_it_was_last_seen() {
        let linux = device("box", "Box", "linux", false);
        let page = MachinePage::build(&linux, &[], std::iter::empty(), 1_000_000 + 4 * 3_600_000);
        assert_eq!(page.meta, "Linux · Last seen 4h ago");
        assert!(!page.can_show_screen);
        assert_eq!(page.counts.label(), None);
    }

    fn sample(t: i64, cpu: f32) -> HostMetrics {
        HostMetrics {
            sampled_at_ms: t,
            cpu_count: Some(8),
            cpu: Some(CpuSample {
                usage: cpu,
                user: cpu,
                system: 0.0,
            }),
            memory: Some(ByteGauge {
                used_bytes: 8 << 30,
                total_bytes: 32 << 30,
            }),
            disk: Some(ByteGauge {
                used_bytes: 400 << 30,
                total_bytes: 1000 << 30,
            }),
            workspace_disk: Some(ByteGauge {
                used_bytes: 1,
                total_bytes: 1000 << 30,
            }),
            network: Some(NetworkSample {
                rx_bps: 2048,
                tx_bps: 0,
            }),
            load: Some(LoadSample {
                one: 2.0,
                five: 1.5,
                fifteen: 1.0,
            }),
            uptime_secs: Some(90_000),
            ..HostMetrics::default()
        }
    }

    #[test]
    fn tiles_cover_the_probes_that_answered() {
        let tiles = vitals(&sample(1_000, 0.25));
        let ids: Vec<&str> = tiles.iter().map(|t| t.id).collect();
        assert_eq!(
            ids,
            ["cpu", "memory", "disk", "network", "load", "uptime"],
            "same-volume project disk is skipped"
        );
        assert_eq!(tiles[0].value, "25%");
        assert_eq!(tiles[0].detail.as_deref(), Some("8 cores"));
        assert_eq!(tiles[1].detail.as_deref(), Some("8.0 GB of 32.0 GB"));
        assert_eq!(tiles[3].value, "↓ 2.0 KB/s");
        assert_eq!(tiles[4].ratio, Some(0.25));
        assert_eq!(tiles[5].value, "1d 1h");
        assert!(
            vitals(&HostMetrics::default()).is_empty(),
            "a bare reading invents nothing"
        );
    }

    #[test]
    fn the_feed_seeds_history_then_appends_polls_a_step_apart() {
        let mut feed = HostFeed::default();
        let point = |t: i64| HostPoint {
            t,
            cpu: Some(0.5),
            ..HostPoint::default()
        };
        feed.apply_sample(sample(100_000, 0.1));
        feed.seed(
            HostRange::FiveMinutes,
            HostHistory {
                step_ms: 5_000,
                points: vec![point(90_000), point(95_000)],
            },
        );
        assert_eq!(
            feed.points.iter().map(|p| p.t).collect::<Vec<_>>(),
            [90_000, 95_000, 100_000],
            "a poll newer than the history survives"
        );
        feed.apply_sample(sample(102_000, 0.2));
        assert_eq!(feed.points.len(), 3, "under a step apart: no new point");
        feed.apply_sample(sample(105_000, 0.3));
        assert_eq!(feed.points.len(), 4);
        assert_eq!(feed.latest.as_ref().unwrap().sampled_at_ms, 105_000);
        // Points older than the window fall off.
        feed.apply_sample(sample(105_000 + 5 * 60_000, 0.3));
        assert!(feed.points.iter().all(|p| p.t >= 105_000));
        // A range change drops the old window; stale history is ignored.
        feed.set_range(HostRange::Day);
        assert!(feed.points.is_empty());
        assert_eq!(feed.step_ms, 60_000);
        feed.seed(
            HostRange::Hour,
            HostHistory {
                step_ms: 5_000,
                points: vec![point(1)],
            },
        );
        assert!(feed.points.is_empty());
    }

    #[test]
    fn errors_classify_only_before_the_first_reading() {
        let mut feed = HostFeed::default();
        feed.apply_error(&ClientError::Unsupported("GetHostMetrics".into()));
        assert_eq!(feed.status, FeedStatus::Unsupported);
        feed.apply_error(&ClientError::HostUnavailable("offline".into()));
        assert_eq!(feed.status, FeedStatus::Unreachable);
        feed.apply_error(&ClientError::HostError(
            "unknown method: GetHostMetrics".into(),
        ));
        assert_eq!(feed.status, FeedStatus::Unsupported);
        feed.apply_sample(sample(1, 0.1));
        feed.apply_error(&ClientError::HostUnavailable("blip".into()));
        assert_eq!(feed.status, FeedStatus::Live);
        assert_eq!(FeedStatus::Live.note(), None);
    }

    #[test]
    fn series_keep_gaps_and_skip_metrics_nobody_reported() {
        let points = [
            HostPoint {
                t: 1,
                cpu: Some(0.5),
                mem_used: Some(1),
                mem_total: Some(4),
                ..HostPoint::default()
            },
            HostPoint {
                t: 2,
                cpu: None,
                mem_used: Some(2),
                mem_total: Some(4),
                ..HostPoint::default()
            },
        ];
        let all = series(&points);
        assert_eq!(
            all.iter().map(|s| s.id).collect::<Vec<_>>(),
            ["cpu", "memory"]
        );
        assert_eq!(all[0].points, [(1, Some(0.5)), (2, None)]);
        assert_eq!(all[1].points, [(1, Some(0.25)), (2, Some(0.5))]);
        assert_eq!(format_metric(MetricUnit::Ratio, 0.5), "50%");
        assert_eq!(
            format_metric(MetricUnit::BytesPerSecond, 1024.0),
            "1.0 KB/s"
        );
        assert_eq!(parse_range("24h"), Some(HostRange::Day));
        assert_eq!(parse_range("2d"), None);
    }

    #[test]
    fn the_demo_lists_its_machines_and_its_monitor_answers_unsupported() {
        let dir = std::env::temp_dir().join(format!("zeron-machines-{}", std::process::id()));
        let mut config = crate::ClientConfig::new("https://edge.invalid", &dir);
        config.device_id = "ios-machines".into();
        let client = Client::new(
            config,
            crate::Credentials::Demo(crate::DemoOptions::default()),
            Arc::new(crate::events::NullListener),
        )
        .unwrap();
        let rows = client.machines();
        assert!(!rows.is_empty());
        assert!(
            rows.iter().all(|r| r.id != "ios-machines"),
            "the phone isn't a machine"
        );
        let page = client
            .machine_page(&rows[0].id)
            .expect("a listed machine has a page");
        assert_eq!(page.name, rows[0].name);
        assert!(client.machine_page("ios-machines").is_none());
        let monitor = MachineMonitor::new(client.clone(), rows[0].id.clone());
        crate::runtime::shared().block_on(monitor.poll());
        assert_eq!(monitor.feed().status, FeedStatus::Unsupported);
        client.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }
}
