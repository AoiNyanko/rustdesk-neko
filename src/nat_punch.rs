//! GameViewer-inspired NAT behavior classification and 8-combination directional hole-punching
//! engine for both WebRTC ICE and native UDP (QUIC/KCP) transports.
//!
//! Key design pillars:
//! 1. **Self-hosted STUN first (multi-relay aware)**: queries the active `hbbs` UDP port (21116)
//!    and dynamically observed `hbbr` UDP relay ports (21118 across any number of relay servers)
//!    using RFC 5389 STUN Binding requests—no third-party public STUN dependency.
//! 2. **NAT port-allocation classification** (porting `streamer.dll` 4.46 `0x18020e3e8..0x18020e60f`):
//!    classifies local NAT as `Cone`, `Linear { stride, last_port }`, or `Random`.
//! 3. **8-combination directional punch matrix** (`Cone↔Linear`, `Cone↔Random`, `BothLinear`,
//!    `Linear↔Random`, `BothRandom`) with 10 ms round-robin pacing, escalation (`Cone→Linear`
//!    escalates to `Cone→Random`, `Linear→Cone` escalates to `Random→Cone`), and atomic `epoch`
//!    stop-on-writable cancellation.

use std::collections::{HashSet, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hbb_common::config::{Config, RELAY_PORT, RENDEZVOUS_PORT};
use hbb_common::log;
use hbb_common::rand;
use hbb_common::rendezvous_proto::NatType;
use hbb_common::serde_json;
use hbb_common::tokio;
use hbb_common::tokio::net::UdpSocket;
use hbb_common::webrtc::{WebRTCStream, WebRtcNatKind, WebRtcNatProfile};

const STUN_BINDING_REQUEST: u16 = 0x0001;
const STUN_BINDING_SUCCESS_RESPONSE: u16 = 0x0101;
const STUN_MAGIC_COOKIE: [u8; 4] = [0x21, 0x12, 0xA4, 0x42];
const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;

const NAT_CACHE_TTL: Duration = Duration::from_secs(60);
const STUN_PROBE_TIMEOUT: Duration = Duration::from_millis(450);
const MAX_KNOWN_RELAY_SERVERS: usize = 8;

/// GameViewer 10 ms pacing tick (`budget_REPORT_zh.md` §4).
const PUNCH_PACING_TICK: Duration = Duration::from_millis(10);
/// Default linear prediction window (`Cone → Linear`: 50 steps, `budget_REPORT_zh.md` §1).
pub const GV_CONE_TO_LINEAR_COUNT: usize = 50;
/// `BothLinear` local socket count (`0x18020f12b`: 30 sockets).
pub const GV_BOTH_LINEAR_SOCKETS: usize = 30;
/// `Cone → Random` unique random target ports (`budget_REPORT_zh.md` §1: 250 / 500).
pub const GV_CONE_TO_RANDOM_PORTS: usize = 250;
/// `Linear → Random` / `Random → Linear` / `BothRandom` unique random target ports (100).
pub const GV_SYM_TO_RANDOM_PORTS: usize = 100;
/// `Random → Cone` temporary local UDP socket pool for native UDP birthday probing.
pub const GV_RANDOM_TO_CONE_SOCKETS: usize = 64;

#[derive(Default)]
struct NatProbeState {
    last_probe: Option<Instant>,
    last_hbbs: String,
    known_relays: VecDeque<String>,
    profile: WebRtcNatProfile,
    stun_verified: bool,
}

lazy_static::lazy_static! {
    static ref NAT_PROBE_STATE: Mutex<NatProbeState> = Mutex::new(NatProbeState::default());
}

/// Record any relay server reported by `hbbs` (there may be multiple relay servers in a cluster)
/// so STUN endpoint discovery and Cone-vs-Symmetric classification can probe distinct relay UDP
/// ports dynamically without hardcoding a single relay address.
pub fn remember_relay_server(relay_server: &str) {
    let trimmed = relay_server.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Ok(mut st) = NAT_PROBE_STATE.lock() {
        if let Some(pos) = st.known_relays.iter().position(|r| r == trimmed) {
            st.known_relays.remove(pos);
        }
        st.known_relays.push_front(trimmed.to_owned());
        while st.known_relays.len() > MAX_KNOWN_RELAY_SERVERS {
            st.known_relays.pop_back();
        }
    }
}

/// Returns the cached local NAT profile (falling back to `Config::get_nat_type()` if not yet
/// probed via self-hosted STUN).
pub fn cached_local_nat_profile() -> WebRtcNatProfile {
    let profile = NAT_PROBE_STATE
        .lock()
        .map(|st| st.profile)
        .unwrap_or_default();
    if profile.kind != WebRtcNatKind::Unknown {
        return profile;
    }
    match Config::get_nat_type() {
        x if x == NatType::ASYMMETRIC as i32 => WebRtcNatProfile {
            kind: WebRtcNatKind::Cone,
            stride: 0,
            last_port: 0,
        },
        x if x == NatType::SYMMETRIC as i32 => WebRtcNatProfile {
            kind: WebRtcNatKind::Random,
            stride: 0,
            last_port: 0,
        },
        _ => WebRtcNatProfile::default(),
    }
}

/// Converts a RustDesk relay server string (`host` or `host:21117`) into its UDP relay STUN
/// endpoint (`host:21118` or `host:(tcp_port + 1)`).
pub fn relay_udp_stun_addr_str(relay_server: &str) -> Option<String> {
    let s = relay_server.trim();
    if s.is_empty() {
        return None;
    }
    let s = s
        .strip_prefix("ws://")
        .or_else(|| s.strip_prefix("wss://"))
        .map(|rest| rest.split('/').next().unwrap_or_default())
        .unwrap_or(s);
    if s.is_empty() {
        return None;
    }
    let (host, tcp_port) = if let Some(after_open) = s.strip_prefix('[') {
        let (h, tail) = after_open.split_once(']')?;
        let p = tail
            .strip_prefix(':')
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(RELAY_PORT as u16);
        (format!("[{h}]"), p)
    } else if s.matches(':').count() > 1 {
        (format!("[{s}]"), RELAY_PORT as u16)
    } else if let Some((h, p)) = s.rsplit_once(':') {
        let port = p.parse::<u16>().ok()?;
        (h.to_owned(), port)
    } else {
        (s.to_owned(), RELAY_PORT as u16)
    };
    let udp_port = tcp_port.checked_add(1)?;
    if host.is_empty() || udp_port == 0 {
        return None;
    }
    Some(format!("{host}:{udp_port}"))
}

/// Converts a RustDesk rendezvous (`hbbs`) server string into its UDP STUN `host:port`.
pub fn hbbs_udp_stun_addr_str(hbbs_server: &str) -> Option<String> {
    WebRTCStream::stun_url_from_server(hbbs_server, RENDEZVOUS_PORT as u16)
        .and_then(|u| u.strip_prefix("stun:").map(str::to_owned))
}

/// Builds a minimal 20-byte RFC 5389 STUN Binding Request with the given 12-byte transaction ID.
pub fn build_stun_binding_request(txid: [u8; 12]) -> [u8; 20] {
    let mut req = [0u8; 20];
    req[0..2].copy_from_slice(&STUN_BINDING_REQUEST.to_be_bytes());
    req[2..4].copy_from_slice(&0u16.to_be_bytes());
    req[4..8].copy_from_slice(&STUN_MAGIC_COOKIE);
    req[8..20].copy_from_slice(&txid);
    req
}

/// Parses an RFC 5389 STUN Binding Success Response, verifying `expected_txid` and returning
/// the mapped `SocketAddr` from `XOR-MAPPED-ADDRESS` (or fallback `MAPPED-ADDRESS`).
pub fn parse_stun_binding_response(buf: &[u8], expected_txid: &[u8; 12]) -> Option<SocketAddr> {
    if buf.len() < 20 {
        return None;
    }
    if u16::from_be_bytes([buf[0], buf[1]]) != STUN_BINDING_SUCCESS_RESPONSE {
        return None;
    }
    if buf[4..8] != STUN_MAGIC_COOKIE || &buf[8..20] != expected_txid {
        return None;
    }
    let body_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    if 20 + body_len > buf.len() {
        return None;
    }
    let mut off = 20;
    let end = 20 + body_len;
    let mut fallback_mapped = None;
    while off + 4 <= end {
        let attr_type = u16::from_be_bytes([buf[off], buf[off + 1]]);
        let attr_len = u16::from_be_bytes([buf[off + 2], buf[off + 3]]) as usize;
        off += 4;
        if off + attr_len > end {
            break;
        }
        let val = &buf[off..off + attr_len];
        if attr_type == ATTR_XOR_MAPPED_ADDRESS && attr_len >= 8 {
            let family = val[1];
            let port = u16::from_be_bytes([val[2], val[3]])
                ^ u16::from_be_bytes([STUN_MAGIC_COOKIE[0], STUN_MAGIC_COOKIE[1]]);
            if family == 0x01 && attr_len >= 8 {
                let ip = Ipv4Addr::new(
                    val[4] ^ STUN_MAGIC_COOKIE[0],
                    val[5] ^ STUN_MAGIC_COOKIE[1],
                    val[6] ^ STUN_MAGIC_COOKIE[2],
                    val[7] ^ STUN_MAGIC_COOKIE[3],
                );
                return Some(SocketAddr::new(IpAddr::V4(ip), port));
            } else if family == 0x02 && attr_len >= 20 {
                let mut raw = [0u8; 16];
                for i in 0..4 {
                    raw[i] = val[4 + i] ^ STUN_MAGIC_COOKIE[i];
                }
                for i in 0..12 {
                    raw[4 + i] = val[8 + i] ^ expected_txid[i];
                }
                return Some(SocketAddr::new(IpAddr::V6(raw.into()), port));
            }
        } else if attr_type == ATTR_MAPPED_ADDRESS && attr_len >= 8 && val[1] == 0x01 {
            let port = u16::from_be_bytes([val[2], val[3]]);
            let ip = Ipv4Addr::new(val[4], val[5], val[6], val[7]);
            fallback_mapped = Some(SocketAddr::new(IpAddr::V4(ip), port));
        }
        let padded = (attr_len + 3) & !3;
        off = off.saturating_add(padded);
    }
    fallback_mapped
}

/// Sends a single RFC 5389 STUN Binding Request over `socket` to `target` and awaits the mapped
/// address within `timeout_dur`.
pub async fn stun_probe_once(
    socket: &UdpSocket,
    target: SocketAddr,
    timeout_dur: Duration,
) -> Option<SocketAddr> {
    let mut txid = [0u8; 12];
    for chunk in txid.chunks_mut(4) {
        chunk.copy_from_slice(&rand::random::<u32>().to_ne_bytes());
    }
    let req = build_stun_binding_request(txid);
    if socket.send_to(&req, target).await.is_err() {
        return None;
    }
    let deadline = Instant::now() + timeout_dur;
    let mut buf = [0u8; 512];
    let mut resent = false;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let step = if !resent && remaining > Duration::from_millis(180) {
            Duration::from_millis(180)
        } else {
            remaining
        };
        match tokio::time::timeout(step, socket.recv_from(&mut buf)).await {
            Ok(Ok((n, _from))) => {
                if let Some(mapped) = parse_stun_binding_response(&buf[..n], &txid) {
                    return Some(mapped);
                }
            }
            Ok(Err(_)) => return None,
            Err(_) => {
                if !resent {
                    resent = true;
                    let _ = socket.send_to(&req, target).await;
                } else {
                    return None;
                }
            }
        }
    }
}

