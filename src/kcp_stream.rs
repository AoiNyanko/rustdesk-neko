use hbb_common::{
    anyhow,
    bytes::{Bytes, BytesMut},
    bytes_codec::BytesCodec,
    config, log,
    tcp::{DynTcpStream, FramedStream},
    tokio::{self, net::UdpSocket, sync::mpsc, sync::oneshot},
    udp_relay::{self, UdpRelaySocket, UdpRelayStats, UdpRelayStatsCounters},
    tokio_util, ResultType, Stream,
};
use kcp_sys::{
    endpoint::{ConnId, KcpEndpoint},
    packet_def::{KcpPacket, KcpPacketHeader},
    stream,
};
use std::{net::SocketAddr, sync::Arc};

pub struct KcpStream {
    endpoint: KcpEndpoint,
    conn_id: ConnId,
    stop_sender: Option<oneshot::Sender<()>>,
    udp_relay_stats: Option<Arc<UdpRelayStatsCounters>>,
}

const KCP_IO_ERR_LOG_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);
static KCP_SEND_ERR_LOG: hbb_common::log_throttle::LogThrottle =
    hbb_common::log_throttle::LogThrottle::new(KCP_IO_ERR_LOG_INTERVAL);
static KCP_RECV_ERR_LOG: hbb_common::log_throttle::LogThrottle =
    hbb_common::log_throttle::LogThrottle::new(KCP_IO_ERR_LOG_INTERVAL);

enum KcpRole {
    Accept,
    Connect,
}

enum KcpIo {
    Direct(Arc<UdpSocket>),
    Relay(UdpRelaySocket),
}

impl KcpIo {
    fn local_addr(&self) -> SocketAddr {
        match self {
            Self::Direct(socket) => socket.local_addr().ok(),
            Self::Relay(relay) => Some(relay.local_addr),
        }
        .unwrap_or(config::Config::get_any_listen_addr(true))
    }
}

impl KcpStream {
    // Opt in to KCP's built-in congestion window (nc=0) instead of the pure turbo profile
    // (nc=1) that has always shipped; see `get_kcp_cc_enabled` for why this is not the default.
    // Sender-side only, so no wire negotiation is needed and either peer may run either profile.
    // Requires kcp-sys from the `rustdesk-patches` branch, which wires the config factory into
    // connection setup (on older revs the factory was stored but never consulted).
    fn apply_kcp_config(endpoint: &mut KcpEndpoint) {
        endpoint.set_kcp_config_factory(Box::new(|conv| {
            let mut config = kcp_sys::ffi_safe::KcpConfig::new_turbo(conv);
            // Align with GameViewer low-latency streaming profile:
            // aggressive update interval (5ms), 1-dup-ACK fastresend, high BDP window,
            // and larger direct MTU (1350) to reduce fragment burst pressure on LAN/WAN.
            config.mtu = Some(1350);
            config.sndwnd = Some(1024);
            config.rcvwnd = Some(1024);
            config.nodelay = Some(1);
            config.interval = Some(5);
            config.resend = Some(1);
            config.nc = Some(if crate::get_kcp_cc_enabled() { 0 } else { 1 });
            config
        }));
    }

    fn apply_relay_kcp_config(endpoint: &mut KcpEndpoint) {
        endpoint.set_kcp_config_factory(Box::new(|conv| {
            let mut config = kcp_sys::ffi_safe::KcpConfig::new_turbo(conv);
            // KcpPacket prepends a 14-byte session header outside the KCP MTU,
            // keeping the total frame inside RDU2's 1200-byte UDP relay payload limit.
            config.mtu = Some(1200 - 14);
            config.sndwnd = Some(1024);
            config.rcvwnd = Some(1024);
            config.nodelay = Some(1);
            config.interval = Some(5);
            config.resend = Some(1);
            config.nc = Some(if crate::get_kcp_cc_enabled() { 0 } else { 1 });
            config
        }));
    }

    /// How long since a valid packet was last received from the peer, or `None` once the
    /// connection is gone. Answered by the KCP endpoint's own tasks, not by the session's read
    /// loop, so it stays meaningful while that loop is busy sending a large message; and the
    /// endpoint pings an idle peer often enough that silence here means the peer, not quiet.
    pub fn peer_silent_for(&self) -> Option<std::time::Duration> {
        self.endpoint.peer_silent_for(&self.conn_id)
    }

