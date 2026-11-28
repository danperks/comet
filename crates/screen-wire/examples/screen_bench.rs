//! Screen-share transport / ABR benchmark: runs the real screen-wire
//! fragmenter, reassembler, feedback and ABR controller over simulated LAN,
//! 5G, rough LTE, constrained cellular and TCP/WSS relay links, under
//! coding, scrolling and video workloads. Deterministic per `--seed`, so
//! before/after runs compare like for like.
//!
//! cargo run --release -p zeron-screen-wire --example screen_bench -- [--json]
//!     [--profile NAME] [--workload NAME] [--seed N] [--duration-secs N]
//!     [--initial-bps N] [--min-bps N] [--max-bps N] [--datagram-len N] [--no-micro]

#[path = "screen_bench/metrics.rs"]
mod metrics;
#[path = "screen_bench/micro.rs"]
mod micro;
#[path = "screen_bench/net.rs"]
mod net;
#[path = "screen_bench/rng.rs"]
mod rng;
#[path = "screen_bench/sim.rs"]
mod sim;
#[path = "screen_bench/workload.rs"]
mod workload;

use std::alloc::{GlobalAlloc, Layout, System};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use zeron_screen_wire::{AbrSettings, MAX_PATH_DATAGRAM_LEN};

use metrics::Summary;
use net::{Profile, SEC};
use workload::Workload;

struct CountingAlloc;

static ALLOCS: AtomicU64 = AtomicU64::new(0);
static ALLOC_BYTES: AtomicU64 = AtomicU64::new(0);

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(new_size as u64, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

pub fn alloc_snapshot() -> (u64, u64) {
    (
        ALLOCS.load(Ordering::Relaxed),
        ALLOC_BYTES.load(Ordering::Relaxed),
    )
}

/// 1080p60 share, as `CaptureConfig::share` and the host's `abr_settings`
/// compute it.
const DEFAULT_INITIAL_BPS: u32 = 1920 * 1080 * 60 / 10;

#[derive(Debug, Clone)]
struct Args {
    json: bool,
    profile: Option<String>,
    workload: Option<Workload>,
    seed: u64,
    duration_secs: u64,
    initial_bps: u32,
    min_bps: Option<u32>,
    max_bps: Option<u32>,
    datagram_len: usize,
    micro: bool,
}

impl Args {
    fn abr(&self) -> AbrSettings {
        let host = AbrSettings::for_nominal(self.initial_bps);
        AbrSettings {
            min_bps: self.min_bps.unwrap_or(host.min_bps),
            max_bps: self.max_bps.unwrap_or(host.max_bps),
        }
    }
}

const USAGE: &str = "usage: screen_bench [--json] [--profile NAME] [--workload coding|scrolling|video] \
[--seed N] [--duration-secs N] [--initial-bps N] [--min-bps N] [--max-bps N] [--datagram-len N] [--no-micro]";

fn parse_args(mut raw: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut args = Args {
        json: false,
        profile: None,
        workload: None,
        seed: 0x5EED,
        duration_secs: 20,
        initial_bps: DEFAULT_INITIAL_BPS,
        min_bps: None,
        max_bps: None,
        datagram_len: MAX_PATH_DATAGRAM_LEN,
        micro: true,
    };
    fn number<T: std::str::FromStr>(flag: &str, value: Option<String>) -> Result<T, String> {
        let value = value.ok_or_else(|| format!("{flag} needs a value"))?;
        let parsed = match value.strip_prefix("0x") {
            Some(hex) => u64::from_str_radix(hex, 16)
                .map_err(|e| e.to_string())
                .map(|n| n.to_string()),
            None => Ok(value.clone()),
        }?;
        parsed
            .parse()
            .map_err(|_| format!("{flag}: invalid number {value:?}"))
    }
    while let Some(flag) = raw.next() {
        match flag.as_str() {
            "--json" => args.json = true,
            "--no-micro" => args.micro = false,
            "--profile" => {
                let name = raw.next().ok_or("--profile needs a value")?;
                if !net::profiles().iter().any(|p| p.name == name) {
                    let names: Vec<_> = net::profiles().iter().map(|p| p.name).collect();
                    return Err(format!(
                        "unknown profile {name:?}; one of {}",
                        names.join(", ")
                    ));
                }
                args.profile = Some(name);
            }
            "--workload" => {
                let name = raw.next().ok_or("--workload needs a value")?;
                args.workload = Some(Workload::parse(&name).ok_or(format!(
                    "unknown workload {name:?}; coding, scrolling or video"
                ))?);
            }
            "--seed" => args.seed = number(&flag, raw.next())?,
            "--duration-secs" => args.duration_secs = number::<u64>(&flag, raw.next())?.max(1),
            "--initial-bps" => args.initial_bps = number(&flag, raw.next())?,
            "--min-bps" => args.min_bps = Some(number(&flag, raw.next())?),
            "--max-bps" => args.max_bps = Some(number(&flag, raw.next())?),
            "--datagram-len" => {
                args.datagram_len = number(&flag, raw.next())?;
                if !(64..=1452).contains(&args.datagram_len) {
                    return Err("--datagram-len must be 64..=1452".into());
                }
            }
            "-h" | "--help" => return Err(USAGE.into()),
            other => return Err(format!("unknown flag {other:?}\n{USAGE}")),
        }
    }
    Ok(args)
}

struct Run {
    profile: Profile,
    workload: Workload,
    summary: Summary,
    rec: metrics::Recorder,
}

fn main() {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    };
    let duration_us = args.duration_secs * SEC;
    let mut runs = Vec::new();
    for profile in net::profiles() {
        if args
            .profile
            .as_ref()
            .is_some_and(|name| name != profile.name)
        {
            continue;
        }
        for workload in Workload::ALL {
            if args.workload.is_some_and(|only| only != workload) {
                continue;
            }
            let config = sim::Config {
                profile: profile.clone(),
                workload,
                seed: args.seed,
                duration_us,
                fps: 60,
                initial_bps: args.initial_bps,
                abr: args.abr(),
                datagram_len: args.datagram_len,
            };
            let rec = sim::Sim::new(config).run();
            let summary =
                metrics::summarize(&rec, duration_us, &profile.rate_schedule(duration_us));
            runs.push(Run {
                profile: profile.clone(),
                workload,
                summary,
                rec,
            });
        }
    }
    let micro = if args.micro {
        micro::run(Duration::from_millis(150), args.datagram_len)
    } else {
        Vec::new()
    };
    if args.json {
        println!("{}", render_json(&args, &runs, &micro));
    } else {
        print!("{}", render_table(&args, &runs, &micro));
    }
}

