//! Real host probes for `GetHostMetrics` and the in-memory history behind
//! `GetHostMetricsHistory`.
//!
//! macOS: `host_statistics` / `host_statistics64`, sysctl, `getloadavg`,
//! `statvfs`, `NET_RT_IFLIST2`. Linux: `/proc`. Windows: identity only — no
//! invented CPU/RAM/disk. Rate fields stay `None` until a second sample
//! advances the counters.
//!
//! One [`HostWatch`] per process (the numbers are machine state, not engine
//! state) samples every [`FINE_INTERVAL`] into a fine ring (1h at 5s) and folds
//! each minute into a coarse ring (24h at 1min). Watch ticks skip the
//! process-count and workspace-disk probes. Nothing is written to disk; the
//! history resets when the process restarts.
//!
//! Both RPCs are relay-forwardable and deliberately not behind the screen
//! opt-in: they are read-only, low-sensitivity gauges.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Deserialize;
use zeron_proto::host_metrics::{
    ByteGauge, CpuTicks, HostHistory, HostHistoryParams, HostMetrics, HostPoint, HostRange,
    LoadSample, MetricRing, NetCounters, cpu_from_ticks, methods, network_bps,
};
use zeron_rpc::{RpcError, RpcReply, parse_params};

/// Watch cadence and fine-ring step.
pub const FINE_INTERVAL: Duration = Duration::from_secs(5);
/// 720 × 5s = one hour of fine points.
pub const FINE_CAP: usize = 720;
/// Coarse-ring step: each point is the mean of one wall-clock minute.
pub const COARSE_STEP_MS: i64 = 60_000;
/// 1440 × 1min = 24 hours of coarse points.
pub const COARSE_CAP: usize = 1440;
/// Fine points in the `5m` range.
const FIVE_MINUTE_POINTS: usize = 60;

#[derive(Debug, Default)]
pub struct HostSampler {
    last_cpu: Option<CpuTicks>,
    last_net: Option<(NetCounters, Instant)>,
}

impl HostSampler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sample(&mut self, workspace_path: Option<&str>) -> HostMetrics {
        self.sample_ex(workspace_path, SampleCost::Full)
    }

    /// Watch tick: CPU/mem/root-disk/net/load/uptime only. No `proc_listpids`
    /// / `/proc` walk, no extra workspace `statvfs`.
    pub fn sample_watch(&mut self) -> HostMetrics {
        self.sample_ex(None, SampleCost::Watch)
    }

    fn sample_ex(&mut self, workspace_path: Option<&str>, cost: SampleCost) -> HostMetrics {
        let now = Instant::now();
        let cpu_ticks = read_cpu_ticks();
        let cpu = match (self.last_cpu, cpu_ticks) {
            (Some(prev), Some(next)) => cpu_from_ticks(prev, next),
            _ => None,
        };
        if let Some(ticks) = cpu_ticks {
            self.last_cpu = Some(ticks);
        }

        let net_now = read_net_counters();
        let network = match (self.last_net, net_now) {
            (Some((prev, at)), Some(next)) => {
                network_bps(prev, next, now.duration_since(at).as_secs_f64())
            }
            _ => None,
        };
        if let Some(counters) = net_now {
            self.last_net = Some((counters, now));
        }

        let disk = read_disk("/");
        let workspace_disk = match cost {
            SampleCost::Watch => None,
            SampleCost::Full => workspace_path
                .filter(|p| !p.is_empty())
                .and_then(read_disk)
                .filter(|ws| disk.is_none_or(|root| !root.same_volume(*ws))),
        };

        HostMetrics {
            sampled_at_ms: crate::now_ms(),
            hostname: read_hostname(),
            os: Some(std::env::consts::OS.to_string()),
            arch: Some(std::env::consts::ARCH.to_string()),
            app_version: Some(env!("CARGO_PKG_VERSION").to_string()),
            cpu_count: std::thread::available_parallelism()
                .ok()
                .map(|n| n.get() as u32),
            cpu,
            memory: read_memory(),
            disk,
            workspace_disk,
            network,
            load: read_load(),
            uptime_secs: read_uptime_secs(),
            process_count: match cost {
                SampleCost::Watch => None,
                SampleCost::Full => read_process_count(),
            },
        }
    }
}

#[derive(Clone, Copy)]
enum SampleCost {
    Full,
    Watch,
}