    fn create_framed(stream: stream::KcpStream, local_addr: Option<SocketAddr>) -> Stream {
        Stream::Tcp(FramedStream(
            tokio_util::codec::Framed::new(DynTcpStream(Box::new(stream)), BytesCodec::new()),
            local_addr.unwrap_or(config::Config::get_any_listen_addr(true)),
            None,
            0,
            None,
        ))
    }

    pub async fn accept(
        udp_socket: Arc<UdpSocket>,
        timeout: std::time::Duration,
        init_packet: Option<BytesMut>,
    ) -> ResultType<(Self, Stream)> {
        Self::establish(
            KcpRole::Accept,
            KcpIo::Direct(udp_socket),
            timeout,
            init_packet,
        )
        .await
    }

    pub async fn accept_via_udp_relay(
        relay_addr: SocketAddr,
        uuid: &str,
        key: &str,
        attempt: u32,
        timeout: std::time::Duration,
    ) -> ResultType<(Self, Stream)> {
        let relay = udp_relay::open_session(
            relay_addr, uuid, key, attempt, false, timeout,
        )
        .await?;
        Self::establish(KcpRole::Accept, KcpIo::Relay(relay), timeout, None).await
    }

    pub async fn connect_via_udp_relay(
        relay_addr: SocketAddr,
        uuid: &str,
        key: &str,
        attempt: u32,
        timeout: std::time::Duration,
    ) -> ResultType<(Self, Stream)> {
        let relay = udp_relay::open_session(
            relay_addr, uuid, key, attempt, true, timeout,
        )
        .await?;
        Self::establish(KcpRole::Connect, KcpIo::Relay(relay), timeout, None).await
    }

    pub fn udp_relay_stats(&self) -> Option<UdpRelayStats> {
        self.udp_relay_stats
            .as_ref()
            .map(|stats| stats.snapshot())
    }

    pub async fn connect(
        udp_socket: Arc<UdpSocket>,
        timeout: std::time::Duration,
    ) -> ResultType<(Self, Stream)> {
        Self::establish(
            KcpRole::Connect,
            KcpIo::Direct(udp_socket),
            timeout,
            None,
        )
        .await
    }

    async fn establish(
        role: KcpRole,
        io: KcpIo,
        timeout: std::time::Duration,
        init_packet: Option<BytesMut>,
    ) -> ResultType<(Self, Stream)> {
        let relay = matches!(&io, KcpIo::Relay(_));
        let mut endpoint = KcpEndpoint::new();
        if relay {
            Self::apply_relay_kcp_config(&mut endpoint);
        } else {
            Self::apply_kcp_config(&mut endpoint);
        }
        endpoint.run().await;

        let (input, output) = (
            endpoint.input_sender(),
            endpoint
                .output_receiver()
                .ok_or_else(|| anyhow::anyhow!("Failed to get output receiver"))?,
        );
        let (stop_sender, stop_receiver) = oneshot::channel();
        if let Some(packet) = init_packet {
            if packet.len() >= std::mem::size_of::<KcpPacketHeader>() {
                input.send(packet.into()).await?;
            }
        }
        let local_addr = io.local_addr();
        let udp_relay_stats = match io {
            KcpIo::Direct(udp_socket) => {
                hbb_common::udp::tune_udp_socket_buffers(
                    &udp_socket,
                    hbb_common::udp::STREAMING_UDP_BUF_BYTES,
                    hbb_common::udp::STREAMING_UDP_BUF_BYTES,
                );
                Self::kcp_io(udp_socket, input, output, stop_receiver).await;
                None
            }
            KcpIo::Relay(relay) => {
                Some(Self::kcp_relay_io(relay, input, output, stop_receiver))
            }
        };

        let conn_id = match role {
            KcpRole::Accept => tokio::time::timeout(timeout, endpoint.accept()).await??,
            KcpRole::Connect => endpoint.connect(timeout, 0, 0, Bytes::new()).await?,
        };
        if let Some(stream) = stream::KcpStream::new(&endpoint, conn_id) {
            Ok((
                Self {
                    endpoint,
                    conn_id,
                    stop_sender: Some(stop_sender),
                    udp_relay_stats,
                },
                Self::create_framed(stream, Some(local_addr)),
            ))
        } else {
            Err(anyhow::anyhow!("Failed to create KcpStream"))
        }
    }