fn mbps(bps: u64) -> String {
    let m = bps as f64 / 1e6;
    if m.fract() == 0.0 {
        format!("{m:.0}")
    } else {
        format!("{m}")
    }
}

fn opt_ms(value: Option<f64>) -> String {
    value.map_or_else(|| "never".into(), |ms| format!("{:.1}s", ms / 1e3))
}

fn render_table(args: &Args, runs: &[Run], micro: &[micro::MicroResult]) -> String {
    let abr = args.abr();
    let mut out = String::new();
    let _ = writeln!(
        out,
        "screen_bench  seed={:#x}  duration={}s  capture=60fps  initial={:.1} Mbps  ABR=[{:.1}, {:.1}] Mbps  datagram={} B\n",
        args.seed,
        args.duration_secs,
        f64::from(args.initial_bps) / 1e6,
        f64::from(abr.min_bps) / 1e6,
        f64::from(abr.max_bps) / 1e6,
        args.datagram_len,
    );
    let header = format!(
        "{:<10} {:>5} {:>6} {:>6} {:>6} {:>5} {:>5} {:>5} {:>5} {:>4} {:>5} {:>5} {:>6} {:>5} {:>11} {:>6} {:>13} {:>5}",
        "workload",
        "hdr%",
        "wire%",
        "frag/f",
        "ttff",
        "p50",
        "p95",
        "p99",
        "fps",
        "src",
        "jit95",
        "stall",
        "maxfrz",
        "Mbps",
        "abr avg>end",
        "fit",
        "kf rec n/avg/max",
        "drop%",
    );
    let rule = "-".repeat(header.len());
    let mut current = "";
    for run in runs {
        if run.profile.name != current {
            current = run.profile.name;
            let p = &run.profile;
            let rates: Vec<String> = p.rate_steps.iter().map(|(_, bps)| mbps(*bps)).collect();
            let _ = writeln!(
                out,
                "{}  [{}] {} Mbps, {} ms RTT, +{} ms jitter, {}% loss (bursts ~{} pkts), {}% reorder, {} KB queue",
                p.name,
                p.mode.as_str(),
                rates.join(" -> "),
                p.rtt_ms,
                p.jitter_ms,
                p.loss * 100.0,
                p.burst_len,
                p.reorder * 100.0,
                p.queue_bytes / 1024,
            );
            let _ = writeln!(out, "{header}\n{rule}");
        }
        let s = &run.summary;
        let _ = writeln!(
            out,
            "{:<10} {:>5.2} {:>6.2} {:>6.1} {:>6} {:>5.0} {:>5.0} {:>5.0} {:>5.1} {:>4.0} {:>5.1} {:>5} {:>6.0} {:>5.2} {:>11} {:>6} {:>13} {:>5.1}",
            run.workload.as_str(),
            s.header_overhead_pct,
            s.wire_overhead_pct,
            s.fragments_per_frame,
            s.ttff_ms
                .map_or_else(|| "none".into(), |ms| format!("{ms:.0}")),
            s.latency_p50_ms,
            s.latency_p95_ms,
            s.latency_p99_ms,
            s.delivered_fps,
            s.source_fps,
            s.interval_jitter_p95_ms,
            s.stalls_over_100ms,
            s.max_freeze_ms,
            s.delivered_mbps,
            format!("{:.1}>{:.1}", s.abr_mean_mbps, s.abr_final_mbps),
            opt_ms(s.abr_fit_ms),
            format!(
                "{}/{:.0}/{:.0}",
                s.keyframe_recovery_count, s.keyframe_recovery_avg_ms, s.keyframe_recovery_max_ms
            ),
            s.dropped_pct,
        );
        let r = &run.rec;
        let _ = writeln!(
            out,
            "{:<10}   keyframes {} sent / {} requested ({} coalesced), {} slot-skipped, {} chain-held, {} suppressed, {} send-dropped, {} retransmits{}",
            "",
            r.keyframes_sent,
            r.keyframe_requests,
            r.keyframe_requests_coalesced,
            r.slot_overwritten,
            r.chain_skipped,
            r.suppressed_deltas,
            r.send_dropped_frames,
            r.retransmits,
            s.abr_upshift_ms
                .map(|up| format!(", ABR back to half link rate after rise: {}", opt_ms(up)))
                .unwrap_or_default(),
        );
        if runs
            .iter()
            .rev()
            .find(|other| other.profile.name == current)
            .is_some_and(|last| std::ptr::eq(last, run))
        {
            out.push('\n');
        }
    }
    let _ = writeln!(
        out,
        "columns: hdr% = fragment header / frame payload; wire% = all bytes on the wire (QUIC/UDP/IP or TCP/TLS/WS, retransmits, pings) over frame payload;\n\
         ttff/p50/p95/p99/maxfrz in ms; fps = fresh frames shown per second vs src = changed frames captured; jit95 = p95 |display gap - capture gap| ms;\n\
         stall = freezes > 100 ms beyond normal latency; Mbps = completed-frame goodput; fit = worst time for the ABR target to drop under the link rate;\n\
         kf rec = keyframe recoveries (viewer request -> next complete keyframe) count/avg ms/max ms; drop% = changed frames never shown.\n"
    );
    if !micro.is_empty() {
        let _ = writeln!(
            out,
            "wire micro-benchmark (fragment+encode into one buffer -> decode -> accept, datagram={} B)",
            args.datagram_len
        );
        let header = format!(
            "{:<13} {:>8} {:>7} {:>10} {:>8} {:>8} {:>8} {:>8} {:>8} {:>10}",
            "case",
            "bytes",
            "frag/f",
            "frames/s",
            "ns/pkt",
            "host",
            "decode",
            "accept",
            "allocs/f",
            "alloc B/B",
        );
        let _ = writeln!(out, "{header}\n{}", "-".repeat(header.len()));
        for m in micro {
            let _ = writeln!(
                out,
                "{:<13} {:>8} {:>7.1} {:>10.0} {:>8.0} {:>8.0} {:>8.0} {:>8.0} {:>8.1} {:>10.2}",
                m.label,
                m.frame_bytes,
                m.fragments_per_frame,
                m.frames_per_sec,
                m.ns_per_packet,
                m.phase_ns_per_packet[0],
                m.phase_ns_per_packet[1],
                m.phase_ns_per_packet[2],
                m.allocs_per_frame,
                m.alloc_bytes_per_payload_byte,
            );
        }
        let _ = writeln!(
            out,
            "alloc B/B = heap bytes allocated per payload byte (includes the bench's per-frame decoded-fragment Vec)."
        );
    }
    out
}

