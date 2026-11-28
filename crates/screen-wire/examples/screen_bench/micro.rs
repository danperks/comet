//! Throughput and allocation cost of the wire hot path:
//! `Fragmenter::fragment` → `VideoFragment::encode` → `VideoFragment::decode`
//! → `Reassembler::accept`.

use std::hint::black_box;
use std::time::{Duration, Instant};

use zeron_screen_wire::{Fragmenter, Reassembler, VideoFragment};

use crate::alloc_snapshot;

#[derive(Debug, Clone)]
pub struct MicroResult {
    pub label: &'static str,
    pub frame_bytes: usize,
    pub fragments_per_frame: f64,
    pub frames_per_sec: f64,
    /// fragment, encode, decode, accept.
    pub phase_ns_per_packet: [f64; 4],
    pub ns_per_packet: f64,
    pub allocs_per_frame: f64,
    /// Heap bytes allocated per payload byte moved through the pipeline.
    pub alloc_bytes_per_payload_byte: f64,
}

pub const CASES: [(&str, usize); 3] = [
    ("typing delta", 1_500),
    ("scroll delta", 24_000),
    ("1080p IDR", 150_000),
];

pub fn run(budget: Duration, datagram_len: usize) -> Vec<MicroResult> {
    CASES
        .iter()
        .map(|&(label, bytes)| measure(label, bytes, budget, datagram_len))
        .collect()
}

fn measure(
    label: &'static str,
    frame_bytes: usize,
    budget: Duration,
    datagram_len: usize,
) -> MicroResult {
    let data: Vec<u8> = (0..frame_bytes).map(|i| (i % 251) as u8).collect();
    let fragmenter = Fragmenter::new(datagram_len);
    let mut reassembler = Reassembler::new();
    let mut phases = [Duration::ZERO; 4];
    let (mut frames, mut packets) = (0_u64, 0_u64);
    let (allocs_before, bytes_before) = alloc_snapshot();
    let started = Instant::now();
    while started.elapsed() < budget || frames < 4 {
        let keyframe = frames == 0;
        let t0 = Instant::now();
        let fragments = fragmenter
            .fragment(frames, frames, keyframe, &data)
            .expect("fragmentable");
        let t1 = Instant::now();
        let encoded: Vec<Vec<u8>> = fragments.iter().map(VideoFragment::encode).collect();
        let t2 = Instant::now();
        let decoded: Vec<VideoFragment> = encoded
            .iter()
            .map(|bytes| VideoFragment::decode(bytes).expect("decodes"))
            .collect();
        let t3 = Instant::now();
        let mut assembled = None;
        for fragment in decoded {
            if let Some(frame) = reassembler.accept(fragment).expect("accepts") {
                assembled = Some(frame);
            }
        }
        let t4 = Instant::now();
        let frame = assembled.expect("frame completes");
        assert_eq!(frame.data.len(), frame_bytes);
        black_box(frame);
        packets += fragments.len() as u64;
        frames += 1;
        for (slot, (a, b)) in phases
            .iter_mut()
            .zip([(t0, t1), (t1, t2), (t2, t3), (t3, t4)])
        {
            *slot += b - a;
        }
        drop(fragments);
        drop(encoded);
    }
    let (allocs_after, bytes_after) = alloc_snapshot();
    let total: Duration = phases.iter().sum();
    let per_packet = |d: Duration| d.as_nanos() as f64 / packets as f64;
    MicroResult {
        label,
        frame_bytes,
        fragments_per_frame: packets as f64 / frames as f64,
        frames_per_sec: frames as f64 / total.as_secs_f64(),
        phase_ns_per_packet: phases.map(per_packet),
        ns_per_packet: per_packet(total),
        allocs_per_frame: (allocs_after - allocs_before) as f64 / frames as f64,
        alloc_bytes_per_payload_byte: (bytes_after - bytes_before) as f64
            / (frames as f64 * frame_bytes as f64),
    }
}