    async fn kcp_io(
        udp_socket: Arc<UdpSocket>,
        input: mpsc::Sender<KcpPacket>,
        mut output: mpsc::Receiver<KcpPacket>,
        mut stop_receiver: oneshot::Receiver<()>,
    ) {
        let udp = udp_socket.clone();
        tokio::spawn(async move {
            let mut buf = vec![0; 1500];
            // Socket errors are ICMP unreachable on a connected UDP socket — advisory, and
            // routine while a hole forms — so treat them as loss and let KCP's pong timeout reap
            // a link that is really dead. One throttle PER DIRECTION: the error is reported once
            // and cleared, so send-ok/recv-err alternates and a shared counter never fires.
            loop {
                tokio::select! {
                    _ = &mut stop_receiver => {
                        log::debug!("KCP io loop received stop signal");
                        break;
                    }
                    Some(data) = output.recv() => {
                        if let Err(e) = udp.send(&data.inner()).await {
                            if let Some(n) = KCP_SEND_ERR_LOG.due() {
                                log::debug!("KCP send error x{n} (treated as loss), last: {e}");
                            }
                            if e.kind() != std::io::ErrorKind::WouldBlock {
                                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                            }
                        }
                    }
                    result = udp.recv_from(&mut buf) => {
                        match result {
                            Ok((size, _)) => {
                                if size < std::mem::size_of::<KcpPacketHeader>() {
                                    continue;
                                }
                                input
                                    .send(BytesMut::from(&buf[..size]).into())
                                    .await.ok();
                            }
                            Err(e) => {
                                if let Some(n) = KCP_RECV_ERR_LOG.due() {
                                    log::debug!("KCP recv error x{n} (treated as loss), last: {e}");
                                }
                                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                            }
                        }
                    }
                    else => {
                        log::debug!("KCP endpoint input closed");
                        break;
                    }
                }
            }
        });
    }
    fn kcp_relay_io(
        relay: UdpRelaySocket,
        input: mpsc::Sender<KcpPacket>,
        mut output: mpsc::Receiver<KcpPacket>,
        mut stop_receiver: oneshot::Receiver<()>,
    ) -> Arc<UdpRelayStatsCounters> {
        let stats = relay.stats.clone();
        let task_stats = stats.clone();
        let udp_relay::UdpRelaySocket {
            socket,
            channel,
            attempt,
            ..
        } = relay;
        tokio::spawn(async move {
            use std::sync::atomic::Ordering;
            use udp_relay::UdpRelayFrameKind;

            let mut buf = vec![0u8; udp_relay::UDP_RELAY_HEADER_LEN + udp_relay::UDP_RELAY_MAX_BODY];
            let mut sequence = 1u64;
            loop {
                tokio::select! {
                    _ = &mut stop_receiver => {
                        if let Ok(close) = udp_relay::encode(
                            UdpRelayFrameKind::Close,
                            channel,
                            attempt,
                            sequence,
                            &[],
                        ) {
                            let _ = socket.send(&close).await;
                        }
                        break;
                    }
                    Some(data) = output.recv() => {
                        let body_len = data.len();
                        match udp_relay::encode(
                            UdpRelayFrameKind::Data,
                            channel,
                            attempt,
                            sequence,
                            &data.inner(),
                        ) {
                            Ok(packet) => {
                                sequence = sequence.saturating_add(1);
                                match socket.send(&packet).await {
                                    Ok(sent) => {
                                        task_stats.sent_datagrams.fetch_add(1, Ordering::Relaxed);
                                        task_stats.sent_bytes.fetch_add(sent as u64, Ordering::Relaxed);
                                    }
                                    Err(e) => {
                                        task_stats.dropped_datagrams.fetch_add(1, Ordering::Relaxed);
                                        if let Some(n) = KCP_SEND_ERR_LOG.due() {
                                            log::debug!("relay KCP send error x{n} (treated as loss), last: {e}");
                                        }
                                    }
                                }
                            }
                            Err(err) => {
                                task_stats.dropped_datagrams.fetch_add(1, Ordering::Relaxed);
                                log::warn!(
                                    "relay KCP output packet of {body_len} bytes was rejected: {err}"
                                );
                            }
                        }
                    }
                    result = socket.recv(&mut buf) => {
                        match result {
                            Ok(size) => match udp_relay::parse(&buf[..size]) {
                                Ok(frame)
                                    if frame.channel == channel
                                        && frame.attempt == attempt
                                        && matches!(
                                            frame.kind,
                                            UdpRelayFrameKind::Data | UdpRelayFrameKind::Close
                                        ) =>
                                {
                                    let body = &buf[frame.body_offset..size];
                                    if frame.kind == UdpRelayFrameKind::Data
                                        && body.len() >= std::mem::size_of::<KcpPacketHeader>()
                                    {
                                        task_stats.received_datagrams.fetch_add(1, Ordering::Relaxed);
                                        task_stats.received_bytes.fetch_add(body.len() as u64, Ordering::Relaxed);
                                        input
                                            .send(BytesMut::from(body).into())
                                            .await
                                            .ok();
                                    }
                                    if frame.kind == UdpRelayFrameKind::Close {
                                        break;
                                    }
                                }
                                _ => {
                                    task_stats.dropped_datagrams.fetch_add(1, Ordering::Relaxed);
                                }
                            },
                            Err(e) => {
                                if let Some(n) = KCP_RECV_ERR_LOG.due() {
                                    log::debug!("relay KCP recv error x{n} (treated as loss), last: {e}");
                                }
                                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                            }
                        }
                    }
                    else => {
                        log::debug!("KCP endpoint input closed");
                        break;
                    }
                }
            }
        });
        stats
    }
}