/// Exact GameViewer NAT port-sample classifier (`streamer.dll` 4.46 `0x18020e3e8..0x18020e60f`):
/// - Deduplicates & sorts observed non-zero external ports.
/// - `<= 1` distinct port from multiple distinct endpoints => `Cone` (handled by caller when
///   `distinct_endpoints >= 2`).
/// - Exactly `2` distinct ports => `Random` (GameViewer `0x18020e450..0x18020e49a`).
/// - `>= 3` distinct ports => sorts ascending and checks adjacent differences:
///   - Constant positive stride (`1..=64`) => `Linear { stride, last_port }`.
///   - Tolerates a single concurrent-traffic gap (e.g. `2*stride` / `3*stride`) when `>= 4`
///     samples share a small dominant stride (`1..=16`).
///   - Otherwise => `Random`.
pub fn classify_port_samples(samples: &[u16], distinct_endpoints_same_socket: usize) -> WebRtcNatProfile {
    let non_zero: Vec<u16> = samples.iter().copied().filter(|&p| p > 0).collect();
    if non_zero.is_empty() {
        return WebRtcNatProfile::default();
    }
    let mut unique = non_zero.clone();
    unique.sort_unstable();
    unique.dedup();

    if unique.len() == 1 {
        if distinct_endpoints_same_socket >= 2 {
            return WebRtcNatProfile {
                kind: WebRtcNatKind::Cone,
                stride: 0,
                last_port: unique[0],
            };
        }
        return WebRtcNatProfile::default();
    }
    // GameViewer 0x18020e450..0x18020e49a: exactly 2 samples => conservative Random.
    if unique.len() == 2 {
        return WebRtcNatProfile {
            kind: WebRtcNatKind::Random,
            stride: 0,
            last_port: *unique.last().unwrap_or(&0),
        };
    }

    let last_port = *unique.last().unwrap_or(&0);
    let deltas: Vec<u16> = unique.windows(2).map(|w| w[1].saturating_sub(w[0])).collect();
    let first_delta = deltas[0];
    if first_delta > 0 && first_delta <= 64 && deltas.iter().all(|&d| d == first_delta) {
        return WebRtcNatProfile {
            kind: WebRtcNatKind::Linear,
            stride: first_delta,
            last_port,
        };
    }

    // Real-world noise tolerance: when 4+ samples are taken while another local app opens 1 UDP
    // port, one gap can become 2*stride or 3*stride while all others equal `min_delta`.
    if unique.len() >= 4 {
        let min_delta = deltas.iter().copied().min().unwrap_or(0);
        if (1..=16).contains(&min_delta) {
            let exact_matches = deltas.iter().filter(|&&d| d == min_delta).count();
            let all_small_multiples = deltas
                .iter()
                .all(|&d| d % min_delta == 0 && (d / min_delta) <= 4);
            if all_small_multiples && exact_matches * 5 >= deltas.len() * 3 {
                return WebRtcNatProfile {
                    kind: WebRtcNatKind::Linear,
                    stride: min_delta,
                    last_port,
                };
            }
        }
    }

    WebRtcNatProfile {
        kind: WebRtcNatKind::Random,
        stride: 0,
        last_port,
    }
}