/// Fine (5s × 1h) and coarse (1min × 24h) history. A minute's fine points are
/// averaged into one coarse point once a point from a later minute arrives.
#[derive(Debug)]
pub struct HostRings {
    fine: MetricRing<HostPoint>,
    coarse: MetricRing<HostPoint>,
    bucket: Vec<HostPoint>,
    bucket_start: Option<i64>,
}

impl Default for HostRings {
    fn default() -> Self {
        Self {
            fine: MetricRing::new(FINE_CAP),
            coarse: MetricRing::new(COARSE_CAP),
            bucket: Vec::new(),
            bucket_start: None,
        }
    }
}

impl HostRings {
    pub fn push(&mut self, point: HostPoint) {
        let minute = point.t.div_euclid(COARSE_STEP_MS) * COARSE_STEP_MS;
        if self.bucket_start.is_some_and(|start| start != minute) {
            self.flush_bucket();
        }
        self.bucket_start = Some(minute);
        self.bucket.push(point);
        self.fine.push(point);
    }

    fn flush_bucket(&mut self) {
        if let Some(start) = self.bucket_start.take()
            && let Some(mean) = HostPoint::mean(start, &self.bucket)
        {
            self.coarse.push(mean);
        }
        self.bucket.clear();
    }

    /// Points for `range`, oldest→newest. `24h` ends with the still-open
    /// minute so the newest coarse point is never a minute behind.
    pub fn history(&self, range: HostRange) -> HostHistory {
        let fine_step = FINE_INTERVAL.as_millis() as i64;
        match range {
            HostRange::FiveMinutes => {
                let skip = self.fine.len().saturating_sub(FIVE_MINUTE_POINTS);
                HostHistory {
                    step_ms: fine_step,
                    points: self.fine.iter().skip(skip).copied().collect(),
                }
            }
            HostRange::Hour => HostHistory {
                step_ms: fine_step,
                points: self.fine.iter().copied().collect(),
            },
            HostRange::Day => {
                let mut points: Vec<HostPoint> = self.coarse.iter().copied().collect();
                if let Some(start) = self.bucket_start
                    && let Some(open) = HostPoint::mean(start, &self.bucket)
                {
                    points.push(open);
                }
                let skip = points.len().saturating_sub(COARSE_CAP);
                points.drain(..skip);
                HostHistory {
                    step_ms: COARSE_STEP_MS,
                    points,
                }
            }
        }
    }
}

/// Process-lifetime host sampler and history rings.
pub struct HostWatch {
    sampler: Mutex<HostSampler>,
    rings: Mutex<HostRings>,
    stop: AtomicBool,
}

impl HostWatch {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            sampler: Mutex::new(HostSampler::new()),
            rings: Mutex::new(HostRings::default()),
            stop: AtomicBool::new(false),
        })
    }

    /// Spawn `zeron-host-metrics`. First sample after [`FINE_INTERVAL`] so a
    /// fresh GetHostMetrics still sees first-sample `None` rates.
    fn spawn() -> Arc<Self> {
        let watch = Self::new();
        let weak = Arc::downgrade(&watch);
        if let Err(err) = std::thread::Builder::new()
            .name("zeron-host-metrics".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(FINE_INTERVAL);
                    let Some(watch) = weak.upgrade() else {
                        break;
                    };
                    if watch.stop.load(Ordering::Relaxed) {
                        break;
                    }
                    watch.tick();
                }
            })
        {
            tracing::warn!(error = %err, "host metrics watch not started");
        }
        watch
    }

    pub fn tick(&self) {
        let sample = {
            let mut sampler = self.sampler.lock().unwrap_or_else(|e| e.into_inner());
            sampler.sample_watch()
        };
        self.record(HostPoint::from_metrics(&sample));
    }

    pub fn record(&self, point: HostPoint) {
        let mut rings = self.rings.lock().unwrap_or_else(|e| e.into_inner());
        rings.push(point);
    }

    /// On-demand full snapshot. Carries no history: viewers seed their charts
    /// once from [`Self::history`] and then append their own polls.
    pub fn report(&self, workspace_path: Option<&str>) -> HostMetrics {
        let mut sampler = self.sampler.lock().unwrap_or_else(|e| e.into_inner());
        sampler.sample(workspace_path)
    }

    pub fn history(&self, range: HostRange) -> HostHistory {
        let rings = self.rings.lock().unwrap_or_else(|e| e.into_inner());
        rings.history(range)
    }
}