fn json_f64(value: f64) -> String {
    if value.is_finite() {
        format!("{value:.3}")
    } else {
        "null".into()
    }
}

fn json_opt(value: Option<f64>) -> String {
    value.map_or_else(|| "null".into(), json_f64)
}

fn render_json(args: &Args, runs: &[Run], micro: &[micro::MicroResult]) -> String {
    let abr = args.abr();
    let mut out = String::new();
    let _ = write!(
        out,
        "{{\"seed\":{},\"duration_secs\":{},\"fps\":60,\"initial_bps\":{},\"abr_min_bps\":{},\"abr_max_bps\":{},\"datagram_len\":{},\"runs\":[",
        args.seed,
        args.duration_secs,
        args.initial_bps,
        abr.min_bps,
        abr.max_bps,
        args.datagram_len,
    );
    for (i, run) in runs.iter().enumerate() {
        let s = &run.summary;
        let r = &run.rec;
        if i > 0 {
            out.push(',');
        }
        let fields = [
            ("header_overhead_pct", json_f64(s.header_overhead_pct)),
            ("wire_overhead_pct", json_f64(s.wire_overhead_pct)),
            ("fragments_per_frame", json_f64(s.fragments_per_frame)),
            ("ttff_ms", json_opt(s.ttff_ms)),
            ("latency_p50_ms", json_f64(s.latency_p50_ms)),
            ("latency_p95_ms", json_f64(s.latency_p95_ms)),
            ("latency_p99_ms", json_f64(s.latency_p99_ms)),
            ("delivered_fps", json_f64(s.delivered_fps)),
            ("source_fps", json_f64(s.source_fps)),
            ("interval_jitter_p95_ms", json_f64(s.interval_jitter_p95_ms)),
            ("stalls_over_100ms", s.stalls_over_100ms.to_string()),
            ("max_freeze_ms", json_f64(s.max_freeze_ms)),
            ("delivered_mbps", json_f64(s.delivered_mbps)),
            ("abr_mean_mbps", json_f64(s.abr_mean_mbps)),
            ("abr_final_mbps", json_f64(s.abr_final_mbps)),
            ("abr_fit_ms", json_opt(s.abr_fit_ms)),
            (
                "abr_upshift_ms",
                s.abr_upshift_ms.map_or_else(
                    || "null".into(),
                    |up| up.map_or_else(|| "-1".into(), json_f64),
                ),
            ),
            (
                "keyframe_recovery_count",
                s.keyframe_recovery_count.to_string(),
            ),
            (
                "keyframe_recovery_avg_ms",
                json_f64(s.keyframe_recovery_avg_ms),
            ),
            (
                "keyframe_recovery_max_ms",
                json_f64(s.keyframe_recovery_max_ms),
            ),
            ("dropped_pct", json_f64(s.dropped_pct)),
            ("keyframes_sent", r.keyframes_sent.to_string()),
            ("keyframe_requests", r.keyframe_requests.to_string()),
            (
                "keyframe_requests_coalesced",
                r.keyframe_requests_coalesced.to_string(),
            ),
            ("chain_skipped", r.chain_skipped.to_string()),
            ("slot_overwritten", r.slot_overwritten.to_string()),
            ("suppressed_deltas", r.suppressed_deltas.to_string()),
            ("send_dropped_frames", r.send_dropped_frames.to_string()),
            ("retransmits", r.retransmits.to_string()),
            ("wire_bytes", r.wire_bytes.to_string()),
            ("frame_payload_bytes", r.frame_payload_bytes.to_string()),
        ];
        let _ = write!(
            out,
            "{{\"profile\":\"{}\",\"mode\":\"{}\",\"workload\":\"{}\"",
            run.profile.name,
            run.profile.mode.as_str(),
            run.workload.as_str()
        );
        for (key, value) in fields {
            let _ = write!(out, ",\"{key}\":{value}");
        }
        let abr: Vec<String> = r
            .abr
            .iter()
            .map(|(t, bps)| format!("[{t},{bps}]"))
            .collect();
        let _ = write!(out, ",\"abr_timeline_us_bps\":[{}]}}", abr.join(","));
    }
    out.push_str("],\"micro\":[");
    for (i, m) in micro.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "{{\"case\":\"{}\",\"frame_bytes\":{},\"fragments_per_frame\":{},\"frames_per_sec\":{},\"ns_per_packet\":{},\"host_ns_per_packet\":{},\"decode_ns_per_packet\":{},\"accept_ns_per_packet\":{},\"allocs_per_frame\":{},\"alloc_bytes_per_payload_byte\":{}}}",
            m.label,
            m.frame_bytes,
            json_f64(m.fragments_per_frame),
            json_f64(m.frames_per_sec),
            json_f64(m.ns_per_packet),
            json_f64(m.phase_ns_per_packet[0]),
            json_f64(m.phase_ns_per_packet[1]),
            json_f64(m.phase_ns_per_packet[2]),
            json_f64(m.allocs_per_frame),
            json_f64(m.alloc_bytes_per_payload_byte),
        );
    }
    out.push_str("]}");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, String> {
        parse_args(args.iter().map(|s| (*s).to_string()))
    }

    #[test]
    fn defaults_mirror_the_host_abr_settings() {
        let args = parse(&[]).unwrap();
        assert_eq!(args.initial_bps, 12_441_600);
        let abr = args.abr();
        assert_eq!(abr.min_bps, 350_000);
        assert_eq!(abr.max_bps, 24_883_200);
    }

    #[test]
    fn flags_parse_and_validate() {
        let args = parse(&[
            "--json",
            "--profile",
            "4g-rough",
            "--workload",
            "video",
            "--seed",
            "0x10",
            "--duration-secs",
            "5",
            "--min-bps",
            "300000",
        ])
        .unwrap();
        assert!(args.json);
        assert_eq!(args.profile.as_deref(), Some("4g-rough"));
        assert_eq!(args.workload, Some(Workload::Video));
        assert_eq!(args.seed, 16);
        assert_eq!(args.duration_secs, 5);
        assert_eq!(args.abr().min_bps, 300_000);
        assert!(parse(&["--profile", "dialup"]).is_err());
        assert!(parse(&["--workload", "gaming"]).is_err());
        assert!(parse(&["--seed"]).is_err());
        assert!(parse(&["--datagram-len", "9000"]).is_err());
    }

    #[test]
    fn json_output_is_well_formed() {
        let args = parse(&["--duration-secs", "2"]).unwrap();
        let profile = net::profiles()
            .into_iter()
            .find(|p| p.name == "lan")
            .unwrap();
        let duration_us = 2 * SEC;
        let rec = sim::Sim::new(sim::Config {
            profile: profile.clone(),
            workload: Workload::Coding,
            seed: 1,
            duration_us,
            fps: 60,
            initial_bps: args.initial_bps,
            abr: args.abr(),
            datagram_len: args.datagram_len,
        })
        .run();
        let summary = metrics::summarize(&rec, duration_us, &profile.rate_schedule(duration_us));
        let runs = [Run {
            profile,
            workload: Workload::Coding,
            summary,
            rec,
        }];
        let json = render_json(&args, &runs, &[]);
        let (mut depth, mut max_depth) = (0_i32, 0);
        for c in json.chars() {
            match c {
                '{' | '[' => depth += 1,
                '}' | ']' => depth -= 1,
                _ => {}
            }
            assert!(depth >= 0);
            max_depth = max_depth.max(depth);
        }
        assert_eq!(depth, 0);
        assert!(max_depth >= 3);
        assert!(json.contains("\"profile\":\"lan\"") && json.contains("\"latency_p95_ms\":"));
        assert!(!json.contains("NaN") && !json.contains("inf"));
        let table = render_table(&args, &runs, &[]);
        assert!(table.contains("lan  [datagram]") && table.contains("coding"));
    }

    #[test]
    fn mode_names_are_stable() {
        assert_eq!(net::Mode::Datagram.as_str(), "datagram");
        assert_eq!(net::Mode::Stream.as_str(), "stream");
    }
}