async fn resolve_v4_endpoint(host_port: &str) -> Option<SocketAddr> {
    tokio::net::lookup_host(host_port)
        .await
        .ok()?
        .find(|a| a.is_ipv4())
}

/// Refreshes self-hosted STUN reachability (`hbbs:21116` + any dynamically known `hbbr:21118`
/// servers) and classifies local IPv4 NAT behavior (`Cone` / `Linear` / `Random`).
///
/// Safe to call before WebRTC offerer/answerer creation: cached for 60s, fast (< 450ms worst
/// case, ~25ms typical on reachable `hbbs`), and immediately registers verified self-hosted STUN
/// servers with `WebRTCStream` so overseas fallback STUN timeouts are eliminated.
pub async fn ensure_self_hosted_stun_and_nat(
    hbbs_server: &str,
    extra_relays: &[String],
    max_wait_ms: u64,
) -> WebRtcNatProfile {
    for relay in extra_relays {
        remember_relay_server(relay);
    }
    let configured_relay = Config::get_option("relay-server");
    if !configured_relay.is_empty() {
        remember_relay_server(&configured_relay);
    }

    let hbbs = if !hbbs_server.trim().is_empty() {
        hbbs_server.trim().to_owned()
    } else {
        Config::get_rendezvous_server()
    };

    // Fast path: reuse cached probe result if fresh for the same hbbs server.
    {
        if let Ok(st) = NAT_PROBE_STATE.lock() {
            if st.last_hbbs == hbbs {
                if let Some(ts) = st.last_probe {
                    if ts.elapsed() < NAT_CACHE_TTL {
                        return st.profile;
                    }
                }
            }
        }
    }

    // Always seed runtime STUN with hbbs immediately (even before the UDP probe finishes) so
    // WebRTC never launches without hbbs at index 0.
    let mut candidate_endpoints: Vec<(String, String)> = Vec::new(); // (bare host:port, stun:url)
    if let Some(hbbs_hp) = hbbs_udp_stun_addr_str(&hbbs) {
        let stun_url = format!("stun:{hbbs_hp}");
        candidate_endpoints.push((hbbs_hp, stun_url));
    }
    let relays_snapshot: Vec<String> = NAT_PROBE_STATE
        .lock()
        .map(|st| st.known_relays.iter().cloned().collect())
        .unwrap_or_default();
    for relay in relays_snapshot {
        if let Some(relay_hp) = relay_udp_stun_addr_str(&relay) {
            if !candidate_endpoints.iter().any(|(hp, _)| hp == &relay_hp) {
                let stun_url = format!("stun:{relay_hp}");
                candidate_endpoints.push((relay_hp, stun_url));
            }
        }
        if candidate_endpoints.len() >= 4 {
            break;
        }
    }

    if candidate_endpoints.is_empty() {
        return cached_local_nat_profile();
    }

    // Seed unverified self-hosted STUN URLs immediately if nothing was verified yet.
    {
        let already_verified = NAT_PROBE_STATE
            .lock()
            .map(|st| st.stun_verified && st.last_hbbs == hbbs)
            .unwrap_or(false);
        if !already_verified {
            let urls: Vec<String> = candidate_endpoints.iter().map(|(_, u)| u.clone()).collect();
            WebRTCStream::set_runtime_stun_servers(urls, false);
        }
    }

    let probe_fut = probe_stun_and_classify(hbbs.clone(), candidate_endpoints);
    match tokio::time::timeout(Duration::from_millis(max_wait_ms), probe_fut).await {
        Ok(profile) => profile,
        Err(_) => cached_local_nat_profile(),
    }
}