impl Drop for HostWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

static WATCH: OnceLock<Arc<HostWatch>> = OnceLock::new();

/// The process's watch, started on first use. Engine assembly calls this so
/// history accrues before the first viewer asks.
pub fn start() -> Arc<HostWatch> {
    WATCH.get_or_init(HostWatch::spawn).clone()
}

pub fn handles(method: &str) -> bool {
    matches!(
        method,
        methods::GET_HOST_METRICS | methods::GET_HOST_METRICS_HISTORY
    )
}

pub fn forwardable(method: &str) -> bool {
    handles(method)
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct MetricsParams {
    workspace_path: Option<String>,
}

pub async fn handle_rpc(method: &str, params: serde_json::Value) -> Result<RpcReply, RpcError> {
    let watch = start();
    match method {
        methods::GET_HOST_METRICS => {
            let p: MetricsParams = if params.is_null() {
                MetricsParams::default()
            } else {
                parse_params(params)?
            };
            let snap =
                tokio::task::spawn_blocking(move || watch.report(p.workspace_path.as_deref()))
                    .await
                    .map_err(|e| RpcError::Failed(format!("host metrics sample: {e}")))?;
            RpcReply::value(&snap)
        }
        methods::GET_HOST_METRICS_HISTORY => {
            let p: HostHistoryParams = parse_params(params)?;
            RpcReply::value(&watch.history(p.range))
        }
        other => Err(RpcError::UnknownMethod(other.to_owned())),
    }
}

#[cfg(any(test, target_os = "linux"))]
pub(crate) fn parse_proc_stat_cpu(text: &str) -> Option<CpuTicks> {
    let line = text.lines().find(|l| l.starts_with("cpu "))?;
    let mut parts = line.split_whitespace().skip(1);
    let user = parts.next()?.parse().ok()?;
    let nice = parts.next()?.parse().ok()?;
    let system = parts.next()?.parse().ok()?;
    let idle = parts.next()?.parse().ok()?;
    // iowait (ignore for idle — matches typical %CPU, not steal-idle)
    let _iowait = parts.next();
    let irq: u64 = parts.next().unwrap_or("0").parse().ok()?;
    let softirq: u64 = parts.next().unwrap_or("0").parse().unwrap_or(0);
    Some(CpuTicks {
        user,
        nice,
        system,
        idle,
        irq: irq.saturating_add(softirq),
    })
}

#[cfg(any(test, target_os = "linux"))]
pub(crate) fn parse_proc_meminfo(text: &str) -> Option<ByteGauge> {
    let mut total = None;
    let mut available = None;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let key = parts.next()?;
        let value: u64 = parts.next()?.parse().ok()?;
        // kB
        match key {
            "MemTotal:" => total = Some(value.saturating_mul(1024)),
            "MemAvailable:" => available = Some(value.saturating_mul(1024)),
            _ => {}
        }
    }
    let total_bytes = total?;
    let avail = available?;
    Some(ByteGauge {
        used_bytes: total_bytes.saturating_sub(avail),
        total_bytes,
    })
}

#[cfg(any(test, target_os = "linux"))]
pub(crate) fn parse_proc_net_dev(text: &str) -> Option<NetCounters> {
    let mut rx = 0u64;
    let mut tx = 0u64;
    let mut any = false;
    for line in text.lines().skip(2) {
        let (name, rest) = line.split_once(':')?;
        let name = name.trim();
        if name.is_empty() || name == "lo" || name.starts_with("lo.") {
            continue;
        }
        let mut cols = rest.split_whitespace();
        let Some(ibytes) = cols.next().and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };
        // fields: rx_bytes packets errs drop fifo frame compressed multicast tx_bytes …
        for _ in 0..7 {
            cols.next();
        }
        let Some(obytes) = cols.next().and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };
        rx = rx.saturating_add(ibytes);
        tx = tx.saturating_add(obytes);
        any = true;
    }
    any.then_some(NetCounters { rx, tx })
}

#[cfg(any(test, target_os = "linux"))]
pub(crate) fn parse_proc_uptime(text: &str) -> Option<u64> {
    let first = text.split_whitespace().next()?;
    let secs: f64 = first.parse().ok()?;
    Some(secs.floor() as u64)
}

