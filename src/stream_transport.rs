use hbb_common::{
    anyhow::{bail, Result},
    bytes::Bytes,
};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    time::{Duration, Instant},
};

/// Largest encoded media datagram, including the media packet header. This keeps one
/// datagram inside the 1200-byte IPv6 minimum MTU after QUIC and UDP overhead.
pub const MEDIA_DATAGRAM_MAX: usize = 1200;
pub const MEDIA_PACKET_MAGIC: &[u8; 4] = b"RDM1";
pub const MEDIA_PACKET_HEADER: usize = 40;
pub const MEDIA_FRAGMENT_PAYLOAD_MAX: usize = MEDIA_DATAGRAM_MAX - MEDIA_PACKET_HEADER;
pub const MEDIA_FLAG_KEYFRAME: u16 = 1 << 0;
pub const MEDIA_FLAG_FEC_PRESENT: u16 = 1 << 1;
pub const MEDIA_FLAG_FEC_PARITY: u16 = 1 << 2;
/// Marks a parity packet encoded with GF(2^8) Cauchy Reed-Solomon (`fec_parity_index`,
/// `fec_parity_count` carried in header bytes 38..40). When unset, legacy single-parity XOR applies.
pub const MEDIA_FLAG_FEC_RS: u16 = 1 << 3;
/// Marks a sender that strictly increments `generation` and resets per-display `frame_id` to `1`
/// on every reliable keyframe, allowing immediate rejection of late previous-GOP datagrams.
pub const MEDIA_FLAG_GOP_GEN: u16 = 1 << 4;
pub const MEDIA_FEC_DEFAULT_GROUP: usize = 8;
const MEDIA_COMPLETED_CACHE_MAX: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportKind {
    QuicDirect,
    QuicRelay,
    KcpDirect,
    KcpRelay,
    WebRtc,
    WebSocket,
    TcpRelay,
    Tcp,
}

impl TransportKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::QuicDirect => "QUIC",
            Self::QuicRelay => "QUIC relay",
            Self::KcpDirect => "KCP",
            Self::KcpRelay => "Relay UDP",
            Self::WebRtc => "WebRTC",
            Self::WebSocket => "WebSocket",
            Self::TcpRelay => "Relay",
            Self::Tcp => "TCP",
        }
    }

    pub const fn is_direct(self) -> bool {
        matches!(
            self,
            Self::QuicDirect | Self::KcpDirect | Self::WebRtc | Self::Tcp
        )
    }

    pub const fn is_udp(self) -> bool {
        matches!(
            self,
            Self::QuicDirect | Self::QuicRelay | Self::KcpDirect | Self::KcpRelay
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IpFamily {
    V4,
    V6,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PathMode {
    #[default]
    Auto,
    P2pOnly,
    LanOnly,
    RelayOnly,
    ForceRelay,
}

impl PathMode {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "p2p" | "p2p-only" | "direct" => Self::P2pOnly,
            "lan" | "lan-only" => Self::LanOnly,
            "relay" | "relay-only" => Self::RelayOnly,
            "force-relay" | "forcerelay" | "force_relay" => Self::ForceRelay,
            _ => Self::Auto,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::P2pOnly => "p2p",
            Self::LanOnly => "lan",
            Self::RelayOnly => "relay",
            Self::ForceRelay => "force-relay",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IpPreference {
    #[default]
    Auto,
    V4Only,
    V6Only,
}

impl IpPreference {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ipv4" | "v4" | "4" => Self::V4Only,
            "ipv6" | "v6" | "6" => Self::V6Only,
            _ => Self::Auto,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::V4Only => "ipv4",
            Self::V6Only => "ipv6",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProtocolPreference {
    #[default]
    Native,
    Auto,
    Quic,
    QuicRelay,
    Kcp,
    KcpRelay,
    WebRtc,
    WebSocket,
    Tcp,
}

impl ProtocolPreference {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Self::Auto,
            "quic" => Self::Quic,
            "quic-relay" | "quic_relay" => Self::QuicRelay,
            "kcp" => Self::Kcp,
            "kcp-relay" | "kcp_relay" | "udp-relay" | "udp_relay" => Self::KcpRelay,
            "webrtc" => Self::WebRtc,
            "ws" | "websocket" => Self::WebSocket,
            "tcp" | "traditional" => Self::Tcp,
            _ => Self::Native,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Auto => "auto",
            Self::Quic => "quic",
            Self::QuicRelay => "quic-relay",
            Self::Kcp => "kcp",
            Self::KcpRelay => "kcp-relay",
            Self::WebRtc => "webrtc",
            Self::WebSocket => "ws",
            Self::Tcp => "tcp",
        }
    }
}

/// Structured per-connection transport selection policy supporting orthogonal control over
/// route path (Auto / P2P / LAN / Relay / ForceRelay), IP family (Auto / IPv4 / IPv6),
/// and wire protocol (Auto / QUIC / KCP / WebRTC / WS / TCP).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransportPolicy {
    pub path: PathMode,
    pub ip: IpPreference,
    pub protocol: ProtocolPreference,
}

impl TransportPolicy {
    pub fn from_global() -> Self {
        let path_raw = config_string("stream-path-mode");
        let ip_raw = config_string("stream-ip-family");
        let proto_raw = stream_transport_pref();
        Self {
            path: PathMode::parse(&path_raw),
            ip: IpPreference::parse(&ip_raw),
            protocol: ProtocolPreference::parse(&proto_raw),
        }
    }

    pub fn from_peer_and_global(
        peer_path: &str,
        peer_ip: &str,
        peer_proto: &str,
        force_relay_flag: bool,
    ) -> Self {
        let mut policy = Self::from_global();
        if !peer_path.trim().is_empty() {
            policy.path = PathMode::parse(peer_path);
        }
        if !peer_ip.trim().is_empty() {
            policy.ip = IpPreference::parse(peer_ip);
        }
        if !peer_proto.trim().is_empty() {
            policy.protocol = ProtocolPreference::parse(peer_proto);
        }
        // Peer-card "Always connect via relay" (`force-always-relay`), `id/r`, and the
        // reconnect dialog's "Connect via relay" button MUST override P2P/LAN-only during
        // initial connect so an operator can never be permanently locked out of an
        // unattended server. Live hot-switching after connect uses `HotSwitchInterface`
        // with its own explicit `TransportPolicy`, so post-connect P2P switching stays free.
        if force_relay_flag {
            policy.path = PathMode::ForceRelay;
        }
        if matches!(
            policy.protocol,
            ProtocolPreference::QuicRelay | ProtocolPreference::KcpRelay
        ) && policy.path == PathMode::Auto
        {
            policy.path = PathMode::RelayOnly;
        }
        policy
    }

    /// Parses compact `"path|ip|protocol"` representation used by hot-switch UI commands.
    pub fn parse_compact(spec: &str) -> Self {
        let mut parts = spec.split('|');
        let path = parts.next().map(PathMode::parse).unwrap_or_default();
        let ip = parts.next().map(IpPreference::parse).unwrap_or_default();
        let protocol = parts
            .next()
            .map(ProtocolPreference::parse)
            .unwrap_or(ProtocolPreference::Auto);
        Self { path, ip, protocol }
    }

    pub fn to_compact(self) -> String {
        format!(
            "{}|{}|{}",
            self.path.as_str(),
            self.ip.as_str(),
            self.protocol.as_str()
        )
    }

    pub fn is_relay_forced(self) -> bool {
        matches!(self.path, PathMode::RelayOnly | PathMode::ForceRelay)
    }

    pub fn allow_direct(self) -> bool {
        !self.is_relay_forced() && self.protocol != ProtocolPreference::WebSocket
    }

    pub fn allow_relay_fallback(self) -> bool {
        !matches!(self.path, PathMode::P2pOnly | PathMode::LanOnly)
    }

    pub fn is_lan_only(self) -> bool {
        self.path == PathMode::LanOnly
    }

    pub fn allow_ipv4(self) -> bool {
        self.ip != IpPreference::V6Only
    }

    pub fn allow_ipv6(self) -> bool {
        self.ip != IpPreference::V4Only
    }

    pub fn prefer_ipv4_for_relay(self, default_ipv4: bool) -> bool {
        match self.ip {
            IpPreference::V4Only => true,
            IpPreference::V6Only => false,
            IpPreference::Auto => default_ipv4,
        }
    }

    /// Explicit IP family preference for ordering relay candidates without hard-rejecting
    /// single-stack `hbbr` nodes:
    /// - `Some(true)`: try IPv4 first, keep IPv6 as fallback
    /// - `Some(false)`: try IPv6 first, keep IPv4 as fallback
    /// - `None` (`Auto`): follow the OS resolution order of `relay_server` itself (decoupled from
    ///   `hbbs`'s address family) and fall back to the alternate family if needed.
    pub fn relay_ip_preference(self) -> Option<bool> {
        match self.ip {
            IpPreference::V4Only => Some(true),
            IpPreference::V6Only => Some(false),
            IpPreference::Auto => None,
        }
    }

    pub fn allow_quic_direct(self) -> bool {
        self.allow_direct()
            && matches!(
                self.protocol,
                ProtocolPreference::Auto | ProtocolPreference::Quic
            )
    }

    pub fn allow_quic_relay(self) -> bool {
        self.allow_relay_fallback()
            && matches!(
                self.protocol,
                ProtocolPreference::Auto
                    | ProtocolPreference::Quic
                    | ProtocolPreference::QuicRelay
            )
    }

    pub fn allow_kcp_direct(self) -> bool {
        self.allow_direct()
            && matches!(
                self.protocol,
                ProtocolPreference::Auto
                    | ProtocolPreference::Kcp
                    | ProtocolPreference::Quic
                    | ProtocolPreference::Native
            )
    }

    pub fn allow_kcp_relay(self) -> bool {
        self.allow_relay_fallback()
            && matches!(
                self.protocol,
                ProtocolPreference::Auto
                    | ProtocolPreference::Kcp
                    | ProtocolPreference::KcpRelay
            )
    }

    pub fn allow_udp_direct(self) -> bool {
        self.allow_direct()
            && !matches!(
                self.protocol,
                ProtocolPreference::Tcp
                    | ProtocolPreference::WebSocket
                    | ProtocolPreference::WebRtc
            )
    }

    pub fn allow_webrtc(self) -> bool {
        match self.protocol {
            ProtocolPreference::WebRtc => true,
            ProtocolPreference::Tcp
            | ProtocolPreference::WebSocket
            | ProtocolPreference::Quic
            | ProtocolPreference::QuicRelay
            | ProtocolPreference::Kcp
            | ProtocolPreference::KcpRelay => false,
            ProtocolPreference::Auto | ProtocolPreference::Native => true,
        }
    }

    pub fn force_webrtc(self) -> bool {
        self.protocol == ProtocolPreference::WebRtc
    }

    pub fn allow_tcp_punch(self) -> bool {
        self.allow_direct()
            && !matches!(
                self.protocol,
                ProtocolPreference::WebRtc
                    | ProtocolPreference::QuicRelay
                    | ProtocolPreference::KcpRelay
            )
    }

    pub fn prefer_ws(self) -> bool {
        self.protocol == ProtocolPreference::WebSocket
    }

    pub fn prefers_native_udp(self) -> bool {
        matches!(
            self.protocol,
            ProtocolPreference::Auto | ProtocolPreference::Quic | ProtocolPreference::Kcp
        )
    }

    pub fn display_label(self) -> String {
        let proto = match self.protocol {
            ProtocolPreference::Native => "TCP",
            ProtocolPreference::Auto => "QUIC / KCP",
            ProtocolPreference::Quic => "QUIC",
            ProtocolPreference::QuicRelay => "QUIC Relay",
            ProtocolPreference::Kcp => "KCP",
            ProtocolPreference::KcpRelay => "KCP Relay",
            ProtocolPreference::WebRtc => "WebRTC",
            ProtocolPreference::WebSocket => "WebSocket",
            ProtocolPreference::Tcp => "TCP",
        };
        let path = match self.path {
            PathMode::Auto => "",
            PathMode::P2pOnly => "P2P",
            PathMode::LanOnly => "LAN",
            PathMode::RelayOnly => "Relay",
            PathMode::ForceRelay => "Force Relay",
        };
        let ip = match self.ip {
            IpPreference::Auto => "",
            IpPreference::V4Only => "IPv4",
            IpPreference::V6Only => "IPv6",
        };
        let mut parts = Vec::new();
        if !path.is_empty() && !proto.contains("Relay") {
            parts.push(path);
        }
        parts.push(proto);
        if !ip.is_empty() {
            parts.push(ip);
        }
        parts.join(" · ")
    }

    /// Validates whether a newly established transport actually satisfies an explicit
    /// hot-switch target policy, preventing silent downgrade (e.g. KCP Relay -> TCP Relay).
    pub fn verify_hot_switch_outcome(
        self,
        kind: TransportKind,
        direct: bool,
        family: IpFamily,
    ) -> std::result::Result<(), String> {
        if matches!(self.path, PathMode::P2pOnly | PathMode::LanOnly) && !direct {
            return Err(format!("P2P direct failed (got {})", kind.label()));
        }
        if self.ip == IpPreference::V4Only && family != IpFamily::V4 {
            return Err("IPv4 target not achieved (got IPv6)".to_owned());
        }
        if self.ip == IpPreference::V6Only && family != IpFamily::V6 {
            return Err("IPv6 target not achieved (got IPv4)".to_owned());
        }
        match self.protocol {
            ProtocolPreference::Quic => {
                if !matches!(kind, TransportKind::QuicDirect | TransportKind::QuicRelay) {
                    return Err(format!("QUIC unavailable (fell back to {})", kind.label()));
                }
            }
            ProtocolPreference::QuicRelay => {
                if kind != TransportKind::QuicRelay {
                    return Err(format!(
                        "QUIC Relay unavailable (fell back to {})",
                        kind.label()
                    ));
                }
            }
            ProtocolPreference::Kcp => {
                if !matches!(kind, TransportKind::KcpDirect | TransportKind::KcpRelay) {
                    return Err(format!("KCP unavailable (fell back to {})", kind.label()));
                }
            }
            ProtocolPreference::KcpRelay => {
                if kind != TransportKind::KcpRelay {
                    return Err(format!(
                        "KCP Relay unavailable (fell back to {})",
                        kind.label()
                    ));
                }
            }
            ProtocolPreference::WebRtc => {
                if kind != TransportKind::WebRtc {
                    return Err(format!(
                        "WebRTC unavailable (fell back to {})",
                        kind.label()
                    ));
                }
            }
            ProtocolPreference::WebSocket => {
                if kind != TransportKind::WebSocket {
                    return Err(format!(
                        "WebSocket unavailable (fell back to {})",
                        kind.label()
                    ));
                }
            }
            ProtocolPreference::Tcp | ProtocolPreference::Auto | ProtocolPreference::Native => {}
        }
        Ok(())
    }
}

/// Checks whether a peer address belongs to a local/LAN scope (RFC1918, loopback,
/// link-local IPv4/IPv6, or IPv6 ULA `fc00::/7`).
pub fn is_lan_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => v4.is_private() || v4.is_loopback() || v4.is_link_local(),
        std::net::IpAddr::V6(v6) => {
            if v6.is_loopback() {
                return true;
            }
            let seg0 = v6.segments()[0];
            // Unique local fc00::/7 or link-local fe80::/10
            (seg0 & 0xfe00) == 0xfc00 || (seg0 & 0xffc0) == 0xfe80
        }
    }
}

