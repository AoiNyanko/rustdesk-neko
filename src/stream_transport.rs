use hbb_common::{
    anyhow::{bail, Result},
    bytes::Bytes,
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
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
        out.extend_from_slice(&[0u8; 2]);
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
            payload,
        })
    }

    pub fn is_parity(&self) -> bool {
        self.flags & MEDIA_FLAG_FEC_PARITY != 0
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
                payload: parity,
            });
        }
    }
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

fn config_flag(key: &str) -> bool {
    let user = hbb_common::config::UserDefaultConfig::load().get(key);
    let value = if user.is_empty() {
        hbb_common::config::Config::get_option(key)
    } else {
        user
    };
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
    parity: HashMap<u16, (u16, Bytes)>,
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
        Self::new(Duration::from_millis(120), 32 << 20, 64)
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
                if packet.is_parity() {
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
}