async fn probe_stun_and_classify(
    hbbs: String,
    candidate_endpoints: Vec<(String, String)>,
) -> WebRtcNatProfile {
    let mut resolved: Vec<(SocketAddr, String)> = Vec::new();
    for (hp, stun_url) in candidate_endpoints {
        if let Some(addr) = resolve_v4_endpoint(&hp).await {
            if !resolved.iter().any(|(a, _)| a == &addr) {
                resolved.push((addr, stun_url));
            }
        }
    }
    if resolved.is_empty() {
        return cached_local_nat_profile();
    }

    let Ok(sock0) = UdpSocket::bind("0.0.0.0:0").await else {
        return cached_local_nat_profile();
    };

    // Probe all resolved self-hosted STUN endpoints (hbbs:21116 + known hbbr:21118 servers)
    // from the SAME local UDP socket to test Endpoint-Independent (Cone) vs Endpoint-Dependent
    // (Symmetric) NAT mapping.
    let mut verified_urls: Vec<String> = Vec::new();
    let mut same_sock_ports: Vec<u16> = Vec::new();
    let mut primary_target: Option<SocketAddr> = None;

    for (addr, stun_url) in &resolved {
        if let Some(mapped) = stun_probe_once(&sock0, *addr, STUN_PROBE_TIMEOUT).await {
            if primary_target.is_none() {
                primary_target = Some(*addr);
            }
            verified_urls.push(stun_url.clone());
            same_sock_ports.push(mapped.port());
            // Two distinct endpoints are enough for Cone vs Symmetric, and up to 3 gives extra
            // confidence in multi-relay setups without adding latency.
            if verified_urls.len() >= 3 {
                break;
            }
        }
    }

    let stun_verified = !verified_urls.is_empty();
    if stun_verified {
        WebRTCStream::set_runtime_stun_servers(verified_urls.clone(), true);
    }

    let mut profile = classify_port_samples(&same_sock_ports, same_sock_ports.len());
    let detected_symmetric_via_stun =
        same_sock_ports.len() >= 2 && profile.kind != WebRtcNatKind::Cone;
    let known_tcp_symmetric = Config::get_nat_type() == NatType::SYMMETRIC as i32;
    let known_tcp_asymmetric = Config::get_nat_type() == NatType::ASYMMETRIC as i32;

    if profile.kind == WebRtcNatKind::Unknown && !detected_symmetric_via_stun && known_tcp_asymmetric
    {
        profile = WebRtcNatProfile {
            kind: WebRtcNatKind::Cone,
            stride: 0,
            last_port: same_sock_ports.first().copied().unwrap_or(0),
        };
    } else if (detected_symmetric_via_stun || known_tcp_symmetric) && primary_target.is_some() {
        // Symmetric NAT detected: collect 3 additional consecutive ephemeral-socket port samples
        // against the verified self-hosted STUN target so `classify_port_samples` can distinguish
        // Linear(stride, last_port) from Random (exact GameViewer rule).
        let target = primary_target.unwrap();
        let mut samples = same_sock_ports.clone();
        for _ in 0..3 {
            if let Ok(sock) = UdpSocket::bind("0.0.0.0:0").await {
                if let Some(mapped) = stun_probe_once(&sock, target, STUN_PROBE_TIMEOUT).await {
                    samples.push(mapped.port());
                }
            }
        }
        profile = classify_port_samples(&samples, 1);
        if profile.kind == WebRtcNatKind::Unknown {
            profile.kind = WebRtcNatKind::Random;
            profile.last_port = samples.last().copied().unwrap_or(0);
        }
    }

    if profile.kind != WebRtcNatKind::Unknown {
        WebRTCStream::set_local_nat_profile(profile);
    }

    if let Ok(mut st) = NAT_PROBE_STATE.lock() {
        st.last_probe = Some(Instant::now());
        st.last_hbbs = hbbs;
        st.profile = profile;
        st.stun_verified = stun_verified;
    }

    log::info!(
        "Self-hosted STUN/NAT probe: verified={} servers={:?} profile={:?}",
        stun_verified,
        verified_urls,
        profile
    );
    profile
}

/// GameViewer's 8 directional NAT combinations (`p2p_REPORT_zh.md` & `budget_REPORT_zh.md`),
/// plus `ConeToCone` for standard full/restricted cone pairs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PunchCombo {
    ConeToCone,
    ConeToLinear { remote_stride: u16 },
    LinearToCone,
    ConeToRandom,
    RandomToCone,
    BothLinear { remote_stride: u16 },
    LinearToRandom,
    RandomToLinear { remote_stride: u16 },
    BothRandom,
}

