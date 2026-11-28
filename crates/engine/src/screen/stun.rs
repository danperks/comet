//! RFC 5389 Binding Request against a public STUN server.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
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

/// How long share start waits for the QUIC socket's own mapping.
pub const SOCKET_PROBE_BUDGET: Duration = Duration::from_millis(300);

/// Record a mapping learnt elsewhere (the QUIC socket's probe) so the next
/// share's candidates carry it without a lookup of their own.
pub fn remember_reflexive(ip: Ipv4Addr) {
    if let Ok(mut slot) = CACHE.lock() {
        *slot = Some((ip, Instant::now()));
    }
}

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

    let (txid, req) = binding_request();
    sock.send(&req).await.ok()?;

    let mut buf = [0u8; 512];
    let n = tokio::time::timeout(Duration::from_secs(2), sock.recv(&mut buf))
        .await
        .ok()?
        .ok()?;
    parse_mapped(&buf[..n], &txid).map(|addr| *addr.ip())
}

/// The public address `sock` itself is mapped to, asked of `server` within
/// `budget`. `sock` is the socket a listener will serve on (the QUIC host's),
/// so the mapped port is one a peer outside the NAT can actually dial; a
/// throwaway socket's mapping says nothing about another socket's port.
///
/// Leaves `sock` unconnected and non-blocking, ready for
/// `quinn::Endpoint::new`. `None` on timeout, a lookup failure or a
/// malformed answer.
pub async fn mapped_address_of(
    sock: &std::net::UdpSocket,
    server: &str,
    budget: Duration,
) -> Option<SocketAddrV4> {
    let deadline = tokio::time::Instant::now() + budget;
    sock.set_nonblocking(true).ok()?;
    // A second handle on the same socket: the probe's registration with the
    // runtime ends with it, and the caller's socket is untouched.
    let probe = tokio::net::UdpSocket::from_std(sock.try_clone().ok()?).ok()?;
    tokio::time::timeout_at(deadline, async {
        let server = tokio::net::lookup_host(server)
            .await
            .ok()?
            .find(SocketAddr::is_ipv4)?;
        let (txid, req) = binding_request();
        probe.send_to(&req, server).await.ok()?;
        let mut buf = [0u8; 512];
        loop {
            let (n, from) = probe.recv_from(&mut buf).await.ok()?;
            // Anything else reaching the socket this early (an eager peer's
            // first QUIC packet) is not the answer; keep listening.
            if from == server
                && let Some(addr) = parse_mapped(&buf[..n], &txid)
            {
                return Some(addr);
            }
        }
    })
    .await
    .ok()
    .flatten()
}

fn binding_request() -> ([u8; 12], [u8; 20]) {
    let mut txid = [0u8; 12];
    getrandom(&mut txid);
    let mut req = [0u8; 20];
    req[0..2].copy_from_slice(&BINDING_REQUEST.to_be_bytes());
    req[4..8].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
    req[8..20].copy_from_slice(&txid);
    (txid, req)
}

fn parse_mapped(buf: &[u8], txid: &[u8; 12]) -> Option<SocketAddrV4> {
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
            if let Some(addr) = xor_mapped_ipv4(value, txid) {
                return Some(addr);
            }
        } else if typ == MAPPED_ADDRESS {
            if let Some(addr) = mapped_ipv4(value) {
                return Some(addr);
            }
        }
        i = (end + 3) & !3;
    }
    None
}

/// `family(1) | port(2) | ipv4(4)` after a reserved byte; both the port and
/// the address are XORed with the magic cookie (RFC 5389 §15.2).
fn xor_mapped_ipv4(value: &[u8], _txid: &[u8; 12]) -> Option<SocketAddrV4> {
    if value.len() < 8 || value[1] != 0x01 {
        return None;
    }
    let cookie = MAGIC_COOKIE.to_be_bytes();
    let port = u16::from_be_bytes([value[2] ^ cookie[0], value[3] ^ cookie[1]]);
    let a = value[4] ^ cookie[0];
    let b = value[5] ^ cookie[1];
    let c = value[6] ^ cookie[2];
    let d = value[7] ^ cookie[3];
    Some(SocketAddrV4::new(Ipv4Addr::new(a, b, c, d), port))
}