/// Turns one media channel's transport counters into comparable samples. Jitter is the
/// smoothed absolute difference between successive RTT readings; loss covers the window
/// since the previous sample.
pub struct TransportStatsSampler {
    stats: hbb_common::media_datagram::MediaDatagramStatsHandle,
    last_rtt_ms: Option<u32>,
    jitter_ms: u32,
    last_sent: u64,
    last_lost: u64,
    last_sample_at: Option<Instant>,
    transport_epoch: u32,
}

impl TransportStatsSampler {
    pub fn new(
        stats: hbb_common::media_datagram::MediaDatagramStatsHandle,
        transport_epoch: u32,
    ) -> Self {
        Self {
            stats,
            last_rtt_ms: None,
            jitter_ms: 0,
            last_sent: 0,
            last_lost: 0,
            last_sample_at: None,
            transport_epoch,
        }
    }

    /// Samples at most once per interval so several profiles sharing a transport do not
    /// split the loss window into tiny pieces.
    pub fn sample_if_due(&mut self, now: Instant, interval: Duration) -> Option<TransportStats> {
        if self
            .last_sample_at
            .map(|last| now.saturating_duration_since(last) < interval)
            .unwrap_or(false)
        {
            return None;
        }
        self.last_sample_at = Some(now);
        Some(self.sample())
    }
    pub fn sample(&mut self) -> TransportStats {
        let rtt_ms = self.stats.rtt_ms();
        if let Some(last) = self.last_rtt_ms {
            let difference = rtt_ms.abs_diff(last);
            self.jitter_ms = (self.jitter_ms.saturating_mul(3) + difference) / 4;
        }
        self.last_rtt_ms = Some(rtt_ms);
        let sent = self.stats.sent_packets();
        let lost = self.stats.lost_packets();
        let window_sent = sent.saturating_sub(self.last_sent);
        let window_lost = lost.saturating_sub(self.last_lost);
        self.last_sent = sent;
        self.last_lost = lost;
        TransportStats {
            rtt_ms,
            jitter_ms: self.jitter_ms,
            raw_loss_ppm: loss_ppm(window_lost, window_sent),
            transport_epoch: self.transport_epoch,
            ..Default::default()
        }
    }
}

/// Converts reassembly counters into repaired-loss and application-drop rates.
#[derive(Default)]
pub struct MediaLossSampler {
    previous: MediaReassemblyStats,
}

impl MediaLossSampler {
    /// Returns `(repaired_loss_ppm, application_drop_ppm)` for the window since the last call.
    pub fn sample(&mut self, stats: MediaReassemblyStats) -> (u32, u32) {
        let recovered = stats
            .recovered_fragments
            .saturating_sub(self.previous.recovered_fragments);
        let received = stats
            .received_datagrams
            .saturating_sub(self.previous.received_datagrams);
        let completed = stats
            .completed_frames
            .saturating_sub(self.previous.completed_frames);
        let expired = stats
            .expired_frames
            .saturating_sub(self.previous.expired_frames);
        self.previous = stats;
        (
            loss_ppm(recovered, received),
            loss_ppm(expired, completed.saturating_add(expired)),
        )
    }
}