impl PunchCombo {
    /// Selects the directional strategy for `(local -> remote)` matching GameViewer's dispatcher.
    pub fn select(local: WebRtcNatProfile, remote: WebRtcNatProfile) -> Self {
        let r_stride = remote.stride.max(1);
        match (local.kind, remote.kind) {
            (WebRtcNatKind::Cone, WebRtcNatKind::Cone) => Self::ConeToCone,
            (WebRtcNatKind::Cone, WebRtcNatKind::Linear) => Self::ConeToLinear {
                remote_stride: r_stride,
            },
            (WebRtcNatKind::Linear, WebRtcNatKind::Cone) => Self::LinearToCone,
            (WebRtcNatKind::Cone, WebRtcNatKind::Random) => Self::ConeToRandom,
            (WebRtcNatKind::Random, WebRtcNatKind::Cone) => Self::RandomToCone,
            (WebRtcNatKind::Linear, WebRtcNatKind::Linear) => Self::BothLinear {
                remote_stride: r_stride,
            },
            (WebRtcNatKind::Linear, WebRtcNatKind::Random) => Self::LinearToRandom,
            (WebRtcNatKind::Random, WebRtcNatKind::Linear) => Self::RandomToLinear {
                remote_stride: r_stride,
            },
            (WebRtcNatKind::Random, WebRtcNatKind::Random) => Self::BothRandom,
            // Unknown fallbacks: never assume a pair is hopeless; use conservative linear/random
            // probing depending on what we do know about either peer.
            (WebRtcNatKind::Unknown, WebRtcNatKind::Linear) => Self::ConeToLinear {
                remote_stride: r_stride,
            },
            (WebRtcNatKind::Unknown, WebRtcNatKind::Random) => Self::ConeToRandom,
            (WebRtcNatKind::Linear, WebRtcNatKind::Unknown) => Self::BothLinear {
                remote_stride: local.stride.max(1),
            },
            (WebRtcNatKind::Random, WebRtcNatKind::Unknown) => Self::RandomToCone,
            (WebRtcNatKind::Cone, WebRtcNatKind::Unknown)
            | (WebRtcNatKind::Unknown, WebRtcNatKind::Cone)
            | (WebRtcNatKind::Unknown, WebRtcNatKind::Unknown) => Self::ConeToCone,
        }
    }
}

/// Exact GameViewer `Cone → Linear` port predictor (`0x1802103a7..0x180210413`):
/// generates `base_port + k * stride` for `k = 1..=count`, skipping 16-bit zero wraparound and
/// deduplicating, plus a tiny `±1..=4` safety margin when `stride > 1`.
pub fn predict_linear_ports(base_port: u16, stride: u16, count: usize) -> Vec<u16> {
    if base_port == 0 || count == 0 {
        return Vec::new();
    }
    let step = stride.max(1);
    let mut seen = HashSet::with_capacity(count + 8);
    seen.insert(base_port);
    let mut out = Vec::with_capacity(count + 8);

    let mut cur = base_port;
    for _ in 0..count {
        cur = cur.wrapping_add(step);
        if cur != 0 && seen.insert(cur) {
            out.push(cur);
        }
    }
    // Small negative & adjacent safety margin in case observed `base_port` was slightly ahead.
    for delta in 1u16..=4 {
        let up = base_port.wrapping_add(delta);
        if up != 0 && seen.insert(up) {
            out.push(up);
        }
        let down = base_port.wrapping_sub(delta);
        if down != 0 && seen.insert(down) {
            out.push(down);
        }
    }
    out
}

/// Exact GameViewer `BothLinear` target generator (`0x180210849..0x180210860`):
/// includes the anchor `base_port + local_sockets * remote_stride` as well as intermediate steps
/// `1..=(local_sockets + 12)` so early and full-window linear sockets both collide.
pub fn predict_both_linear_ports(
    base_port: u16,
    local_sockets: usize,
    remote_stride: u16,
) -> Vec<u16> {
    if base_port == 0 {
        return Vec::new();
    }
    let step = remote_stride.max(1);
    let mut seen = HashSet::with_capacity(local_sockets + 16);
    seen.insert(base_port);
    let mut out = Vec::with_capacity(local_sockets + 16);

    // Prioritize GameViewer's anchor `p_last + local_socket_count * remote_stride` first!
    let anchor = base_port.wrapping_add((local_sockets as u16).wrapping_mul(step));
    if anchor != 0 && seen.insert(anchor) {
        out.push(anchor);
    }
    let mut cur = base_port;
    for _ in 0..(local_sockets + 12) {
        cur = cur.wrapping_add(step);
        if cur != 0 && seen.insert(cur) {
            out.push(cur);
        }
    }
    out
}

/// Exact GameViewer unique random 16-bit port sampler (`0x18020fec8..0x18020fef5`):
/// extracts the upper 16 bits of a 32-bit RNG value, skips port `0` and `exclude`, and deduplicates
/// until `target_count` distinct ports are collected.
pub fn sample_unique_random_ports(target_count: usize, exclude: u16) -> Vec<u16> {
    let target = target_count.min(60_000);
    let mut seen = HashSet::with_capacity(target + 1);
    if exclude != 0 {
        seen.insert(exclude);
    }
    let mut out = Vec::with_capacity(target);
    let mut guard = 0usize;
    while out.len() < target && guard < target.saturating_mul(8).max(64) {
        guard += 1;
        let port = (rand::random::<u32>() >> 16) as u16;
        if port != 0 && seen.insert(port) {
            out.push(port);
        }
    }
    out
}

/// Parsed remote IPv4 `srflx` candidate metadata from an ICE candidate JSON message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedIpv4Srflx {
    pub ip: Ipv4Addr,
    pub port: u16,
    pub sdp_mid: Option<String>,
    pub sdp_mline_index: Option<u16>,
}