fn mapped_ipv4(value: &[u8]) -> Option<SocketAddrV4> {
    if value.len() < 8 || value[1] != 0x01 {
        return None;
    }
    let port = u16::from_be_bytes([value[2], value[3]]);
    Some(SocketAddrV4::new(
        Ipv4Addr::new(value[4], value[5], value[6], value[7]),
        port,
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
pub(crate) mod tests {
    use super::*;

    #[test]
    fn parses_xor_mapped_ipv4() {
        let txid = [1u8; 12];
        let mut msg = vec![0u8; 20];
        msg[4..8].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
        msg[8..20].copy_from_slice(&txid);
        // XOR-MAPPED-ADDRESS: family IPv4, port 54321, 192.0.2.1 xored
        let cookie = MAGIC_COOKIE.to_be_bytes();
        let port = 54321u16.to_be_bytes();
        let mut attr = vec![
            0,
            0x01,
            port[0] ^ cookie[0],
            port[1] ^ cookie[1],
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
            parse_mapped(&msg, &txid),
            Some(SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 54321))
        );
        // Another transaction's answer is not ours.
        assert_eq!(parse_mapped(&msg, &[2u8; 12]), None);
    }

    #[test]
    fn parses_plain_mapped_address_port() {
        let txid = [3u8; 12];
        let mut msg = vec![0u8; 20];
        msg[4..8].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
        msg[8..20].copy_from_slice(&txid);
        msg.extend_from_slice(&MAPPED_ADDRESS.to_be_bytes());
        msg.extend_from_slice(&8u16.to_be_bytes());
        msg.extend_from_slice(&[0, 0x01, 0xC3, 0x50, 198, 51, 100, 7]);
        assert_eq!(
            parse_mapped(&msg, &txid),
            Some(SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, 7), 50000))
        );
    }

    /// A STUN server on loopback that answers with the request's source, the
    /// way a real one answers with the NAT's mapping of it.
    pub(crate) async fn loopback_stun_server() -> SocketAddr {
        let server = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0u8; 512];
            while let Ok((n, from)) = server.recv_from(&mut buf).await {
                let SocketAddr::V4(from) = from else { continue };
                if n < 20 {
                    continue;
                }
                let cookie = MAGIC_COOKIE.to_be_bytes();
                let mut reply = vec![0x01, 0x01, 0, 12];
                reply.extend_from_slice(&buf[4..20]);
                reply.extend_from_slice(&XOR_MAPPED_ADDRESS.to_be_bytes());
                reply.extend_from_slice(&8u16.to_be_bytes());
                let port = from.port().to_be_bytes();
                reply.extend_from_slice(&[0, 0x01, port[0] ^ cookie[0], port[1] ^ cookie[1]]);
                for (i, octet) in from.ip().octets().iter().enumerate() {
                    reply.push(octet ^ cookie[i]);
                }
                let _ = server.send_to(&reply, from).await;
            }
        });
        addr
    }

    #[tokio::test]
    async fn probes_the_given_socket_and_leaves_it_unconnected() {
        let server = loopback_stun_server().await;
        let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let local = sock.local_addr().unwrap();
        let mapped = mapped_address_of(&sock, &server.to_string(), Duration::from_secs(2)).await;
        assert_eq!(mapped.map(SocketAddr::V4), Some(local));
        assert!(
            sock.peer_addr().is_err(),
            "the probe must not connect the socket"
        );
        assert_eq!(sock.local_addr().unwrap(), local);
    }

    #[tokio::test]
    async fn a_silent_server_costs_only_the_budget() {
        let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let started = Instant::now();
        let mapped = mapped_address_of(
            &sock,
            &silent.local_addr().unwrap().to_string(),
            Duration::from_millis(100),
        )
        .await;
        assert_eq!(mapped, None);
        assert!(started.elapsed() < Duration::from_secs(1));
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