#[cfg(test)]
pub(crate) fn parse_proc_loadavg(text: &str) -> Option<LoadSample> {
    let mut parts = text.split_whitespace();
    Some(LoadSample {
        one: parts.next()?.parse().ok()?,
        five: parts.next()?.parse().ok()?,
        fifteen: parts.next()?.parse().ok()?,
    })
}

#[cfg(any(test, target_os = "linux"))]
pub(crate) fn count_numeric_dirs<'a>(names: impl IntoIterator<Item = &'a str>) -> u32 {
    names
        .into_iter()
        .filter(|name| !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit()))
        .count() as u32
}

fn read_hostname() -> Option<String> {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut _, buf.len()) };
        if rc != 0 {
            return None;
        }
        let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let name = String::from_utf8_lossy(&buf[..len]).trim().to_string();
        (!name.is_empty()).then_some(name)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

fn read_cpu_ticks() -> Option<CpuTicks> {
    #[cfg(target_os = "macos")]
    {
        macos_cpu_ticks()
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/stat")
            .ok()
            .as_deref()
            .and_then(parse_proc_stat_cpu)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

fn read_memory() -> Option<ByteGauge> {
    #[cfg(target_os = "macos")]
    {
        macos_memory()
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/meminfo")
            .ok()
            .as_deref()
            .and_then(parse_proc_meminfo)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

fn read_disk(path: &str) -> Option<ByteGauge> {
    #[cfg(unix)]
    {
        unix_disk(path)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

fn read_net_counters() -> Option<NetCounters> {
    #[cfg(target_os = "macos")]
    {
        macos_net_counters()
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/net/dev")
            .ok()
            .as_deref()
            .and_then(parse_proc_net_dev)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

fn read_load() -> Option<LoadSample> {
    #[cfg(unix)]
    {
        let mut loads = [0f64; 3];
        let n = unsafe { libc::getloadavg(loads.as_mut_ptr(), 3) };
        (n == 3).then_some(LoadSample {
            one: loads[0] as f32,
            five: loads[1] as f32,
            fifteen: loads[2] as f32,
        })
    }
    #[cfg(not(unix))]
    {
        None
    }
}

fn read_uptime_secs() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        macos_uptime_secs()
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/uptime")
            .ok()
            .as_deref()
            .and_then(parse_proc_uptime)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

fn read_process_count() -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        macos_process_count()
    }
    #[cfg(target_os = "linux")]
    {
        let rd = std::fs::read_dir("/proc").ok()?;
        let names: Vec<String> = rd
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        let n = count_numeric_dirs(names.iter().map(String::as_str));
        (n > 0).then_some(n)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

#[cfg(unix)]
fn unix_disk(path: &str) -> Option<ByteGauge> {
    let c_path = std::ffi::CString::new(path).ok()?;
    let mut vfs = unsafe { std::mem::zeroed::<libc::statvfs>() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut vfs) };
    if rc != 0 {
        return None;
    }
    let frsize = vfs.f_frsize as u64;
    let total_bytes = (vfs.f_blocks as u64).saturating_mul(frsize);
    let free_bytes = (vfs.f_bfree as u64).saturating_mul(frsize);
    if total_bytes == 0 {
        return None;
    }
    Some(ByteGauge {
        used_bytes: total_bytes.saturating_sub(free_bytes),
        total_bytes,
    })
}

#[cfg(target_os = "macos")]
#[allow(deprecated)]
fn macos_cpu_ticks() -> Option<CpuTicks> {
    unsafe {
        let mut info: libc::host_cpu_load_info_data_t = std::mem::zeroed();
        let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
        let kr = libc::host_statistics(
            libc::mach_host_self(),
            libc::HOST_CPU_LOAD_INFO,
            &mut info as *mut _ as *mut libc::integer_t,
            &mut count,
        );
        if kr != libc::KERN_SUCCESS {
            return None;
        }
        Some(CpuTicks {
            user: info.cpu_ticks[libc::CPU_STATE_USER as usize] as u64,
            system: info.cpu_ticks[libc::CPU_STATE_SYSTEM as usize] as u64,
            idle: info.cpu_ticks[libc::CPU_STATE_IDLE as usize] as u64,
            nice: info.cpu_ticks[libc::CPU_STATE_NICE as usize] as u64,
            irq: 0,
        })
    }
}

#[cfg(target_os = "macos")]
#[allow(deprecated)]
fn macos_memory() -> Option<ByteGauge> {
    let total_bytes = sysctl_u64(&[libc::CTL_HW, libc::HW_MEMSIZE])?;
    let page_size = sysctl_u64(&[libc::CTL_HW, libc::HW_PAGESIZE])?;
    unsafe {
        let mut vm: libc::vm_statistics64 = std::mem::zeroed();
        let mut count = libc::HOST_VM_INFO64_COUNT;
        let kr = libc::host_statistics64(
            libc::mach_host_self(),
            libc::HOST_VM_INFO64,
            &mut vm as *mut _ as *mut libc::integer_t,
            &mut count,
        );
        if kr != libc::KERN_SUCCESS {
            return None;
        }
        // Activity Monitor "used": active + wired + compressed.
        let used_pages = (vm.active_count as u64)
            .saturating_add(vm.wire_count as u64)
            .saturating_add(vm.compressor_page_count as u64);
        Some(ByteGauge {
            used_bytes: used_pages.saturating_mul(page_size),
            total_bytes,
        })
    }
}

#[cfg(target_os = "macos")]
fn macos_uptime_secs() -> Option<u64> {
    let mut tv = libc::timeval {
        tv_sec: 0,
        tv_usec: 0,
    };
    let mut size = std::mem::size_of_val(&tv);
    let mut mib = [libc::CTL_KERN, libc::KERN_BOOTTIME];
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            2,
            &mut tv as *mut _ as *mut _,
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || tv.tv_sec <= 0 {
        return None;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(now.saturating_sub(tv.tv_sec as u64))
}

#[cfg(target_os = "macos")]
fn macos_process_count() -> Option<u32> {
    // libproc: PROC_ALL_PIDS = 1. Size hint is bytes of pid_t slots.
    const PROC_ALL_PIDS: u32 = 1;
    let bytes = unsafe { libc::proc_listpids(PROC_ALL_PIDS, 0, std::ptr::null_mut(), 0) };
    if bytes <= 0 {
        return None;
    }
    let n = (bytes as usize) / std::mem::size_of::<libc::pid_t>();
    (n > 0).then_some(n as u32)
}

#[cfg(target_os = "macos")]
fn macos_net_counters() -> Option<NetCounters> {
    unsafe {
        let mut mib = [libc::CTL_NET, libc::PF_ROUTE, 0, 0, libc::NET_RT_IFLIST2, 0];
        let mut len = 0usize;
        if libc::sysctl(
            mib.as_mut_ptr(),
            6,
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null_mut(),
            0,
        ) != 0
            || len == 0
        {
            return None;
        }
        let mut buf = vec![0u8; len];
        if libc::sysctl(
            mib.as_mut_ptr(),
            6,
            buf.as_mut_ptr() as *mut _,
            &mut len,
            std::ptr::null_mut(),
            0,
        ) != 0
        {
            return None;
        }
        let mut rx = 0u64;
        let mut tx = 0u64;
        let mut any = false;
        let mut offset = 0usize;
        while offset + std::mem::size_of::<libc::if_msghdr>() <= len {
            let hdr: libc::if_msghdr =
                std::ptr::read_unaligned(buf.as_ptr().add(offset) as *const libc::if_msghdr);
            let msglen = hdr.ifm_msglen as usize;
            if msglen == 0 {
                break;
            }
            if hdr.ifm_type as i32 == libc::RTM_IFINFO2
                && offset + std::mem::size_of::<libc::if_msghdr2>() <= len
            {
                let msg: libc::if_msghdr2 =
                    std::ptr::read_unaligned(buf.as_ptr().add(offset) as *const libc::if_msghdr2);
                if msg.ifm_flags & libc::IFF_LOOPBACK == 0 {
                    // if_data64 is packed(4); read the u64 counters unaligned.
                    let ibytes = std::ptr::addr_of!(msg.ifm_data.ifi_ibytes).read_unaligned();
                    let obytes = std::ptr::addr_of!(msg.ifm_data.ifi_obytes).read_unaligned();
                    rx = rx.saturating_add(ibytes);
                    tx = tx.saturating_add(obytes);
                    any = true;
                }
            }
            offset = offset.saturating_add(msglen);
        }
        any.then_some(NetCounters { rx, tx })
    }
}

#[cfg(target_os = "macos")]
fn sysctl_u64(mib: &[i32]) -> Option<u64> {
    let mut value = 0u64;
    let mut size = std::mem::size_of::<u64>();
    let mut mib = mib.to_vec();
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
            &mut value as *mut _ as *mut _,
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0 && value > 0).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_linux_stat_cpu() {
        let text = "\
cpu  100 10 50 840 0 4 6 0 0 0
cpu0 50 5 25 420 0 2 3 0 0 0
intr 12
";
        let ticks = parse_proc_stat_cpu(text).expect("cpu line");
        assert_eq!(
            ticks,
            CpuTicks {
                user: 100,
                nice: 10,
                system: 50,
                idle: 840,
                irq: 10,
            }
        );
        assert!(parse_proc_stat_cpu("intr 1\n").is_none());
    }

    #[test]
    fn parse_linux_meminfo() {
        let text = "\
MemTotal:       16384000 kB
MemFree:         2048000 kB
MemAvailable:    8192000 kB
Buffers:          102400 kB
";
        let mem = parse_proc_meminfo(text).expect("mem");
        assert_eq!(mem.total_bytes, 16_384_000 * 1024);
        assert_eq!(mem.used_bytes, 8_192_000 * 1024);
        assert!(parse_proc_meminfo("Nope: 1\n").is_none());
    }

    #[test]
    fn parse_linux_net_skips_loopback() {
        let text = "\
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 999999      10    0    0    0     0          0         0   999999      10    0    0    0     0       0          0
  eth0: 2000       2    0    0    0     0          0         0     400       1    0    0    0     0       0          0
  wlan0: 1000       1    0    0    0     0          0         0     200       1    0    0    0     0       0          0
";
        let net = parse_proc_net_dev(text).expect("ifaces");
        assert_eq!(net.rx, 3000);
        assert_eq!(net.tx, 600);
    }

    #[test]
    fn parse_uptime_and_load() {
        assert_eq!(parse_proc_uptime("12345.67 88888.00\n"), Some(12345));
        let load = parse_proc_loadavg("0.42 1.25 2.00 2/412 88\n").expect("load");
        assert!((load.one - 0.42).abs() < 1e-5);
        assert!((load.five - 1.25).abs() < 1e-5);
        assert!((load.fifteen - 2.0).abs() < 1e-5);
    }

    #[test]
    fn numeric_proc_dirs_only() {
        assert_eq!(count_numeric_dirs(["1", "2", "cpu", "self", "12a", ""]), 2);
        assert_eq!(count_numeric_dirs(["42"]), 1);
    }

    #[test]
    fn sampler_first_rates_none_then_populated_on_unix() {
        let mut sampler = HostSampler::new();
        let first = sampler.sample(None);
        assert_eq!(first.os.as_deref(), Some(std::env::consts::OS));
        assert_eq!(first.arch.as_deref(), Some(std::env::consts::ARCH));
        assert!(first.app_version.is_some());
        assert!(first.cpu.is_none(), "first sample has no CPU delta");
        assert!(first.network.is_none(), "first sample has no net rate");
        #[cfg(unix)]
        {
            assert!(first.memory.is_some(), "unix memory probe");
            assert!(first.disk.is_some(), "unix root disk probe");
            assert!(first.uptime_secs.is_some(), "unix uptime probe");
            assert!(first.load.is_some(), "unix loadavg");
            // Advance synthetic counters via a second real sample. Sleep just
            // long enough for a tick; if the host is frozen, usage stays None
            // (honest) — we only require identity + gauges.
            std::thread::sleep(std::time::Duration::from_millis(80));
            let second = sampler.sample(None);
            // Second snapshot must still have gauges; CPU may land if ticks moved.
            assert!(second.memory.is_some());
            assert!(second.disk.is_some());
        }
        #[cfg(windows)]
        {
            assert!(first.memory.is_none());
            assert!(first.disk.is_none());
            assert!(first.cpu.is_none());
        }
    }

    #[test]
    fn workspace_disk_omitted_when_same_volume_as_root() {
        let mut sampler = HostSampler::new();
        let snap = sampler.sample(Some("/"));
        #[cfg(unix)]
        {
            assert!(
                snap.workspace_disk.is_none(),
                "root path must not duplicate the Storage panel"
            );
        }
        let _ = snap;
    }

    fn point(t: i64, cpu: f32) -> HostPoint {
        HostPoint {
            t,
            cpu: Some(cpu),
            ..HostPoint::default()
        }
    }

    #[test]
    fn fine_ring_drops_oldest_after_cap() {
        let mut rings = HostRings::default();
        for i in 0..(FINE_CAP + 7) {
            rings.push(point(i as i64 * 5_000, 0.1));
        }
        let hour = rings.history(HostRange::Hour);
        assert_eq!(hour.step_ms, 5_000);
        assert_eq!(hour.points.len(), FINE_CAP);
        assert_eq!(hour.points[0].t, 7 * 5_000, "oldest points dropped");
        let five = rings.history(HostRange::FiveMinutes);
        assert_eq!(five.points.len(), 60);
        assert_eq!(five.points.last(), hour.points.last());
    }

    #[test]
    fn coarse_bucket_is_the_mean_of_its_minute() {
        let mut rings = HostRings::default();
        // Minute 0: 0.1, 0.3 (+ one gap). Minute 1: 0.5. Minute 2 (open): 0.9.
        rings.push(point(0, 0.1));
        rings.push(HostPoint {
            t: 20_000,
            ..HostPoint::default()
        });
        rings.push(point(55_000, 0.3));
        rings.push(point(60_000, 0.5));
        rings.push(point(125_000, 0.9));
        let day = rings.history(HostRange::Day);
        assert_eq!(day.step_ms, COARSE_STEP_MS);
        let ts: Vec<i64> = day.points.iter().map(|p| p.t).collect();
        assert_eq!(ts, vec![0, 60_000, 120_000]);
        assert!((day.points[0].cpu.unwrap() - 0.2).abs() < 1e-5);
        assert!((day.points[1].cpu.unwrap() - 0.5).abs() < 1e-5);
        assert!(
            (day.points[2].cpu.unwrap() - 0.9).abs() < 1e-5,
            "the open minute is included"
        );
        assert_eq!(rings.history(HostRange::Hour).points.len(), 5);
    }

    #[test]
    fn day_range_is_capped() {
        let mut rings = HostRings::default();
        for minute in 0..(COARSE_CAP as i64 + 10) {
            rings.push(point(minute * COARSE_STEP_MS, 0.5));
        }
        let day = rings.history(HostRange::Day);
        assert_eq!(day.points.len(), COARSE_CAP);
        assert_eq!(
            day.points.last().map(|p| p.t),
            Some((COARSE_CAP as i64 + 9) * COARSE_STEP_MS)
        );
    }

    #[test]
    fn empty_rings_answer_empty_history() {
        let rings = HostRings::default();
        for range in HostRange::ALL {
            assert!(rings.history(range).points.is_empty());
        }
    }

    #[test]
    fn watch_ticks_skip_expensive_probes_and_first_rates() {
        let watch = HostWatch::new();
        watch.tick();
        let first = watch.history(HostRange::Hour);
        assert_eq!(first.points.len(), 1);
        assert!(
            first.points[0].cpu.is_none(),
            "first watch sample has no CPU delta"
        );
        assert!(
            first.points[0].rx_bps.is_none(),
            "first watch sample has no net rate"
        );
        std::thread::sleep(std::time::Duration::from_millis(80));
        watch.tick();
        let history = watch.history(HostRange::Hour);
        assert_eq!(history.points.len(), 2);
        #[cfg(unix)]
        {
            assert!(history.points[1].memory().is_some());
            assert!(history.points[1].disk().is_some());
        }
        let mut sampler = HostSampler::new();
        let tick = sampler.sample_watch();
        assert!(
            tick.process_count.is_none(),
            "watch ticks skip process_count"
        );
        assert!(
            tick.workspace_disk.is_none(),
            "watch ticks skip workspace_disk"
        );
    }

    #[test]
    fn forwardable_methods_are_handled() {
        for m in [methods::GET_HOST_METRICS, methods::GET_HOST_METRICS_HISTORY] {
            assert!(handles(m));
            assert!(forwardable(m));
        }
        assert!(!handles("GetScreenCapability"));
    }

    #[tokio::test]
    async fn history_rejects_unknown_range() {
        for params in [serde_json::json!({ "range": "7d" }), serde_json::json!({})] {
            let reply = handle_rpc(methods::GET_HOST_METRICS_HISTORY, params).await;
            assert!(matches!(reply, Err(RpcError::BadParams(_))));
        }
    }
}