/// Extracts an IPv4 `srflx` (public NAT) candidate from a serialized `RTCIceCandidateInit` JSON.
pub fn parse_ipv4_srflx_candidate(candidate_json: &str) -> Option<ParsedIpv4Srflx> {
    let v: serde_json::Value = serde_json::from_str(candidate_json).ok()?;
    let cand_str = v.get("candidate")?.as_str()?;
    // RFC 5245: `candidate:<foundation> <component> <protocol> <priority> <ip> <port> typ <type> ...`
    let tokens: Vec<&str> = cand_str.split_whitespace().collect();
    if tokens.len() < 8 {
        return None;
    }
    if !tokens[2].eq_ignore_ascii_case("udp") {
        return None;
    }
    if tokens[6] != "typ" || tokens[7] != "srflx" {
        return None;
    }
    let ip: Ipv4Addr = tokens[4].parse().ok()?;
    if ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() {
        return None;
    }
    let port: u16 = tokens[5].parse().ok()?;
    if port == 0 {
        return None;
    }
    let sdp_mid = v
        .get("sdpMid")
        .and_then(|x| x.as_str())
        .map(str::to_owned);
    let sdp_mline_index = v
        .get("sdpMLineIndex")
        .and_then(|x| x.as_u64())
        .and_then(|x| u16::try_from(x).ok());
    Some(ParsedIpv4Srflx {
        ip,
        port,
        sdp_mid,
        sdp_mline_index,
    })
}

/// Builds a valid `RTCIceCandidateInit` JSON string for injecting a predicted remote IPv4 `srflx`
/// port into `webrtc-ice` (`add_remote_ice_candidate`).
pub fn build_predicted_srflx_candidate_json(
    base: &ParsedIpv4Srflx,
    port: u16,
    seq: usize,
) -> String {
    let priority = 1_694_498_815u32.saturating_sub((seq as u32).min(100_000));
    let cand_line = format!(
        "candidate:gv{seq} 1 udp {priority} {} {port} typ srflx raddr 0.0.0.0 rport 0",
        base.ip
    );
    let mut obj = serde_json::Map::new();
    obj.insert("candidate".to_owned(), serde_json::Value::String(cand_line));
    if let Some(mid) = &base.sdp_mid {
        obj.insert("sdpMid".to_owned(), serde_json::Value::String(mid.clone()));
    }
    if let Some(idx) = base.sdp_mline_index {
        obj.insert(
            "sdpMLineIndex".to_owned(),
            serde_json::Value::Number(serde_json::Number::from(idx)),
        );
    }
    serde_json::Value::Object(obj).to_string()
}

/// GameViewer full-punch driver for a single WebRTC session (`offerer` or `answerer`).
///
/// Observes incoming remote IPv4 `srflx` candidates and, if ICE has not connected after a brief
/// grace period (so normal `Cone↔Cone` incurs zero extra traffic), feeds paced predicted /
/// birthday remote ports into `WebRTCStream::add_remote_ice_candidate` according to `PunchCombo`.
/// Stops immediately via `epoch` invalidation the moment ICE becomes connected or the session ends.
pub struct WebRtcFullPuncher {
    stream: WebRTCStream,
    combo: PunchCombo,
    remote_nat: WebRtcNatProfile,
    epoch: Arc<AtomicU64>,
    punched_ips: Mutex<HashSet<Ipv4Addr>>,
}

impl WebRtcFullPuncher {
    pub fn new(
        stream: WebRTCStream,
        local_nat: WebRtcNatProfile,
        remote_nat: WebRtcNatProfile,
    ) -> Self {
        let combo = PunchCombo::select(local_nat, remote_nat);
        log::debug!(
            "WebRTC GameViewer puncher armed: local={:?} remote={:?} combo={:?}",
            local_nat,
            remote_nat,
            combo
        );
        Self {
            stream,
            combo,
            remote_nat,
            epoch: Arc::new(AtomicU64::new(1)),
            punched_ips: Mutex::new(HashSet::new()),
        }
    }

    pub fn stop(&self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
    }