/// A process-wide monotonic transport epoch so a new path never reuses the old sample id.
pub fn next_transport_epoch() -> u32 {
    static EPOCH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn loss_ppm(part: u64, total: u64) -> u32 {
    if total == 0 {
        return 0;
    }
    ((part.saturating_mul(1_000_000) / total).min(u32::MAX as u64)) as u32
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransportCandidate {
    pub kind: TransportKind,
    pub family: IpFamily,
    pub priority: u16,
    pub relay_server: Option<String>,
    pub transport_epoch: u32,
}

impl TransportCandidate {
    /// Record the route that won the race. `priority` is a monotonic race order where a
    /// lower value is tried first: direct before relay, IPv6 before IPv4 (the 200 ms
    /// happy-eyeballs head start), then QUIC/KCP before WebRTC before TCP. The epoch is
    /// assigned when the transport is established, so a route record starts at 0.
    pub fn for_route(kind: TransportKind, family: IpFamily, direct: bool) -> Self {
        let direct_rank = if direct { 0 } else { 100 };
        let kind_rank = match kind {
            TransportKind::QuicDirect | TransportKind::QuicRelay => 0,
            TransportKind::KcpDirect | TransportKind::KcpRelay => 10,
            TransportKind::WebRtc => 20,
            TransportKind::Tcp | TransportKind::TcpRelay => 30,
            TransportKind::WebSocket => 40,
        };
        let family_rank = if family == IpFamily::V6 { 0 } else { 1 };
        Self {
            kind,
            family,
            priority: direct_rank + family_rank + kind_rank,
            relay_server: None,
            transport_epoch: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransportStats {
    pub rtt_ms: u32,
    pub jitter_ms: u32,
    pub raw_loss_ppm: u32,
    pub repaired_loss_ppm: u32,
    pub application_drop_ppm: u32,
    pub queue_frames: u32,
    pub sent_datagrams: u64,
    pub received_datagrams: u64,
    pub sent_bytes: u64,
    pub received_bytes: u64,
    pub transport_epoch: u32,
}

/// One fragment of an encoded message. `frame_bytes` lets a receiver trim a fragment
/// rebuilt from XOR parity, and `fec_data_count` marks a parity packet's group length.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaPacket {
    pub stream_id: u16,
    pub frame_id: u64,
    pub generation: i64,
    pub fragment_index: u16,
    pub fragment_count: u16,
    pub flags: u16,
    pub frame_bytes: u32,
    pub fec_data_count: u16,
    pub fragment_payload: u16,
    pub fec_parity_index: u8,
    pub fec_parity_count: u8,
    pub payload: Bytes,
}

impl MediaPacket {
    pub fn encode(&self) -> Result<Bytes> {
        if self.fragment_count == 0 || self.fragment_index >= self.fragment_count {
            bail!("invalid media fragment indexes");
        }
        if self.payload.len() > MEDIA_FRAGMENT_PAYLOAD_MAX {
            bail!("media payload exceeds {MEDIA_FRAGMENT_PAYLOAD_MAX} bytes");
        }
        let mut out = Vec::with_capacity(MEDIA_PACKET_HEADER + self.payload.len());
        out.extend_from_slice(MEDIA_PACKET_MAGIC);
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&self.stream_id.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.frame_id.to_le_bytes());
        out.extend_from_slice(&self.generation.to_le_bytes());
        out.extend_from_slice(&self.fragment_index.to_le_bytes());
        out.extend_from_slice(&self.fragment_count.to_le_bytes());
        out.extend_from_slice(&self.fec_data_count.to_le_bytes());
        out.extend_from_slice(&self.frame_bytes.to_le_bytes());
        out.extend_from_slice(&self.fragment_payload.to_le_bytes());
        out.push(self.fec_parity_index);
        out.push(self.fec_parity_count);
        out.extend_from_slice(&self.payload);
        Ok(Bytes::from(out))
    }

    pub fn decode(bytes: &Bytes) -> Result<Self> {
        if bytes.len() < MEDIA_PACKET_HEADER || &bytes[..4] != MEDIA_PACKET_MAGIC {
            bail!("invalid media packet");
        }
        let version = u16::from_le_bytes(bytes[4..6].try_into()?);
        if version != 2 {
            bail!("unsupported media packet version {version}");
        }
        let stream_id = u16::from_le_bytes(bytes[6..8].try_into()?);
        let flags = u16::from_le_bytes(bytes[8..10].try_into()?);
        let frame_id = u64::from_le_bytes(bytes[10..18].try_into()?);
        let generation = i64::from_le_bytes(bytes[18..26].try_into()?);
        let fragment_index = u16::from_le_bytes(bytes[26..28].try_into()?);
        let fragment_count = u16::from_le_bytes(bytes[28..30].try_into()?);
        let fec_data_count = u16::from_le_bytes(bytes[30..32].try_into()?);
        let frame_bytes = u32::from_le_bytes(bytes[32..36].try_into()?);
        let fragment_payload = u16::from_le_bytes(bytes[36..38].try_into()?);
        let fec_parity_index = bytes[38];
        let fec_parity_count = bytes[39];
        if fragment_count == 0 || fragment_index >= fragment_count {
            bail!("invalid media fragment indexes");
        }
        if fragment_payload == 0 || fragment_payload as usize > MEDIA_FRAGMENT_PAYLOAD_MAX {
            bail!("invalid media fragment payload size");
        }
        let payload = bytes.slice(MEDIA_PACKET_HEADER..);
        if payload.len() > MEDIA_FRAGMENT_PAYLOAD_MAX {
            bail!("media payload exceeds {MEDIA_FRAGMENT_PAYLOAD_MAX} bytes");
        }
        Ok(Self {
            stream_id,
            frame_id,
            generation,
            fragment_index,
            fragment_count,
            flags,
            frame_bytes,
            fec_data_count,
            fragment_payload,
            fec_parity_index,
            fec_parity_count,
            payload,
        })
    }

    pub fn is_parity(&self) -> bool {
        self.flags & MEDIA_FLAG_FEC_PARITY != 0
    }

    pub fn is_rs_parity(&self) -> bool {
        self.is_parity() && (self.flags & MEDIA_FLAG_FEC_RS != 0)
    }
}

/// Splits one encoded message into datagram-sized packets. Parity packets are appended
/// after the data fragments when `fec_group` is greater than one.
pub fn fragment_frame(
    stream_id: u16,
    frame_id: u64,
    generation: i64,
    flags: u16,
    frame: &[u8],
    max_datagram: usize,
    fec_group: usize,
) -> Result<Vec<MediaPacket>> {
    if frame.len() > u32::MAX as usize {
        bail!("media frame exceeds four gigabytes");
    }
    let max_datagram = max_datagram.clamp(MEDIA_PACKET_HEADER + 1, MEDIA_DATAGRAM_MAX);
    let payload_max = max_datagram - MEDIA_PACKET_HEADER;
    let fragment_count = frame.len().max(1).div_ceil(payload_max);
    if fragment_count > u16::MAX as usize {
        bail!("media frame needs too many fragments");
    }
    let fragment_count = fragment_count as u16;
    let flags = flags | MEDIA_FLAG_FEC_PRESENT;
    let mut fragments = Vec::with_capacity(fragment_count as usize);
    for (index, chunk) in frame.chunks(payload_max).enumerate() {
        fragments.push(MediaPacket {
            stream_id,
            frame_id,
            generation,
            fragment_index: index as u16,
            fragment_count,
            flags,
            frame_bytes: frame.len() as u32,
            fec_data_count: 0,
            fragment_payload: payload_max as u16,
            fec_parity_index: 0,
            fec_parity_count: 0,
            payload: Bytes::copy_from_slice(chunk),
        });
    }
    if frame.is_empty() {
        fragments.push(MediaPacket {
            stream_id,
            frame_id,
            generation,
            fragment_index: 0,
            fragment_count: 1,
            flags,
            frame_bytes: 0,
            fec_data_count: 0,
            fragment_payload: payload_max as u16,
            fec_parity_index: 0,
            fec_parity_count: 0,
            payload: Bytes::new(),
        });
    }
    if fec_group > 1 {
        for start in (0..fragments.len()).step_by(fec_group) {
            let end = (start + fec_group).min(fragments.len());
            let data_count = (end - start) as u16;
            if data_count < 2 {
                continue;
            }
            let parity = xor_group(&fragments[start..end]);
            fragments.push(MediaPacket {
                stream_id,
                frame_id,
                generation,
                fragment_index: start as u16,
                fragment_count,
                flags: flags | MEDIA_FLAG_FEC_PARITY,
                frame_bytes: frame.len() as u32,
                fec_data_count: data_count,
                fragment_payload: payload_max as u16,
                fec_parity_index: 0,
                fec_parity_count: 1,
                payload: parity,
            });
        }
    }
    Ok(fragments)
}

/// Splits one encoded message into datagram-sized packets and appends adaptive GF(2^8)
/// Reed-Solomon parity packets per Sunshine's multi-block layout (`fec_percentage` in `0..=100`).
pub fn fragment_frame_rs(
    stream_id: u16,
    frame_id: u64,
    generation: i64,
    flags: u16,
    frame: &[u8],
    max_datagram: usize,
    fec_percentage: u32,
    minimum_parity: usize,
) -> Result<Vec<MediaPacket>> {
    let mut fragments = fragment_frame(stream_id, frame_id, generation, flags, frame, max_datagram, 0)?;
    if fec_percentage == 0 || fragments.is_empty() {
        return Ok(fragments);
    }
    let data_count_total = fragments.len();
    let max_datagram = max_datagram.clamp(MEDIA_PACKET_HEADER + 1, MEDIA_DATAGRAM_MAX);
    let payload_max = (max_datagram - MEDIA_PACKET_HEADER) as u16;
    let fragment_count = data_count_total as u16;
    let frame_bytes = frame.len() as u32;
    let base_flags = flags | MEDIA_FLAG_FEC_PRESENT;

    let Some(plan) = crate::stream_fec::plan_fec_frame(
        data_count_total,
        fec_percentage,
        minimum_parity,
    ) else {
        return Ok(fragments);
    };
    if plan.skipped {
        return Ok(fragments);
    }

    let mut block_start = 0usize;
    let mut parity_packets = Vec::new();
    for block in &plan.blocks {
        let block_end = (block_start + block.data).min(data_count_total);
        let k = block_end - block_start;
        if k > 0 && block.parity > 0 {
            let shard_len = fragments[block_start..block_end]
                .iter()
                .map(|p| p.payload.len())
                .max()
                .unwrap_or(0);
            let data_refs: Vec<&[u8]> = fragments[block_start..block_end]
                .iter()
                .map(|p| p.payload.as_ref())
                .collect();
            if let Some(parities) =
                crate::stream_fec::rs_encode_block(&data_refs, block.parity, shard_len)
            {
                let parity_count = parities.len().min(u8::MAX as usize) as u8;
                for (p_idx, parity_bytes) in parities.into_iter().enumerate() {
                    parity_packets.push(MediaPacket {
                        stream_id,
                        frame_id,
                        generation,
                        fragment_index: block_start as u16,
                        fragment_count,
                        flags: base_flags | MEDIA_FLAG_FEC_PARITY | MEDIA_FLAG_FEC_RS,
                        frame_bytes,
                        fec_data_count: k as u16,
                        fragment_payload: payload_max,
                        fec_parity_index: p_idx as u8,
                        fec_parity_count: parity_count,
                        payload: Bytes::from(parity_bytes),
                    });
                }
            }
        }
        block_start = block_end;
    }
    fragments.extend(parity_packets);
    Ok(fragments)
}

fn xor_group(fragments: &[MediaPacket]) -> Bytes {
    let len = fragments
        .iter()
        .map(|fragment| fragment.payload.len())
        .max()
        .unwrap_or(0);
    let mut parity = vec![0u8; len];
    for fragment in fragments {
        for (index, byte) in fragment.payload.iter().enumerate() {
            parity[index] ^= *byte;
        }
    }
    Bytes::from(parity)
}

/// The transport preference chosen on the settings page (user defaults) or, when absent, the
/// hand-edited client option.
pub fn stream_transport_pref() -> String {
    let user = hbb_common::config::UserDefaultConfig::load().get("stream-transport");
    if user.is_empty() {
        hbb_common::config::Config::get_option("stream-transport")
    } else {
        user
    }
}

/// Whether a direct QUIC attempt over a punched UDP socket is enabled. This is the same opt-in
/// as QUIC relay (`auto` or `quic`), and stays off for an unset option.
pub fn quic_direct_enabled() -> bool {
    matches!(stream_transport_pref().trim(), "auto" | "quic")
}

/// Whether the controlled listener may accept an incoming direct QUIC hello on a punched UDP
/// socket. A controller only sends `RDQ?` when it explicitly opted into `auto`/`quic`, so the
/// listener accepts it unless this host explicitly pinned a non-QUIC transport in config.
pub fn quic_listener_allowed() -> bool {
    !matches!(
        hbb_common::config::Config::get_option("stream-transport").trim(),
        "tcp" | "kcp" | "kcp-relay" | "udp-relay"
    )
}

/// Whether this installation opts into unreliable video datagrams on transports that have them.
pub fn datagram_media_enabled() -> bool {
    config_flag("stream-media-datagram")
}

/// Whether XOR parity repair is requested for media datagrams.
pub fn media_fec_enabled() -> bool {
    config_flag("stream-media-fec")
}

fn config_string(key: &str) -> String {
    let user = hbb_common::config::UserDefaultConfig::load().get(key);
    if user.is_empty() {
        hbb_common::config::Config::get_option(key)
    } else {
        user
    }
}

fn config_flag(key: &str) -> bool {
    let value = config_string(key);
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "y" | "yes" | "on"
    )
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReassembledMedia {
    pub stream_id: u16,
    pub frame_id: u64,
    pub generation: i64,
    pub flags: u16,
    pub frame: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MediaReassemblyStats {
    pub received_datagrams: u64,
    pub duplicate_fragments: u64,
    pub rejected_fragments: u64,
    pub recovered_fragments: u64,
    pub expired_frames: u64,
    pub completed_frames: u64,
}

struct FrameAssembly {
    fragment_count: u16,
    frame_bytes: u32,
    fragment_payload: u16,
    flags: u16,
    fragments: Vec<Option<Bytes>>,
    /// Legacy XOR parity shards keyed by `block_start -> (data_count, parity_bytes)`.
    parity: HashMap<u16, (u16, Bytes)>,
    /// GF(2^8) RS parity shards keyed by `block_start -> (data_count, parity_index -> parity_bytes)`.
    rs_parity: HashMap<u16, (u16, HashMap<u8, Bytes>)>,
    received: u16,
    created: Instant,
    updated: Instant,
}

impl FrameAssembly {
    fn new(packet: &MediaPacket, now: Instant) -> Self {
        Self {
            fragment_count: packet.fragment_count,
            frame_bytes: packet.frame_bytes,
            fragment_payload: packet.fragment_payload,
            flags: packet.flags,
            fragments: vec![None; packet.fragment_count as usize],
            parity: HashMap::new(),
            rs_parity: HashMap::new(),
            received: 0,
            created: now,
            updated: now,
        }
    }

    fn describe(&self) -> (u16, u32, u16) {
        (self.fragment_count, self.frame_bytes, self.fragment_payload)
    }
}

/// Reassembles media fragments with a bounded cache and a per-frame deadline. A frame
/// that loses a fragment is dropped; parity groups that recover that fragment unblock it.
pub struct MediaReassembler {
    timeout: Duration,
    max_frame_bytes: usize,
    max_frames: usize,
    frames: HashMap<(u16, i64, u64), FrameAssembly>,
    completed: HashSet<(u16, i64, u64)>,
    completed_order: VecDeque<(u16, i64, u64)>,
    stats: MediaReassemblyStats,
}

impl Default for MediaReassembler {
    fn default() -> Self {
        Self::new(Duration::from_millis(180), 32 << 20, 64)
    }
}

impl MediaReassembler {
    pub fn new(timeout: Duration, max_frame_bytes: usize, max_frames: usize) -> Self {
        Self {
            timeout,
            max_frame_bytes,
            max_frames: max_frames.max(1),
            frames: HashMap::new(),
            completed: HashSet::new(),
            completed_order: VecDeque::new(),
            stats: MediaReassemblyStats::default(),
        }
    }

    pub fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout.clamp(Duration::from_millis(80), Duration::from_millis(400));
    }

    pub fn expire_now(&mut self, now: Instant) -> Vec<u16> {
        let timeout = self.timeout;
        let mut expired_streams = Vec::new();
        self.frames.retain(|(stream_id, _, _), assembly| {
            let keep = now.saturating_duration_since(assembly.updated) <= timeout;
            if !keep {
                self.stats.expired_frames = self.stats.expired_frames.saturating_add(1);
                if !expired_streams.contains(stream_id) {
                    expired_streams.push(*stream_id);
                }
            }
            keep
        });
        expired_streams
    }

    pub fn stats(&self) -> MediaReassemblyStats {
        self.stats
    }

    pub fn buffered_frames(&self) -> usize {
        self.frames.len()
    }

    /// Drops assemblies for every generation older than `generation` on one stream.
    pub fn drop_generation_below(&mut self, stream_id: u16, generation: i64) {
        self.frames.retain(|(stream, cached_generation, _), _| {
            *stream != stream_id || *cached_generation >= generation
        });
        self.completed.retain(|(stream, cached_generation, _)| {
            *stream != stream_id || *cached_generation >= generation
        });
        self.completed_order.retain(|(stream, cached_generation, _)| {
            *stream != stream_id || *cached_generation >= generation
        });
    }

    /// Drops buffered assemblies and completed-frame markers for one stream (e.g. on codec switch).
    pub fn clear_stream(&mut self, stream_id: u16) {
        self.frames.retain(|(stream, _, _), _| *stream != stream_id);
        self.completed.retain(|(stream, _, _)| *stream != stream_id);
        self.completed_order
            .retain(|(stream, _, _)| *stream != stream_id);
    }

    pub fn clear(&mut self) {
        self.frames.clear();
        self.completed.clear();
        self.completed_order.clear();
    }

    fn record_completed(&mut self, key: (u16, i64, u64)) {
        if self.completed.insert(key) {
            self.completed_order.push_back(key);
            while self.completed_order.len() > MEDIA_COMPLETED_CACHE_MAX {
                if let Some(oldest) = self.completed_order.pop_front() {
                    self.completed.remove(&oldest);
                }
            }
        }
    }

    pub fn push(&mut self, packet: MediaPacket, now: Instant) -> Option<ReassembledMedia> {
        self.stats.received_datagrams = self.stats.received_datagrams.saturating_add(1);
        self.expire(now);
        let key = (packet.stream_id, packet.generation, packet.frame_id);
        if self.completed.contains(&key) {
            // Trailing XOR parity packets (sent right after the last data fragment of a
            // frame) or late duplicate fragments must not open a phantom FrameAssembly that
            // later expires, inflates application drop, and triggers keyframe storms.
            if !packet.is_parity() {
                self.stats.duplicate_fragments =
                    self.stats.duplicate_fragments.saturating_add(1);
            }
            return None;
        }
        let (remove, assembled) = {
            let assembly = self
                .frames
                .entry(key)
                .or_insert_with(|| FrameAssembly::new(&packet, now));
            if assembly.describe() != (packet.fragment_count, packet.frame_bytes, packet.fragment_payload) {
                self.stats.rejected_fragments = self.stats.rejected_fragments.saturating_add(1);
                (true, None)
            } else {
                assembly.updated = now;
                if packet.is_rs_parity() {
                    let start = packet.fragment_index;
                    let count = packet.fec_data_count;
                    if count == 0
                        || start as u32 + count as u32 > packet.fragment_count as u32
                        || packet.fec_parity_count == 0
                        || packet.fec_parity_index >= packet.fec_parity_count
                    {
                        self.stats.rejected_fragments =
                            self.stats.rejected_fragments.saturating_add(1);
                    } else {
                        let entry = assembly
                            .rs_parity
                            .entry(start)
                            .or_insert_with(|| (count, HashMap::new()));
                        if entry.0 != count {
                            self.stats.rejected_fragments =
                                self.stats.rejected_fragments.saturating_add(1);
                        } else if entry.1.contains_key(&packet.fec_parity_index) {
                            self.stats.duplicate_fragments =
                                self.stats.duplicate_fragments.saturating_add(1);
                        } else {
                            entry.1.insert(packet.fec_parity_index, packet.payload);
                        }
                    }
                } else if packet.is_parity() {
                    let start = packet.fragment_index;
                    let count = packet.fec_data_count;
                    if count < 2 || start as u32 + count as u32 > packet.fragment_count as u32 {
                        self.stats.rejected_fragments =
                            self.stats.rejected_fragments.saturating_add(1);
                    } else if assembly.parity.contains_key(&start) {
                        self.stats.duplicate_fragments =
                            self.stats.duplicate_fragments.saturating_add(1);
                    } else {
                        assembly.parity.insert(start, (count, packet.payload));
                    }
                } else {
                    let index = packet.fragment_index as usize;
                    if assembly.fragments[index].is_some() {
                        self.stats.duplicate_fragments =
                            self.stats.duplicate_fragments.saturating_add(1);
                    } else {
                        assembly.fragments[index] = Some(packet.payload);
                        assembly.received = assembly.received.saturating_add(1);
                    }
                }
                recover(assembly, &mut self.stats);
                if assembly.received == assembly.fragment_count {
                    match assemble_frame(assembly) {
                        Some((flags, frame)) => (true, Some((flags, frame))),
                        None => {
                            self.stats.rejected_fragments =
                                self.stats.rejected_fragments.saturating_add(1);
                            (true, None)
                        }
                    }
                } else {
                    (false, None)
                }
            }
        };
        if remove {
            self.frames.remove(&key);
        }
        self.trim_to_limit();
        if let Some((flags, frame)) = assembled {
            self.record_completed(key);
            self.stats.completed_frames = self.stats.completed_frames.saturating_add(1);
            Some(ReassembledMedia {
                stream_id: packet.stream_id,
                frame_id: packet.frame_id,
                generation: packet.generation,
                flags,
                frame,
            })
        } else {
            None
        }
    }

    fn expire(&mut self, now: Instant) {
        let before = self.frames.len();
        let timeout = self.timeout;
        self.frames
            .retain(|_, assembly| now.saturating_duration_since(assembly.updated) <= timeout);
        let expired = before.saturating_sub(self.frames.len());
        self.stats.expired_frames = self.stats.expired_frames.saturating_add(expired as u64);
    }

    fn trim_to_limit(&mut self) {
        while self.frames.len() > self.max_frames {
            let Some(oldest) = self
                .frames
                .iter()
                .min_by_key(|(_, assembly)| assembly.created)
                .map(|(key, _)| *key)
            else {
                break;
            };
            self.frames.remove(&oldest);
            self.stats.expired_frames = self.stats.expired_frames.saturating_add(1);
        }
        let max_frame_bytes = self.max_frame_bytes;
        self.frames
            .retain(|_, assembly| assembly.frame_bytes as usize <= max_frame_bytes);
    }
}

fn recover(assembly: &mut FrameAssembly, stats: &mut MediaReassemblyStats) {
    loop {
        let mut recovered = false;
        for (start, (count, parity)) in assembly.parity.clone() {
            let start = start as usize;
            let end = (start + count as usize).min(assembly.fragments.len());
            let missing: Vec<usize> = (start..end)
                .filter(|index| assembly.fragments[*index].is_none())
                .collect();
            if missing.len() != 1 {
                continue;
            }
            let index = missing[0];
            let mut rebuilt = parity.to_vec();
            for present in start..end {
                if present == index {
                    continue;
                }
                if let Some(fragment) = assembly.fragments[present].as_ref() {
                    for (offset, byte) in fragment.iter().enumerate() {
                        if offset < rebuilt.len() {
                            rebuilt[offset] ^= *byte;
                        }
                    }
                }
            }
            let expected = expected_fragment_len(
                assembly.frame_bytes as usize,
                assembly.fragment_count as usize,
                assembly.fragment_payload as usize,
                index,
            );
            rebuilt.truncate(expected);
            if rebuilt.len() != expected {
                continue;
            }
            assembly.fragments[index] = Some(Bytes::from(rebuilt));
            assembly.received = assembly.received.saturating_add(1);
            assembly.parity.remove(&(start as u16));
            stats.recovered_fragments = stats.recovered_fragments.saturating_add(1);
            recovered = true;
            break;
        }
        if !recovered {
            let rs_starts: Vec<u16> = assembly.rs_parity.keys().copied().collect();
            for start_u16 in rs_starts {
                let Some((count, parities_map)) = assembly.rs_parity.get(&start_u16) else {
                    continue;
                };
                let start = start_u16 as usize;
                let k = *count as usize;
                let end = (start + k).min(assembly.fragments.len());
                if end <= start {
                    continue;
                }
                let missing_rel: Vec<usize> = (0..(end - start))
                    .filter(|rel| assembly.fragments[start + rel].is_none())
                    .collect();
                if missing_rel.is_empty() || missing_rel.len() > parities_map.len() {
                    continue;
                }
                let shard_len = parities_map
                    .values()
                    .map(|p| p.len())
                    .max()
                    .unwrap_or(assembly.fragment_payload as usize);
                let present_rel: Vec<(usize, &[u8])> = (0..(end - start))
                    .filter_map(|rel| {
                        assembly.fragments[start + rel]
                            .as_ref()
                            .map(|b| (rel, b.as_ref()))
                    })
                    .collect();
                let mut avail_parities: Vec<(usize, &[u8])> = parities_map
                    .iter()
                    .map(|(&p_idx, b)| (p_idx as usize, b.as_ref()))
                    .collect();
                avail_parities.sort_by_key(|(idx, _)| *idx);
                let Some(rebuilt_shards) = crate::stream_fec::rs_reconstruct_block(
                    end - start,
                    &present_rel,
                    &missing_rel,
                    &avail_parities,
                    shard_len,
                ) else {
                    continue;
                };
                let mut applied = 0u16;
                for (rel_idx, mut bytes) in rebuilt_shards {
                    let abs_idx = start + rel_idx;
                    let expected = expected_fragment_len(
                        assembly.frame_bytes as usize,
                        assembly.fragment_count as usize,
                        assembly.fragment_payload as usize,
                        abs_idx,
                    );
                    if bytes.len() < expected {
                        continue;
                    }
                    bytes.truncate(expected);
                    if assembly.fragments[abs_idx].is_none() {
                        assembly.fragments[abs_idx] = Some(Bytes::from(bytes));
                        assembly.received = assembly.received.saturating_add(1);
                        applied = applied.saturating_add(1);
                    }
                }
                if applied > 0 {
                    assembly.rs_parity.remove(&start_u16);
                    stats.recovered_fragments =
                        stats.recovered_fragments.saturating_add(applied as u64);
                    recovered = true;
                    break;
                }
            }
        }
        if !recovered {
            break;
        }
    }
}

fn expected_fragment_len(
    frame_bytes: usize,
    fragment_count: usize,
    fragment_payload: usize,
    index: usize,
) -> usize {
    if fragment_count == 0 || index >= fragment_count || fragment_payload == 0 {
        return 0;
    }
    if index + 1 == fragment_count {
        frame_bytes.saturating_sub(fragment_payload.saturating_mul(fragment_count - 1))
    } else {
        fragment_payload
    }
}

fn assemble_frame(assembly: &FrameAssembly) -> Option<(u16, Vec<u8>)> {
    let mut frame = Vec::with_capacity(assembly.frame_bytes as usize);
    for fragment in &assembly.fragments {
        let fragment = fragment.as_ref()?;
        frame.extend_from_slice(fragment);
    }
    if frame.len() != assembly.frame_bytes as usize {
        return None;
    }
    Some((assembly.flags, frame))
}

/// Result of pushing a reassembled unreliable video datagram into [`MediaVideoOrderingGate`].
#[derive(Debug, Default)]
pub struct MediaOrderingDecision {
    /// Frames ready to be fed to the decoder in strict ascending `frame_id` order.
    pub deliver: Vec<Vec<u8>>,
    /// True when an unrecoverable gap was detected and a keyframe refresh (PLI) must be requested.
    pub need_keyframe: bool,
    /// When set, older generations below this value can be evicted from `MediaReassembler`.
    pub drop_generation_below: Option<i64>,
}

struct DisplayOrderingState<S: Copy + PartialEq> {
    codec_state: Option<S>,
    accepted_generation: i64,
    /// True once we observe the server bumping `generation` on a keyframe without a codec change,
    /// allowing immediate rejection of late previous-GOP frames as soon as a new keyframe lands.
    server_bumps_gen_on_keyframe: bool,
    /// Minimum generation allowed after the latest reliable keyframe when
    /// `server_bumps_gen_on_keyframe` is known true.
    min_unlocked_generation: i64,
    /// Set to `true` when a reliable keyframe arrives, unlocking either a bumped generation
    /// (new server: starts at `frame_id == 1`) or the same generation (legacy server).
    keyframe_unlocked: bool,
    /// When `true`, all P-frame datagrams are dropped until a fresh reliable keyframe arrives,
    /// preventing VP9/H.264/H.265 reference-buffer corruption and stale-frame oscillation.
    awaiting_keyframe: bool,
    /// Next contiguous `frame_id` expected in `accepted_generation` (`None` right after a
    /// reliable keyframe on a legacy server whose `frame_id` does not reset to `1`).
    expected_frame_id: Option<u64>,
    last_delivered_frame_id: u64,
    reorder_buf: BTreeMap<u64, (Instant, Vec<u8>)>,
    /// Bounded staging buffer for datagrams of a newer generation that raced ahead of their
    /// reliable keyframe on a congested/high-latency QUIC stream.
    future_gen: Option<(i64, S, BTreeMap<u64, (Instant, Vec<u8>)>)>,
    /// Tracks a generation that jumped ahead of `accepted_generation + 1` while `keyframe_unlocked`
    /// was still true (e.g. `gen=2 frame_id=1` racing ahead of `gen=2`'s reliable keyframe).
    /// When that reliable keyframe lands shortly after, it confirms this generation instead of
    /// self-poisoning `min_unlocked_generation = gen + 1`.
    speculative_gen: Option<(i64, Instant)>,
    /// Consecutive inbound datagrams rejected by generation/codec mismatch without any delivery.
    /// Purely event-driven (stays 0 on static screens) and triggers PLI once it exceeds
    /// `max_reorder_frames`.
    rejected_datagrams: usize,
}

impl<S: Copy + PartialEq> Default for DisplayOrderingState<S> {
    fn default() -> Self {
        Self {
            codec_state: None,
            accepted_generation: 0,
            server_bumps_gen_on_keyframe: false,
            min_unlocked_generation: 0,
            keyframe_unlocked: false,
            awaiting_keyframe: true,
            expected_frame_id: None,
            last_delivered_frame_id: 0,
            reorder_buf: BTreeMap::new(),
            future_gen: None,
            speculative_gen: None,
            rejected_datagrams: 0,
        }
    }
}

/// Strict per-display ordering, jitter reorder, and gap/loss recovery gate for unreliable
/// QUIC video datagrams paired with reliable keyframes.
///
/// Guarantees:
/// 1. Older frames (`generation < accepted` or `frame_id <= last_delivered`) can NEVER overwrite
///    newer frames.
/// 2. Briefly reordered frames (e.g. FEC recovery finishing 20ms after the next small P-frame)
///    are drained in strict monotonic `frame_id` order.
/// 3. Any missing P-frame — including 100% burst loss never seen by `MediaReassembler` — halts
///    P-frame decoding (`awaiting_keyframe = true`) and immediately triggers keyframe recovery
///    instead of corrupting VP9/H.264/H.265 reference buffers for 30+ seconds.
pub struct MediaVideoOrderingGate<S: Copy + PartialEq> {
    displays: HashMap<i32, DisplayOrderingState<S>>,
    reorder_timeout: Duration,
    max_reorder_frames: usize,
}

impl<S: Copy + PartialEq> Default for MediaVideoOrderingGate<S> {
    fn default() -> Self {
        Self {
            displays: HashMap::new(),
            reorder_timeout: Duration::from_millis(80),
            max_reorder_frames: 6,
        }
    }
}

impl<S: Copy + PartialEq> MediaVideoOrderingGate<S> {
    pub fn set_rtt_ms(&mut self, rtt_ms: u32) {
        let wait_ms = (rtt_ms / 2).clamp(50, 150) as u64;
        self.reorder_timeout = Duration::from_millis(wait_ms);
    }

    pub fn clear(&mut self) {
        self.displays.clear();
    }

    pub fn has_buffered_reorder(&self) -> bool {
        self.displays.values().any(|d| !d.reorder_buf.is_empty())
    }

    /// Processes a video frame received on the reliable stream.
    ///
    /// Returns `(accept_reliable_frame, ready_buffered_datagrams, clear_reassembler_stream)`.
    /// Reliable keyframes always reset the decoder state cleanly and unlock the next GOP.
    pub fn on_reliable_video_frame(
        &mut self,
        display: i32,
        codec_state: S,
        is_keyframe: bool,
        now: Instant,
    ) -> (bool, Vec<Vec<u8>>, bool) {
        let entry = self.displays.entry(display).or_default();
        let codec_changed = entry.codec_state != Some(codec_state);
        if codec_changed {
            entry.codec_state = Some(codec_state);
        }
        if !is_keyframe && !codec_changed {
            // Never let a stale reliable non-keyframe (e.g. from a legacy server fallback)
            // corrupt the decoder while waiting for a keyframe or after newer datagrams arrived.
            if entry.awaiting_keyframe || entry.last_delivered_frame_id > 0 {
                return (false, Vec::new(), false);
            }
            return (true, Vec::new(), false);
        }

        // Keyframe (or codec/size transition): clear stale reorder state and unlock the GOP.
        entry.awaiting_keyframe = false;
        entry.rejected_datagrams = 0;
        entry.reorder_buf.clear();

        // If a jumped generation's first datagram(s) just raced ahead of this reliable keyframe
        // (e.g. `gen=2 frame_id=1` arrived right before `gen=2`'s reliable keyframe), confirm
        // that generation in place instead of bumping `min_unlocked_generation` to `gen + 1`.
        let confirmed_speculative = !codec_changed
            && entry
                .speculative_gen
                .take()
                .map(|(spec_gen, spec_ts)| {
                    spec_gen == entry.accepted_generation
                        && now.saturating_duration_since(spec_ts) <= Duration::from_millis(500)
                        && entry.last_delivered_frame_id <= self.max_reorder_frames as u64
                })
                .unwrap_or(false);
        if confirmed_speculative {
            entry.keyframe_unlocked = false;
            entry.expected_frame_id = Some(entry.last_delivered_frame_id.saturating_add(1));
            return (true, Vec::new(), true);
        }

        entry.keyframe_unlocked = true;
        entry.expected_frame_id = None;
        if entry.server_bumps_gen_on_keyframe && entry.accepted_generation > 0 {
            entry.min_unlocked_generation = entry.accepted_generation.saturating_add(1);
        }

        // If datagrams of the exact next generation raced ahead of this reliable keyframe and
        // still contain frame_id == 1 fresh within 400ms, drain the contiguous prefix right
        // after the keyframe instead of forcing a redundant keyframe retry.
        let mut ready = Vec::new();
        if let Some((fg_gen, fg_codec, mut fg_map)) = entry.future_gen.take() {
            if fg_codec == codec_state && fg_gen > entry.accepted_generation {
                let fresh = fg_map
                    .get(&1)
                    .map(|(ts, _)| now.saturating_duration_since(*ts) <= Duration::from_millis(400))
                    .unwrap_or(false);
                if fresh {
                    entry.accepted_generation = fg_gen;
                    entry.keyframe_unlocked = false;
                    entry.last_delivered_frame_id = 0;
                    let mut next_id = 1u64;
                    while let Some((_, bytes)) = fg_map.remove(&next_id) {
                        entry.last_delivered_frame_id = next_id;
                        ready.push(bytes);
                        next_id = next_id.saturating_add(1);
                    }
                    entry.expected_frame_id = Some(next_id);
                    // Preserve any remaining future frames in `reorder_buf`.
                    entry.reorder_buf = fg_map;
                }
            }
        }

        (true, ready, true)
    }

    /// Marks an explicit frame loss (e.g. `MediaReassembler` expiration) for `display`.
    /// Returns `true` when the caller should send a keyframe refresh request.
    pub fn on_frame_loss(&mut self, display: i32) -> bool {
        let entry = self.displays.entry(display).or_default();
        if entry.codec_state.is_none() {
            return false;
        }
        entry.awaiting_keyframe = true;
        entry.keyframe_unlocked = false;
        entry.expected_frame_id = None;
        entry.reorder_buf.clear();
        entry.speculative_gen = None;
        entry.rejected_datagrams = 0;
        true
    }

    /// Expires stalled reorder buffers when a missing `frame_id` (e.g. 100% burst loss never
    /// observed by `MediaReassembler`) fails to arrive within `reorder_timeout`.
    /// Returns displays that transitioned to `awaiting_keyframe` and need a keyframe request.
    pub fn poll_timeouts(&mut self, now: Instant) -> Vec<i32> {
        let timeout = self.reorder_timeout;
        let mut need_keyframe_displays = Vec::new();
        for (&display, entry) in self.displays.iter_mut() {
            let Some((_, (first_ts, _))) = entry.reorder_buf.iter().next() else {
                continue;
            };
            if now.saturating_duration_since(*first_ts) > timeout {
                entry.awaiting_keyframe = true;
                entry.keyframe_unlocked = false;
                entry.expected_frame_id = None;
                entry.reorder_buf.clear();
                entry.speculative_gen = None;
                entry.rejected_datagrams = 0;
                need_keyframe_displays.push(display);
            }
        }
        need_keyframe_displays
    }

    /// Processes a reassembled unreliable video datagram.
    pub fn on_datagram_video_frame(
        &mut self,
        display: i32,
        codec_state: S,
        generation: i64,
        frame_id: u64,
        flags: u16,
        frame_bytes: Vec<u8>,
        now: Instant,
    ) -> MediaOrderingDecision {
        let mut decision = MediaOrderingDecision::default();
        let entry = self.displays.entry(display).or_default();
        if (flags & MEDIA_FLAG_GOP_GEN) != 0 {
            entry.server_bumps_gen_on_keyframe = true;
        }

        // Reject frames from an older generation unconditionally, but if inbound datagrams
        // keep getting rejected past `max_reorder_frames` (e.g. generation desync), request a
        // fresh keyframe instead of deadlocking silently at 0 FPS.
        if generation < entry.accepted_generation || generation < entry.min_unlocked_generation {
            entry.rejected_datagrams = entry.rejected_datagrams.saturating_add(1);
            if entry.rejected_datagrams > self.max_reorder_frames {
                entry.rejected_datagrams = 0;
                decision.need_keyframe = true;
            }
            return decision;
        }

        // If the reliable keyframe for a newer generation hasn't arrived yet, NEVER decode
        // future-GOP P-frames against the old GOP's reference buffer. Stage only a small fresh
        // prefix (`frame_id <= max_reorder_frames`) so it can drain cleanly once the keyframe lands.
        if entry.codec_state != Some(codec_state)
            || (generation > entry.accepted_generation && !entry.keyframe_unlocked)
        {
            if frame_id >= 1 && frame_id <= self.max_reorder_frames as u64 {
                let replace = match &entry.future_gen {
                    Some((fg, fc, _)) => generation > *fg || *fc != codec_state,
                    None => true,
                };
                if replace {
                    entry.future_gen = Some((generation, codec_state, BTreeMap::new()));
                }
                if let Some((fg, _, map)) = entry.future_gen.as_mut() {
                    if *fg == generation && map.len() < self.max_reorder_frames {
                        map.entry(frame_id).or_insert((now, frame_bytes));
                    }
                }
            }
            entry.rejected_datagrams = entry.rejected_datagrams.saturating_add(1);
            if entry.rejected_datagrams > self.max_reorder_frames {
                entry.rejected_datagrams = 0;
                decision.need_keyframe = true;
            }
            return decision;
        }

        // If we are waiting for a clean keyframe after prior loss, drop all P-frames AND keep
        // requesting a keyframe (caller throttles PLI to ~500ms) so a dropped or throttled
        // refresh can never leave the session deadlocked at 0 FPS.
        if entry.awaiting_keyframe {
            decision.need_keyframe = true;
            return decision;
        }

        // Unlocking a fresh generation right after a reliable keyframe arrived.
        if generation > entry.accepted_generation {
            let prev_accepted = entry.accepted_generation;
            entry.accepted_generation = generation;
            entry.min_unlocked_generation = generation;
            entry.keyframe_unlocked = false;
            entry.last_delivered_frame_id = 0;
            entry.speculative_gen = if entry.server_bumps_gen_on_keyframe
                && generation > prev_accepted.saturating_add(1)
            {
                Some((generation, now))
            } else {
                None
            };
            // New servers (`MEDIA_FLAG_GOP_GEN`) strictly reset per-display `frame_id` to `1`
            // on every keyframe. Legacy servers keep a connection-wide counter (e.g. `571`
            // after a hot switch), so anchor on the first arriving `frame_id` for legacy peers.
            entry.expected_frame_id = if entry.server_bumps_gen_on_keyframe {
                Some(1)
            } else {
                Some(frame_id)
            };
            entry.reorder_buf.clear();
            decision.drop_generation_below = Some(generation);
        } else if entry.keyframe_unlocked {
            // Same generation after reliable keyframe (legacy server that doesn't bump gen on
            // keyframes). Keep `keyframe_unlocked` true if a newer generation arrives right after
            // so a late old-GOP datagram can never lock out the bumped generation.
            if frame_id <= entry.last_delivered_frame_id {
                return decision;
            }
            entry.last_delivered_frame_id = frame_id;
            entry.expected_frame_id = Some(frame_id.saturating_add(1));
            entry.rejected_datagrams = 0;
            decision.deliver.push(frame_bytes);
            return decision;
        }

        let expected = entry
            .expected_frame_id
            .unwrap_or_else(|| entry.last_delivered_frame_id.saturating_add(1));

        if frame_id < expected || frame_id <= entry.last_delivered_frame_id {
            // Stale / duplicate / late out-of-order frame: NEVER overwrite a newer frame.
            return decision;
        }

        if frame_id == expected {
            entry.last_delivered_frame_id = frame_id;
            entry.rejected_datagrams = 0;
            decision.deliver.push(frame_bytes);
            let mut next_id = frame_id.saturating_add(1);
            while let Some((_, bytes)) = entry.reorder_buf.remove(&next_id) {
                entry.last_delivered_frame_id = next_id;
                decision.deliver.push(bytes);
                next_id = next_id.saturating_add(1);
            }
            entry.expected_frame_id = Some(next_id);
            return decision;
        }

        // `frame_id > expected`: buffer briefly in case `expected` is merely reordered or
        // finishing FEC recovery; if the gap exceeds our window, freeze & request keyframe.
        let gap = frame_id.saturating_sub(expected) as usize;
        if gap > self.max_reorder_frames || entry.reorder_buf.len() >= self.max_reorder_frames {
            entry.awaiting_keyframe = true;
            entry.keyframe_unlocked = false;
            entry.expected_frame_id = None;
            entry.reorder_buf.clear();
            decision.need_keyframe = true;
            return decision;
        }
        entry.reorder_buf.entry(frame_id).or_insert((now, frame_bytes));

        // Also check if the earliest buffered frame has already waited past `reorder_timeout`.
        if let Some((_, (first_ts, _))) = entry.reorder_buf.iter().next() {
            if now.saturating_duration_since(*first_ts) > self.reorder_timeout {
                entry.awaiting_keyframe = true;
                entry.keyframe_unlocked = false;
                entry.expected_frame_id = None;
                entry.reorder_buf.clear();
                decision.need_keyframe = true;
            }
        }
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fragment(payload: &[u8], fec_group: usize) -> Vec<MediaPacket> {
        fragment_frame(7, 99, 4, MEDIA_FLAG_KEYFRAME, payload, 1200, fec_group).unwrap()
    }

    #[test]
    fn media_packet_roundtrips_and_rejects_bad_fragments() {
        let packet = MediaPacket {
            stream_id: 7,
            frame_id: 99,
            generation: 4,
            fragment_index: 1,
            fragment_count: 3,
            flags: 2,
            frame_bytes: 2400,
            fec_data_count: 0,
            fragment_payload: 800,
            fec_parity_index: 0,
            fec_parity_count: 0,
            payload: Bytes::from_static(b"fragment"),
        };
        let encoded = packet.encode().unwrap();
        assert_eq!(MediaPacket::decode(&encoded).unwrap(), packet);
        let invalid = MediaPacket {
            fragment_index: 3,
            ..packet
        };
        assert!(invalid.encode().is_err());
        let oversized = MediaPacket {
            payload: Bytes::from(vec![0u8; MEDIA_FRAGMENT_PAYLOAD_MAX + 1]),
            ..MediaPacket::decode(&encoded).unwrap()
        };
        assert!(oversized.encode().is_err());
    }

    #[test]
    fn transport_labels_keep_path_metadata_consistent() {
        assert!(TransportKind::QuicDirect.is_direct());
        assert!(!TransportKind::QuicRelay.is_direct());
        assert!(TransportKind::QuicRelay.is_udp());
        assert_eq!(TransportKind::QuicRelay.label(), "QUIC relay");
    }

    #[test]
    fn route_priority_orders_direct_and_ipv6_first() {
        let quic_v6 = TransportCandidate::for_route(TransportKind::QuicDirect, IpFamily::V6, true);
        let quic_v4 = TransportCandidate::for_route(TransportKind::QuicDirect, IpFamily::V4, true);
        let kcp_v6 = TransportCandidate::for_route(TransportKind::KcpDirect, IpFamily::V6, true);
        let tcp_v4 = TransportCandidate::for_route(TransportKind::Tcp, IpFamily::V4, true);
        let relay = TransportCandidate::for_route(TransportKind::KcpRelay, IpFamily::V4, false);
        assert!(quic_v6.priority < quic_v4.priority);
        assert!(quic_v4.priority < kcp_v6.priority);
        assert!(kcp_v6.priority < tcp_v4.priority);
        assert!(tcp_v4.priority < relay.priority);
        assert_eq!(quic_v6.kind, TransportKind::QuicDirect);
        assert_eq!(quic_v6.family, IpFamily::V6);
    }

    #[test]
    fn fragments_reassemble_out_of_order_and_ignore_duplicates() {
        let frame: Vec<u8> = (0..5000u32).map(|value| value as u8).collect();
        let packets = fragment(&frame, 0);
        assert!(packets.len() >= 4);
        assert!(packets
            .iter()
            .all(|packet| packet.encode().unwrap().len() <= MEDIA_DATAGRAM_MAX));
        let mut reassembler = MediaReassembler::default();
        let now = Instant::now();
        let mut assembled = None;
        for (position, packet) in packets.iter().rev().enumerate() {
            if position == 0 {
                assert!(reassembler.push(packet.clone(), now).is_none());
            }
            if let Some(frame) = reassembler.push(packet.clone(), now) {
                assembled = Some(frame);
            }
        }
        let assembled = assembled.expect("frame reassembled");
        assert_eq!(assembled.frame, frame);
        assert_eq!(assembled.flags & MEDIA_FLAG_KEYFRAME, MEDIA_FLAG_KEYFRAME);
        assert_eq!(reassembler.stats().duplicate_fragments, 1);
        assert_eq!(reassembler.stats().completed_frames, 1);
    }

    #[test]
    fn xor_parity_recovers_one_missing_fragment() {
        let frame: Vec<u8> = (0..7000u32).map(|value| value as u8).collect();
        let packets = fragment(&frame, 4);
        let parity = packets.iter().find(|packet| packet.is_parity()).unwrap();
        let missing_index = 2usize;
        let mut reassembler = MediaReassembler::default();
        let now = Instant::now();
        let mut assembled = None;
        for packet in &packets {
            if packet.fragment_index as usize == missing_index && !packet.is_parity() {
                continue;
            }
            if let Some(frame) = reassembler.push(packet.clone(), now) {
                assembled = Some(frame);
            }
        }
        assert_eq!(parity.fec_data_count, 4);
        assert_eq!(packets.len(), 9);
        let assembled = assembled.expect("parity recovered the frame");
        assert_eq!(assembled.frame, frame);
        assert_eq!(reassembler.stats().recovered_fragments, 1);
    }

    #[test]
    fn missing_fragment_expires_and_old_generations_are_dropped() {
        let mut reassembler = MediaReassembler::new(Duration::from_millis(10), 1 << 20, 8);
        let start = Instant::now();
        // A frame with a deliberately missing first fragment stays buffered.
        let frame: Vec<u8> = (0..3000u32).map(|value| value as u8).collect();
        let incomplete = fragment(&frame, 0);
        for packet in incomplete.iter().skip(1) {
            assert!(reassembler.push(packet.clone(), start).is_none());
        }
        assert_eq!(reassembler.buffered_frames(), 1);
        // Any traffic after the deadline drops the stale assembly instead of stalling decode.
        let newer = fragment_frame(7, 101, 4, 0, b"newer", 1200, 0).unwrap();
        assert!(reassembler
            .push(newer[0].clone(), start + Duration::from_millis(20))
            .is_some());
        assert_eq!(reassembler.buffered_frames(), 0);
        assert!(reassembler.stats().expired_frames >= 1);
        // An incomplete older generation is dropped when the transport epoch advances.
        let older = fragment_frame(7, 102, 4, 0, &frame, 1200, 0).unwrap();
        for packet in older.iter().skip(1) {
            assert!(reassembler.push(packet.clone(), start).is_none());
        }
        assert_eq!(reassembler.buffered_frames(), 1);
        reassembler.drop_generation_below(7, 5);
        assert_eq!(reassembler.buffered_frames(), 0);
    }

    #[test]
    fn assembler_rejects_frames_beyond_its_bound() {
        let frame = vec![1u8; 4096];
        let packets = fragment(&frame, 0);
        let mut reassembler = MediaReassembler::new(Duration::from_secs(1), 1024, 4);
        let now = Instant::now();
        for packet in packets {
            assert!(reassembler.push(packet, now).is_none());
        }
        assert_eq!(reassembler.buffered_frames(), 0);
    }
    struct SamplerStats {
        rtt_ms: std::sync::atomic::AtomicU32,
        sent: std::sync::atomic::AtomicU64,
        lost: std::sync::atomic::AtomicU64,
    }

    impl SamplerStats {
        fn new(rtt_ms: u32, sent: u64, lost: u64) -> Self {
            Self {
                rtt_ms: std::sync::atomic::AtomicU32::new(rtt_ms),
                sent: std::sync::atomic::AtomicU64::new(sent),
                lost: std::sync::atomic::AtomicU64::new(lost),
            }
        }

        fn update(&self, rtt_ms: u32, sent: u64, lost: u64) {
            self.rtt_ms
                .store(rtt_ms, std::sync::atomic::Ordering::Relaxed);
            self.sent.store(sent, std::sync::atomic::Ordering::Relaxed);
            self.lost.store(lost, std::sync::atomic::Ordering::Relaxed);
        }
    }

    impl hbb_common::media_datagram::MediaDatagramStats for SamplerStats {
        fn rtt(&self) -> Option<Duration> {
            Some(Duration::from_millis(
                self.rtt_ms.load(std::sync::atomic::Ordering::Relaxed) as u64,
            ))
        }

        fn sent_packets(&self) -> u64 {
            self.sent.load(std::sync::atomic::Ordering::Relaxed)
        }

        fn lost_packets(&self) -> u64 {
            self.lost.load(std::sync::atomic::Ordering::Relaxed)
        }
    }

    #[test]
    fn transport_sampler_reports_jitter_and_window_loss() {
        let stats = std::sync::Arc::new(SamplerStats::new(20, 100, 5));
        let handle = hbb_common::media_datagram::MediaDatagramStatsHandle::new(stats.clone());
        let mut sampler = TransportStatsSampler::new(handle, 7);
        let first = sampler.sample();
        assert_eq!(first.rtt_ms, 20);
        assert_eq!(first.raw_loss_ppm, 50_000);
        assert_eq!(first.transport_epoch, 7);
        stats.update(30, 200, 10);
        let second = sampler.sample();
        assert_eq!(second.rtt_ms, 30);
        assert_eq!(second.jitter_ms, 2);
        assert_eq!(second.raw_loss_ppm, 50_000);
    }

    #[test]
    fn media_loss_sampler_uses_window_deltas() {
        let mut sampler = MediaLossSampler::default();
        let first = MediaReassemblyStats {
            received_datagrams: 100,
            recovered_fragments: 5,
            completed_frames: 10,
            expired_frames: 1,
            ..Default::default()
        };
        assert_eq!(sampler.sample(first), (50_000, 90_909));
        let second = MediaReassemblyStats {
            received_datagrams: 200,
            recovered_fragments: 15,
            completed_frames: 20,
            expired_frames: 1,
            ..Default::default()
        };
        assert_eq!(sampler.sample(second), (100_000, 0));
    }

    #[test]
    fn trailing_xor_parity_after_completed_frame_does_not_expire() {
        let payload: Vec<u8> = (0..(MEDIA_FRAGMENT_PAYLOAD_MAX * 3 + 123))
            .map(|i| (i % 251) as u8)
            .collect();
        let packets = fragment_frame(
            0,
            42,
            1,
            0,
            &payload,
            MEDIA_DATAGRAM_MAX,
            MEDIA_FEC_DEFAULT_GROUP,
        )
        .unwrap();
        assert!(packets.iter().any(|p| p.is_parity()));

        let mut reassembler = MediaReassembler::new(Duration::from_millis(120), 32 << 20, 64);
        let t0 = Instant::now();
        let mut assembled = None;
        for packet in packets {
            if let Some(frame) = reassembler.push(packet, t0) {
                assembled = Some(frame);
            }
        }
        assert_eq!(assembled.unwrap().frame.as_slice(), payload.as_slice());
        assert_eq!(reassembler.buffered_frames(), 0);

        // Push another frame well past the reassembly timeout so expire() runs.
        let later = t0 + Duration::from_secs(1);
        let next = fragment_frame(0, 43, 1, 0, b"next", MEDIA_DATAGRAM_MAX, 0).unwrap();
        for packet in next {
            reassembler.push(packet, later);
        }
        let stats = reassembler.stats();
        assert_eq!(stats.completed_frames, 2);
        assert_eq!(stats.expired_frames, 0);
        assert_eq!(stats.duplicate_fragments, 0);
    }

    #[test]
    fn rs_fec_recovers_four_missing_fragments_via_wire_roundtrip() {
        let payload: Vec<u8> = (0..(MEDIA_FRAGMENT_PAYLOAD_MAX * 14 + 321))
            .map(|i| ((i * 29 + 7) % 253) as u8)
            .collect();
        let packets =
            fragment_frame_rs(0, 77, 2, 0, &payload, MEDIA_DATAGRAM_MAX, 35, 2).unwrap();
        let data_count = packets.iter().filter(|p| !p.is_parity()).count();
        let parity_count = packets.iter().filter(|p| p.is_rs_parity()).count();
        assert_eq!(data_count, 15);
        assert!(parity_count >= 5, "expected >= 5 RS parity packets, got {parity_count}");

        // Drop 4 arbitrary data fragments (including first and short final fragment).
        let dropped = [0u16, 4, 9, (data_count - 1) as u16];
        let mut reassembler = MediaReassembler::default();
        let now = Instant::now();
        let mut assembled = None;
        for packet in packets {
            if !packet.is_parity() && dropped.contains(&packet.fragment_index) {
                continue;
            }
            let wire = packet.encode().unwrap();
            let decoded = MediaPacket::decode(&wire).unwrap();
            if let Some(frame) = reassembler.push(decoded, now) {
                assembled = Some(frame);
            }
        }
        let assembled = assembled.expect("RS-FEC must recover 4 dropped fragments");
        assert_eq!(assembled.frame, payload);
        assert_eq!(reassembler.stats().recovered_fragments, 4);
    }

    #[test]
    fn transport_policy_parses_paths_ip_families_and_protocols() {
        let p2p_v6_quic = TransportPolicy::parse_compact("p2p|ipv6|quic");
        assert_eq!(p2p_v6_quic.path, PathMode::P2pOnly);
        assert_eq!(p2p_v6_quic.ip, IpPreference::V6Only);
        assert_eq!(p2p_v6_quic.protocol, ProtocolPreference::Quic);
        assert!(p2p_v6_quic.allow_direct());
        assert!(!p2p_v6_quic.allow_relay_fallback());
        assert!(!p2p_v6_quic.allow_ipv4());
        assert!(p2p_v6_quic.allow_ipv6());
        assert!(p2p_v6_quic.allow_quic_direct());
        assert_eq!(p2p_v6_quic.to_compact(), "p2p|ipv6|quic");

        let kcp_relay = TransportPolicy::from_peer_and_global("", "ipv4", "kcp-relay", false);
        assert_eq!(kcp_relay.path, PathMode::RelayOnly);
        assert!(kcp_relay.is_relay_forced());
        assert!(!kcp_relay.allow_direct());
        assert!(kcp_relay.allow_kcp_relay());
        assert!(!kcp_relay.allow_quic_relay());
        assert!(kcp_relay.prefer_ipv4_for_relay(false));

        let lan = TransportPolicy::parse_compact("lan|auto|auto");
        assert!(lan.is_lan_only());
        assert!(!lan.allow_relay_fallback());
        assert!(is_lan_ip("192.168.1.50".parse().unwrap()));
        assert!(is_lan_ip("10.0.0.8".parse().unwrap()));
        assert!(is_lan_ip("fe80::1".parse().unwrap()));
        assert!(is_lan_ip("fd12:3456::1".parse().unwrap()));
        assert!(!is_lan_ip("8.8.8.8".parse().unwrap()));
    }

    #[test]
    fn hot_switch_outcome_rejects_silent_tcp_downgrade() {
        let kcp_relay = TransportPolicy::parse_compact("relay|auto|kcp-relay");
        assert!(kcp_relay
            .verify_hot_switch_outcome(TransportKind::KcpRelay, false, IpFamily::V4)
            .is_ok());
        assert!(kcp_relay
            .verify_hot_switch_outcome(TransportKind::TcpRelay, false, IpFamily::V4)
            .is_err());

        let quic_relay = TransportPolicy::parse_compact("relay|auto|quic-relay");
        assert!(quic_relay
            .verify_hot_switch_outcome(TransportKind::QuicRelay, false, IpFamily::V6)
            .is_ok());
        assert!(quic_relay
            .verify_hot_switch_outcome(TransportKind::TcpRelay, false, IpFamily::V4)
            .is_err());

        let webrtc = TransportPolicy::parse_compact("auto|auto|webrtc");
        assert!(webrtc
            .verify_hot_switch_outcome(TransportKind::WebRtc, true, IpFamily::V4)
            .is_ok());
        assert!(webrtc
            .verify_hot_switch_outcome(TransportKind::TcpRelay, false, IpFamily::V4)
            .is_err());

        let p2p_v6 = TransportPolicy::parse_compact("p2p|ipv6|auto");
        assert!(p2p_v6
            .verify_hot_switch_outcome(TransportKind::QuicDirect, true, IpFamily::V6)
            .is_ok());
        assert!(p2p_v6
            .verify_hot_switch_outcome(TransportKind::QuicDirect, true, IpFamily::V4)
            .is_err());
        assert!(p2p_v6
            .verify_hot_switch_outcome(TransportKind::QuicRelay, false, IpFamily::V6)
            .is_err());

        // Peer-card force_relay_flag MUST override P2P/LAN-only to avoid unattended host lockout.
        let forced_over_p2p = TransportPolicy::from_peer_and_global("p2p", "auto", "quic", true);
        assert_eq!(forced_over_p2p.path, PathMode::ForceRelay);
        assert!(forced_over_p2p.is_relay_forced());
        let forced_over_lan = TransportPolicy::from_peer_and_global("lan", "auto", "auto", true);
        assert_eq!(forced_over_lan.path, PathMode::ForceRelay);
    }

    #[test]
    fn media_ordering_gate_reorders_blocks_stale_and_recovers_missing_pframes() {
        let mut gate = MediaVideoOrderingGate::<(u8, i32, i32)>::default();
        let vp9 = (1u8, 1440, 900);
        let t0 = Instant::now();

        // Datagram arriving before initial keyframe is held, never delivered early.
        let early = gate.on_datagram_video_frame(0, vp9, 1, 1, MEDIA_FLAG_GOP_GEN, b"p1".to_vec(), t0);
        assert!(early.deliver.is_empty());
        assert!(!early.need_keyframe);

        // Reliable keyframe unlocks gen=1 and drains staged contiguous p1.
        let (accept_kf, drained, clear_stream) =
            gate.on_reliable_video_frame(0, vp9, true, t0 + Duration::from_millis(20));
        assert!(accept_kf);
        assert!(clear_stream);
        assert_eq!(drained, vec![b"p1".to_vec()]);

        // Out-of-order p3 arrives before p2 -> buffered, NOT delivered before p2!
        let d3 = gate.on_datagram_video_frame(
            0,
            vp9,
            1,
            3,
            MEDIA_FLAG_GOP_GEN,
            b"p3".to_vec(),
            t0 + Duration::from_millis(30),
        );
        assert!(d3.deliver.is_empty());
        assert!(!d3.need_keyframe);

        // p2 arrives -> delivers [p2, p3] in strict monotonic order!
        let d2 = gate.on_datagram_video_frame(
            0,
            vp9,
            1,
            2,
            MEDIA_FLAG_GOP_GEN,
            b"p2".to_vec(),
            t0 + Duration::from_millis(40),
        );
        assert_eq!(d2.deliver, vec![b"p2".to_vec(), b"p3".to_vec()]);

        // Late/duplicate old frame p1 MUST be dropped (never overwrites p3).
        let stale = gate.on_datagram_video_frame(
            0,
            vp9,
            1,
            1,
            MEDIA_FLAG_GOP_GEN,
            b"stale-p1".to_vec(),
            t0 + Duration::from_millis(50),
        );
        assert!(stale.deliver.is_empty());

        // p4 is 100% lost; p5 arrives and waits past reorder timeout -> triggers keyframe & freezes.
        let d5 = gate.on_datagram_video_frame(
            0,
            vp9,
            1,
            5,
            MEDIA_FLAG_GOP_GEN,
            b"p5".to_vec(),
            t0 + Duration::from_millis(60),
        );
        assert!(d5.deliver.is_empty());
        let timed_out = gate.poll_timeouts(t0 + Duration::from_millis(200));
        assert_eq!(timed_out, vec![0]);

        // Subsequent broken P-frames while awaiting keyframe MUST be dropped AND keep signaling
        // `need_keyframe` so a throttled/lost PLI can never deadlock the stream at 0 FPS.
        let d6 = gate.on_datagram_video_frame(
            0,
            vp9,
            1,
            6,
            MEDIA_FLAG_GOP_GEN,
            b"p6".to_vec(),
            t0 + Duration::from_millis(210),
        );
        assert!(d6.deliver.is_empty());
        assert!(d6.need_keyframe);

        // New reliable keyframe (gen 2) recovers cleanly; old gen 1 P-frames are rejected.
        let (accept_kf2, _, _) =
            gate.on_reliable_video_frame(0, vp9, true, t0 + Duration::from_millis(250));
        assert!(accept_kf2);
        let old_gen = gate.on_datagram_video_frame(
            0,
            vp9,
            1,
            7,
            MEDIA_FLAG_GOP_GEN,
            b"old-gen".to_vec(),
            t0 + Duration::from_millis(260),
        );
        assert!(old_gen.deliver.is_empty());
        let new_p1 = gate.on_datagram_video_frame(
            0,
            vp9,
            2,
            1,
            MEDIA_FLAG_GOP_GEN,
            b"g2-p1".to_vec(),
            t0 + Duration::from_millis(270),
        );
        assert_eq!(new_p1.deliver, vec![b"g2-p1".to_vec()]);
        assert_eq!(new_p1.drop_generation_below, Some(2));

        // Legacy server (no MEDIA_FLAG_GOP_GEN, e.g. fixed14 after hot switch starting at frame 571):
        // must anchor on frame 571 instead of locking at 0 FPS expecting frame 1.
        let mut legacy_gate = MediaVideoOrderingGate::<(u8, i32, i32)>::default();
        let (accept_lkf, _, _) = legacy_gate.on_reliable_video_frame(0, vp9, true, t0);
        assert!(accept_lkf);
        let legacy_571 = legacy_gate.on_datagram_video_frame(
            0,
            vp9,
            1,
            571,
            0,
            b"legacy-571".to_vec(),
            t0 + Duration::from_millis(10),
        );
        assert_eq!(legacy_571.deliver, vec![b"legacy-571".to_vec()]);
        assert!(!legacy_571.need_keyframe);
    }

    #[test]
    fn media_video_ordering_gate_avoids_speculative_gen_self_lock_and_recovers_desync() {
        let mut gate = MediaVideoOrderingGate::<(u8, i32, i32)>::default();
        let t0 = Instant::now();
        let av1 = (4u8, 2560, 1440);

        // 1. Reliable keyframe for gen 1 lands; gen 1 produces no datagrams before gen 2 starts.
        let (accept_kf1, _, _) = gate.on_reliable_video_frame(0, av1, true, t0);
        assert!(accept_kf1);

        // 2. gen=2 frame_id=1 races ahead of gen=2's reliable keyframe while keyframe_unlocked=true.
        let g2_p1 = gate.on_datagram_video_frame(
            0,
            av1,
            2,
            1,
            MEDIA_FLAG_GOP_GEN,
            b"g2-p1".to_vec(),
            t0 + Duration::from_millis(5),
        );
        assert_eq!(g2_p1.deliver, vec![b"g2-p1".to_vec()]);
        assert!(!g2_p1.need_keyframe);

        // 3. gen=2's reliable keyframe lands right after: must confirm gen=2 instead of
        //    poisoning min_unlocked_generation = 3 and locking out gen=2 frame_id=2..∞.
        let (accept_kf2, _, _) =
            gate.on_reliable_video_frame(0, av1, true, t0 + Duration::from_millis(10));
        assert!(accept_kf2);

        let g2_p2 = gate.on_datagram_video_frame(
            0,
            av1,
            2,
            2,
            MEDIA_FLAG_GOP_GEN,
            b"g2-p2".to_vec(),
            t0 + Duration::from_millis(20),
        );
        assert_eq!(g2_p2.deliver, vec![b"g2-p2".to_vec()]);
        assert!(!g2_p2.need_keyframe);

        // 4. Even if a future generation's datagrams arrive continuously without their reliable
        //    keyframe (desync), > max_reorder_frames rejected datagrams must request a keyframe
        //    (event-driven; never triggered on static screens with 0 datagrams).
        let mut requested_pli = false;
        for fid in 1..=7u64 {
            let d = gate.on_datagram_video_frame(
                0,
                av1,
                3,
                fid,
                MEDIA_FLAG_GOP_GEN,
                format!("g3-p{fid}").into_bytes(),
                t0 + Duration::from_millis(30 + fid * 10),
            );
            assert!(d.deliver.is_empty());
            if d.need_keyframe {
                requested_pli = true;
            }
        }
        assert!(requested_pli);
    }
}