impl Drop for KcpStream {
    fn drop(&mut self) {
        if let Some(sender) = self.stop_sender.take() {
            let _ = sender.send(());
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::time::Duration;

    async fn connected_pair() -> (Arc<UdpSocket>, Arc<UdpSocket>) {
        let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        a.connect(b.local_addr().unwrap()).await.unwrap();
        b.connect(a.local_addr().unwrap()).await.unwrap();
        (Arc::new(a), Arc::new(b))
    }

    pub(crate) async fn establish() -> ((KcpStream, Stream), (KcpStream, Stream)) {
        let (a, b) = connected_pair().await;
        let (accept_res, connect_res) = tokio::join!(
            KcpStream::accept(b, Duration::from_secs(5), None),
            KcpStream::connect(a, Duration::from_secs(5))
        );
        (
            connect_res.expect("connect over loopback"),
            accept_res.expect("accept over loopback"),
        )
    }

    // The full client path over real loopback sockets: handshake through the kcp_io
    // pumps, framed data both ways, then a graceful close. The endpoint guard stays
    // alive across the stream drop so the FIN can go out, and the peer's framed
    // stream must end (BrokenPipe from the kcp reader) instead of hanging.
    #[tokio::test]
    async fn test_kcp_stream_over_udp_relay_roundtrip() {
        use hbb_common::udp_relay::{self, UdpRelayFrameKind};
        use hbb_common::tokio::net::UdpSocket;
        use std::{collections::HashMap, net::SocketAddr};

        let relay = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let relay_addr = relay.local_addr().unwrap();
        let relay_task = tokio::spawn(async move {
            let mut pairs: HashMap<[u8; 16], (SocketAddr, Option<SocketAddr>)> =
                HashMap::new();
            let mut buf = [0u8; 2048];
            loop {
                let Ok((size, addr)) = relay.recv_from(&mut buf).await else {
                    break;
                };
                let Ok(frame) = udp_relay::parse(&buf[..size]) else {
                    continue;
                };
                match frame.kind {
                    UdpRelayFrameKind::Offer => {
                        let pair = pairs.entry(frame.channel).or_insert((addr, None));
                        if pair.0 != addr {
                            pair.1 = Some(addr);
                        }
                        if let Some(peer) = pair.1 {
                            for recipient in [pair.0, peer] {
                                if let Ok(accept) = udp_relay::encode(
                                    UdpRelayFrameKind::Accept,
                                    frame.channel,
                                    frame.attempt,
                                    0,
                                    &[],
                                ) {
                                    let _ = relay.send_to(&accept, recipient).await;
                                }
                            }
                        }
                    }
                    UdpRelayFrameKind::Data | UdpRelayFrameKind::Close => {
                        if let Some((a, Some(b))) = pairs.get(&frame.channel) {
                            let recipient = if *a == addr { *b } else { *a };
                            if let Ok(packet) = udp_relay::encode(
                                frame.kind,
                                frame.channel,
                                frame.attempt,
                                frame.sequence,
                                &buf[frame.body_offset..size],
                            ) {
                                let _ = relay.send_to(&packet, recipient).await;
                            }
                        }
                    }
                    _ => {}
                }
            }
        });

        let (accept_res, connect_res) = tokio::join!(
            KcpStream::accept_via_udp_relay(
                relay_addr,
                "kcp-relay-test",
                "key",
                77,
                Duration::from_secs(5),
            ),
            KcpStream::connect_via_udp_relay(
                relay_addr,
                "kcp-relay-test",
                "key",
                77,
                Duration::from_secs(5),
            )
        );
        let (accept_guard, mut accept_stream) = accept_res.expect("relay accept");
        let (connect_guard, mut connect_stream) = connect_res.expect("relay connect");
        assert!(connect_guard.udp_relay_stats().is_some());
        assert!(accept_guard.udp_relay_stats().is_some());

        let payload = vec![0x5a; 32 * 1024];
        connect_stream
            .send_bytes(Bytes::from(payload.clone()))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            connect_guard.udp_relay_stats().unwrap().sent_datagrams > 0,
            "connect relay sent no datagrams: {:?}",
            connect_guard.udp_relay_stats()
        );
        assert!(
            accept_guard.udp_relay_stats().unwrap().received_datagrams > 0,
            "accept relay received no datagrams: {:?}",
            accept_guard.udp_relay_stats()
        );
        let received = match accept_stream.next_timeout(10_000).await {
            Some(Ok(received)) => received,
            other => panic!(
                "relay read failed: {:?}; connect={:?} accept={:?}",
                other,
                connect_guard.udp_relay_stats(),
                accept_guard.udp_relay_stats()
            ),
        };
        assert_eq!(&received[..], &payload[..]);
        accept_stream
            .send_bytes(Bytes::from_static(b"relay-pong"))
            .await
            .unwrap();
        let received = connect_stream.next_timeout(5000).await.unwrap().unwrap();
        assert_eq!(&received[..], b"relay-pong");
        drop(connect_guard);
        drop(accept_guard);
        relay_task.abort();
    }

    #[tokio::test]
    async fn test_kcp_stream_loopback_roundtrip_and_close() {
        let ((_guard_a, mut stream_a), (_guard_b, mut stream_b)) = establish().await;

        stream_a
            .send_bytes(Bytes::from_static(b"ping"))
            .await
            .unwrap();
        let got = stream_b.next_timeout(5000).await.unwrap().unwrap();
        assert_eq!(&got[..], b"ping");

        stream_b
            .send_bytes(Bytes::from_static(b"pong"))
            .await
            .unwrap();
        let got = stream_a.next_timeout(5000).await.unwrap().unwrap();
        assert_eq!(&got[..], b"pong");

        drop(stream_a);
        match stream_b.next_timeout(10_000).await {
            None | Some(Err(_)) => {}
            Some(Ok(data)) => panic!("unexpected data after close: {:?}", data),
        }
    }

    // A writer that queues many frames and closes immediately must not cost the
    // reader any of them: every frame arrives intact, in order, before end-of-stream.
    // This is the client-side pin for the kcp-sys close-tail-drain semantics, through
    // the real BytesCodec framing rustdesk sessions use.
    #[tokio::test]
    async fn test_kcp_stream_close_delivers_all_frames() {
        let ((_guard_a, mut tx), (_guard_b, mut rx)) = establish().await;

        const N: usize = 50;
        let payload = vec![7u8; 32 * 1024];
        for _ in 0..N {
            tx.send_bytes(Bytes::from(payload.clone())).await.unwrap();
        }
        drop(tx);

        let mut got = 0usize;
        loop {
            match rx.next_timeout(10_000).await {
                Some(Ok(data)) => {
                    assert_eq!(data.len(), payload.len(), "frame boundary broken");
                    assert!(data.iter().all(|&b| b == 7), "frame content corrupted");
                    got += 1;
                }
                // BrokenPipe (kcp reader end) or timeout-None both end the stream.
                None | Some(Err(_)) => break,
            }
        }
        assert_eq!(got, N, "graceful close lost frames");
    }
}