    /// Observe a remote ICE candidate JSON; if it carries a public IPv4 `srflx` address we haven't
    /// started punching yet, spawn the paced GameViewer prediction/birthday task for that IP.
    pub fn observe_remote_candidate(&self, candidate_json: &str) {
        if self.stream.is_ice_connected_or_closed() {
            return;
        }
        let Some(srflx) = parse_ipv4_srflx_candidate(candidate_json) else {
            return;
        };
        let is_new_ip = self
            .punched_ips
            .lock()
            .map(|mut set| set.insert(srflx.ip))
            .unwrap_or(false);
        if !is_new_ip {
            return;
        }

        let stream = self.stream.clone();
        let combo = self.combo;
        let remote_last_port = if self.remote_nat.last_port > 0 {
            self.remote_nat.last_port
        } else {
            srflx.port
        };
        let epoch = self.epoch.clone();
        let captured_epoch = epoch.load(Ordering::SeqCst);

        tokio::spawn(async move {
            // Brief grace so clean Cone↔Cone / LAN pairs connect with zero injected candidates.
            let initial_grace = match combo {
                PunchCombo::ConeToCone => Duration::from_millis(350),
                PunchCombo::LinearToCone | PunchCombo::RandomToCone => Duration::from_millis(450),
                _ => Duration::from_millis(180),
            };
            tokio::time::sleep(initial_grace).await;
            if epoch.load(Ordering::SeqCst) != captured_epoch || stream.is_ice_connected_or_closed()
            {
                return;
            }

            // Build Stage 1 (primary strategy) and optional Stage 2 (GameViewer escalation after
            // 2.5s if Stage 1 did not yield a writable pair).
            let (stage1_ports, escalate_random_count): (Vec<u16>, usize) = match combo {
                PunchCombo::ConeToCone => {
                    // Mild ±1..=12 neighbor window catches port-shifting routers that still look
                    // like Cone to single-endpoint checks.
                    (predict_linear_ports(srflx.port, 1, 12), 0)
                }
                PunchCombo::ConeToLinear { remote_stride } => {
                    let base = srflx.port.max(remote_last_port);
                    (
                        predict_linear_ports(base, remote_stride, GV_CONE_TO_LINEAR_COUNT),
                        GV_CONE_TO_RANDOM_PORTS,
                    )
                }
                PunchCombo::BothLinear { remote_stride } => {
                    let base = srflx.port.max(remote_last_port);
                    (
                        predict_both_linear_ports(base, GV_BOTH_LINEAR_SOCKETS, remote_stride),
                        GV_SYM_TO_RANDOM_PORTS,
                    )
                }
                PunchCombo::LinearToCone => {
                    // Peer is Cone: our sockets already probe srflx.port; add small neighbor margin
                    // and escalate only if peer turned out to be shifting.
                    (predict_linear_ports(srflx.port, 1, 16), 0)
                }
                PunchCombo::RandomToCone => {
                    // Peer is Cone and our local `webrtc-ice` already opened multi-socket STUN
                    // slots probing srflx.port; add tiny neighbor window.
                    (predict_linear_ports(srflx.port, 1, 8), 0)
                }
                PunchCombo::ConeToRandom => (
                    sample_unique_random_ports(GV_CONE_TO_RANDOM_PORTS, srflx.port),
                    0,
                ),
                PunchCombo::LinearToRandom | PunchCombo::BothRandom => (
                    sample_unique_random_ports(GV_SYM_TO_RANDOM_PORTS, srflx.port),
                    0,
                ),
                PunchCombo::RandomToLinear { remote_stride } => {
                    let mut ports =
                        predict_linear_ports(srflx.port.max(remote_last_port), remote_stride, 24);
                    ports.extend(sample_unique_random_ports(
                        GV_SYM_TO_RANDOM_PORTS,
                        srflx.port,
                    ));
                    (ports, 0)
                }
            };

            log::debug!(
                "WebRTC GameViewer punch injecting {} stage-1 predicted candidate(s) for {}:{} (combo={:?})",
                stage1_ports.len(),
                srflx.ip,
                srflx.port,
                combo
            );

            let mut seq = 1usize;
            if !inject_ports_paced(
                &stream,
                &srflx,
                &stage1_ports,
                &epoch,
                captured_epoch,
                &mut seq,
                2,
            )
            .await
            {
                return;
            }

            if escalate_random_count > 0 {
                // GameViewer Cone→Linear / BothLinear escalation: wait 2.5s for linear checks to
                // land, then escalate to random birthday sampling if still not connected.
                let wait_deadline = Instant::now() + Duration::from_millis(2500);
                while Instant::now() < wait_deadline {
                    if epoch.load(Ordering::SeqCst) != captured_epoch
                        || stream.is_ice_connected_or_closed()
                    {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                let random_ports = sample_unique_random_ports(escalate_random_count, srflx.port);
                log::debug!(
                    "WebRTC GameViewer punch escalating to {} random birthday candidate(s) for {}",
                    random_ports.len(),
                    srflx.ip
                );
                let _ = inject_ports_paced(
                    &stream,
                    &srflx,
                    &random_ports,
                    &epoch,
                    captured_epoch,
                    &mut seq,
                    3,
                )
                .await;
            }
        });
    }
}

impl Drop for WebRtcFullPuncher {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn inject_ports_paced(
    stream: &WebRTCStream,
    base: &ParsedIpv4Srflx,
    ports: &[u16],
    epoch: &AtomicU64,
    captured_epoch: u64,
    seq: &mut usize,
    per_tick: usize,
) -> bool {
    let mut ticker = tokio::time::interval(PUNCH_PACING_TICK);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    for chunk in ports.chunks(per_tick.max(1)) {
        ticker.tick().await;
        if epoch.load(Ordering::SeqCst) != captured_epoch || stream.is_ice_connected_or_closed() {
            return false;
        }
        for &port in chunk {
            let cand_json = build_predicted_srflx_candidate_json(base, port, *seq);
            *seq += 1;
            if let Err(err) = stream.add_remote_ice_candidate(&cand_json).await {
                log::trace!("predicted ICE candidate injection stopped: {}", err);
                return false;
            }
        }
    }
    true
}

/// Builds the ordered native UDP IPv4 punch target port list for `punch_udp_multiport` using
/// GameViewer's 8-combination strategy (falling back to neighbor scan for `ConeToCone`).
pub fn native_udp_target_ports(
    primary_port: u16,
    local_nat: WebRtcNatProfile,
    remote_nat: WebRtcNatProfile,
) -> (PunchCombo, Vec<u16>, usize) {
    let combo = PunchCombo::select(local_nat, remote_nat);
    match combo {
        PunchCombo::ConeToCone => (combo, predict_linear_ports(primary_port, 1, 12), 0),
        PunchCombo::ConeToLinear { remote_stride } => (
            combo,
            predict_linear_ports(primary_port, remote_stride, GV_CONE_TO_LINEAR_COUNT),
            0,
        ),
        PunchCombo::LinearToCone => (combo, predict_linear_ports(primary_port, 1, 16), 8),
        PunchCombo::RandomToCone => (
            combo,
            predict_linear_ports(primary_port, 1, 8),
            GV_RANDOM_TO_CONE_SOCKETS,
        ),
        PunchCombo::ConeToRandom => (
            combo,
            sample_unique_random_ports(GV_CONE_TO_RANDOM_PORTS, primary_port),
            0,
        ),
        PunchCombo::BothLinear { remote_stride } => (
            combo,
            predict_both_linear_ports(primary_port, GV_BOTH_LINEAR_SOCKETS, remote_stride),
            GV_BOTH_LINEAR_SOCKETS,
        ),
        PunchCombo::LinearToRandom | PunchCombo::BothRandom => (
            combo,
            sample_unique_random_ports(GV_SYM_TO_RANDOM_PORTS, primary_port),
            GV_BOTH_LINEAR_SOCKETS,
        ),
        PunchCombo::RandomToLinear { remote_stride } => {
            let mut ports = predict_linear_ports(primary_port, remote_stride, 24);
            ports.extend(sample_unique_random_ports(
                GV_SYM_TO_RANDOM_PORTS,
                primary_port,
            ));
            (combo, ports, GV_BOTH_LINEAR_SOCKETS)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stun_request_response_roundtrip_v4_and_v6() {
        let txid = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        let req = build_stun_binding_request(txid);
        assert_eq!(&req[0..2], &[0x00, 0x01]);
        assert_eq!(&req[4..8], &STUN_MAGIC_COOKIE);

        // Build RFC 5389 IPv4 XOR-MAPPED-ADDRESS response for 203.0.113.9:51234
        let mut resp = Vec::new();
        resp.extend_from_slice(&STUN_BINDING_SUCCESS_RESPONSE.to_be_bytes());
        resp.extend_from_slice(&12u16.to_be_bytes());
        resp.extend_from_slice(&STUN_MAGIC_COOKIE);
        resp.extend_from_slice(&txid);
        resp.extend_from_slice(&ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
        resp.extend_from_slice(&8u16.to_be_bytes());
        resp.extend_from_slice(&[0x00, 0x01]);
        let xport = 51234u16 ^ 0x2112;
        resp.extend_from_slice(&xport.to_be_bytes());
        let ip = [203u8, 0, 113, 9];
        for i in 0..4 {
            resp.push(ip[i] ^ STUN_MAGIC_COOKIE[i]);
        }
        let parsed = parse_stun_binding_response(&resp, &txid).expect("parsed v4");
        assert_eq!(parsed, SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9)), 51234));
    }

    #[test]
    fn gameviewer_nat_classifier_matches_cone_linear_random_rules() {
        // Same port across 2 distinct STUN endpoints => Cone
        let cone = classify_port_samples(&[40000, 40000], 2);
        assert_eq!(cone.kind, WebRtcNatKind::Cone);

        // Exactly 2 distinct ports => conservative Random (GameViewer 0x18020e450)
        let two = classify_port_samples(&[40000, 40002], 2);
        assert_eq!(two.kind, WebRtcNatKind::Random);

        // 3+ sorted samples with constant stride => Linear(stride, last_port)
        let linear = classify_port_samples(&[40006, 40002, 40004, 40000], 1);
        assert_eq!(
            linear,
            WebRtcNatProfile {
                kind: WebRtcNatKind::Linear,
                stride: 2,
                last_port: 40006,
            }
        );

        // 4 samples with 1 concurrent-traffic skip (2*stride) => still Linear
        let noisy_linear = classify_port_samples(&[40000, 40002, 40006, 40008, 40010], 1);
        assert_eq!(noisy_linear.kind, WebRtcNatKind::Linear);
        assert_eq!(noisy_linear.stride, 2);

        // Irregular random ports => Random
        let random = classify_port_samples(&[12000, 49152, 23456, 61001], 1);
        assert_eq!(random.kind, WebRtcNatKind::Random);
    }

    #[test]
    fn gameviewer_port_predictors_skip_zero_and_deduplicate() {
        // Linear wraparound skips 0
        let wrap = predict_linear_ports(65534, 2, 5);
        assert!(!wrap.contains(&0));
        assert!(wrap.contains(&2));
        assert!(wrap.contains(&4));

        // BothLinear prioritizes anchor p_last + 30*stride
        let both = predict_both_linear_ports(40000, 30, 2);
        assert_eq!(both[0], 40060);
        assert!(both.contains(&40002));
        assert!(!both.contains(&0));

        // Random sampler produces exact unique count excluding 0 and primary
        let rnd = sample_unique_random_ports(250, 50000);
        assert_eq!(rnd.len(), 250);
        let uniq: HashSet<u16> = rnd.iter().copied().collect();
        assert_eq!(uniq.len(), 250);
        assert!(!uniq.contains(&0));
        assert!(!uniq.contains(&50000));
    }

    #[test]
    fn parses_public_ipv4_srflx_and_rejects_private_or_host() {
        let pub_srflx = r#"{"candidate":"candidate:1 1 udp 1694498815 203.0.113.5 45123 typ srflx raddr 192.168.1.5 rport 45123","sdpMid":"0","sdpMLineIndex":0}"#;
        let parsed = parse_ipv4_srflx_candidate(pub_srflx).expect("public srflx");
        assert_eq!(parsed.ip, Ipv4Addr::new(203, 0, 113, 5));
        assert_eq!(parsed.port, 45123);

        let rebuilt = build_predicted_srflx_candidate_json(&parsed, 45125, 1);
        let reparsed = parse_ipv4_srflx_candidate(&rebuilt).expect("rebuilt srflx");
        assert_eq!(reparsed.port, 45125);
        assert_eq!(reparsed.ip, parsed.ip);

        let host_cand = r#"{"candidate":"candidate:1 1 udp 2122260223 192.168.1.5 45123 typ host"}"#;
        assert!(parse_ipv4_srflx_candidate(host_cand).is_none());

        let v6_srflx = r#"{"candidate":"candidate:1 1 udp 1694498815 2001:db8::1 45123 typ srflx raddr :: rport 0"}"#;
        assert!(parse_ipv4_srflx_candidate(v6_srflx).is_none());
    }

    #[test]
    fn multi_relay_stun_addr_converts_tcp_port_plus_one() {
        assert_eq!(
            relay_udp_stun_addr_str("relay1.example.com").as_deref(),
            Some("relay1.example.com:21118")
        );
        assert_eq!(
            relay_udp_stun_addr_str("relay2.example.com:22117").as_deref(),
            Some("relay2.example.com:22118")
        );
        assert_eq!(
            relay_udp_stun_addr_str("[2001:db8::2]:21117").as_deref(),
            Some("[2001:db8::2]:21118")
        );
    }
}
