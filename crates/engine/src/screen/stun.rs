//! RFC 5389 Binding Request against a public STUN server.

use std::net::SocketAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use zeron_proto::screen::STUN_SERVER;

const MAGIC_COOKIE: u32 = 0x2112A442;
const BINDING_REQUEST: u16 = 0x0001;
const XOR_MAPPED_ADDRESS: u16 = 0x0020;
const MAPPED_ADDRESS: u16 = 0x0001;

/// NAT mappings outlive this comfortably; the point is only to avoid a STUN
/// round trip on every share start.
const CACHE_TTL: Duration = Duration::from_secs(10 * 60);

/// Share start does not wait on STUN. A cached mapping is included in the
/// first SDP; a cold lookup only warms the cache and is trickled later.
const RACE_BUDGET: Duration = Duration::from_millis(0);

static CACHE: Mutex<Option<(std::net::Ipv4Addr, Instant)>> = Mutex::new(None);

/// Server-reflexive IPv4, bounded so it cannot stall share startup: a fresh
/// cache entry returns immediately, otherwise the lookup gets [`RACE_BUDGET`]
/// to answer and is left running in the background to fill the cache.
pub async fn reflexive_ipv4_bounded() -> Option<std::net::Ipv4Addr> {
    if let Some((ip, at)) = *CACHE.lock().ok()? {
        if at.elapsed() < CACHE_TTL {
            return Some(ip);
        }
    }
    tokio::spawn(async {
        let ip = reflexive_ipv4().await;
        if let (Some(ip), Ok(mut slot)) = (ip, CACHE.lock()) {
            *slot = Some((ip, Instant::now()));
        }
    });
    let _ = RACE_BUDGET;
    None
}

#[cfg(test)]
pub(crate) fn clear_reflexive_cache_for_test() {
    if let Ok(mut slot) = CACHE.lock() {
        *slot = None;
    }
}

/// Discover a server-reflexive IPv4 address. Best-effort: `None` on timeout
/// or parse failure (host candidates still work on the LAN).
pub async fn reflexive_ipv4() -> Option<std::net::Ipv4Addr> {
    let server: SocketAddr = tokio::net::lookup_host(STUN_SERVER)
        .await
        .ok()?
        .find(SocketAddr::is_ipv4)?;
    let sock = tokio::net::UdpSocket::bind("0.0.0.0:0").await.ok()?;
    sock.connect(server).await.ok()?;

    let mut txid = [0u8; 12];
    getrandom(&mut txid);
    let mut req = [0u8; 20];
    req[0..2].copy_from_slice(&BINDING_REQUEST.to_be_bytes());
    req[4..8].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
    req[8..20].copy_from_slice(&txid);
    sock.send(&req).await.ok()?;

    let mut buf = [0u8; 512];
    let n = tokio::time::timeout(Duration::from_secs(2), sock.recv(&mut buf))
        .await
        .ok()?
        .ok()?;
    parse_mapped_ipv4(&buf[..n], &txid)
}

fn parse_mapped_ipv4(buf: &[u8], txid: &[u8; 12]) -> Option<std::net::Ipv4Addr> {
    if buf.len() < 20 {
        return None;
    }
    if &buf[4..8] != MAGIC_COOKIE.to_be_bytes() {
        return None;
    }
    if &buf[8..20] != txid {
        return None;
    }
    let mut i = 20usize;
    while i + 4 <= buf.len() {
        let typ = u16::from_be_bytes([buf[i], buf[i + 1]]);
        let len = u16::from_be_bytes([buf[i + 2], buf[i + 3]]) as usize;
        let start = i + 4;
        let end = start.checked_add(len)?;
        if end > buf.len() {
            return None;
        }
        let value = &buf[start..end];
        if typ == XOR_MAPPED_ADDRESS {
            if let Some(ip) = xor_mapped_ipv4(value, txid) {
                return Some(ip);
            }
        } else if typ == MAPPED_ADDRESS {
            if let Some(ip) = mapped_ipv4(value) {
                return Some(ip);
            }
        }
        i = (end + 3) & !3;
    }
    None
}

fn xor_mapped_ipv4(value: &[u8], _txid: &[u8; 12]) -> Option<std::net::Ipv4Addr> {
    if value.len() < 8 || value[1] != 0x01 {
        return None;
    }
    let cookie = MAGIC_COOKIE.to_be_bytes();
    let a = value[4] ^ cookie[0];
    let b = value[5] ^ cookie[1];
    let c = value[6] ^ cookie[2];
    let d = value[7] ^ cookie[3];
    Some(std::net::Ipv4Addr::new(a, b, c, d))
}

fn mapped_ipv4(value: &[u8]) -> Option<std::net::Ipv4Addr> {
    if value.len() < 8 || value[1] != 0x01 {
        return None;
    }
    Some(std::net::Ipv4Addr::new(
        value[4], value[5], value[6], value[7],
    ))
}

fn getrandom(buf: &mut [u8]) {
    for (i, b) in buf.iter_mut().enumerate() {
        *b = (crate::now_ms() as u8)
            .wrapping_add(i as u8)
            .wrapping_mul(17);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xor_mapped_ipv4() {
        let txid = [1u8; 12];
        let mut msg = vec![0u8; 20];
        msg[4..8].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
        msg[8..20].copy_from_slice(&txid);
        // XOR-MAPPED-ADDRESS: family IPv4, port unused, 192.0.2.1 xored
        let cookie = MAGIC_COOKIE.to_be_bytes();
        let mut attr = vec![
            0,
            0x01,
            0,
            0,
            192 ^ cookie[0],
            0 ^ cookie[1],
            2 ^ cookie[2],
            1 ^ cookie[3],
        ];
        let mut header = Vec::new();
        header.extend_from_slice(&XOR_MAPPED_ADDRESS.to_be_bytes());
        header.extend_from_slice(&(attr.len() as u16).to_be_bytes());
        header.append(&mut attr);
        msg.extend_from_slice(&header);
        assert_eq!(
            parse_mapped_ipv4(&msg, &txid),
            Some(std::net::Ipv4Addr::new(192, 0, 2, 1))
        );
    }

    #[tokio::test]
    async fn cold_cache_returns_immediately_without_a_reflexive_address() {
        clear_reflexive_cache_for_test();
        let started = Instant::now();
        let ip = reflexive_ipv4_bounded().await;
        assert!(ip.is_none());
        assert!(started.elapsed() < Duration::from_millis(50));
    }
}
