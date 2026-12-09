use hbb_common::{
    anyhow::{anyhow, Context},
    bail,
    bytes_codec::BytesCodec,
    sha2::{Digest, Sha256},
    tcp::{DynTcpStream, FramedStream},
    tokio::{
        self,
        io::{AsyncRead, AsyncWrite, ReadBuf},
        net::UdpSocket,
    },
    media_datagram, tokio_util, udp_relay, ResultType, Stream,
};
use quinn::{
    crypto::rustls::{QuicClientConfig, QuicServerConfig},
    Endpoint, ServerConfig, TransportConfig,
};
use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
    DigitallySignedStruct, SignatureScheme,
};
use std::{
    io,
    net::SocketAddr,
    pin::Pin,
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc,
    },
    task::{Context as TaskContext, Poll},
    time::Duration,
};

const QUIC_ALPN: &[u8] = b"rustdesk-quic/1";
const QUIC_MTU: u16 = 1200;

static PENDING_QUIC_CLOSES: AtomicUsize = AtomicUsize::new(0);

struct PendingQuicCloseGuard;

impl PendingQuicCloseGuard {
    fn new() -> Self {
        PENDING_QUIC_CLOSES.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for PendingQuicCloseGuard {
    fn drop(&mut self) {
        PENDING_QUIC_CLOSES.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Keeps the caller's single-threaded session runtime alive briefly after dropping a QUIC
/// stream so the spawned graceful-close task can transmit `CloseReason`, stream FIN, and
/// `CONNECTION_CLOSE` over UDP before `#[tokio::main]` tears down the runtime.
pub async fn drain_pending_closes(max_wait: Duration) {
    let deadline = tokio::time::Instant::now() + max_wait;
    while PENDING_QUIC_CLOSES.load(Ordering::Acquire) > 0 {
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub struct QuicServerMaterial {
    config: ServerConfig,
    fingerprint: String,
}

impl QuicServerMaterial {
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
}

pub struct QuicTransport {
    connection: quinn::Connection,
    endpoint: Endpoint,
}

impl Drop for QuicTransport {
    fn drop(&mut self) {
        let connection = self.connection.clone();
        let endpoint = self.endpoint.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let guard = PendingQuicCloseGuard::new();
            handle.spawn(async move {
                let _guard = guard;
                // Give the peer a short window to receive the finished stream (including any
                // final CloseReason message + FIN) and close cleanly before sending an immediate
                // CONNECTION_CLOSE frame that would discard un-ACKed stream data.
                let _ = tokio::time::timeout(Duration::from_millis(150), connection.closed()).await;
                connection.close(0u32.into(), b"closed");
                // Keep the endpoint driver alive briefly so CONNECTION_CLOSE is actually flushed
                // over UDP instead of leaving the peer hanging until idle timeout.
                tokio::time::sleep(Duration::from_millis(50)).await;
                endpoint.close(0u32.into(), b"closed");
                let _ = tokio::time::timeout(Duration::from_millis(150), endpoint.wait_idle())
                    .await;
            });
        } else {
            self.connection.close(0u32.into(), b"closed");
            self.endpoint.close(0u32.into(), b"closed");
        }
    }
}

#[derive(Debug)]
struct PinnedVerifier {
    expected: [u8; 32],
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let actual = Sha256::digest(end_entity.as_ref());
        if actual.as_slice() != self.expected {
            return Err(rustls::Error::General(
                "QUIC relay certificate fingerprint mismatch".to_owned(),
            ));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

pub fn server_material() -> ResultType<QuicServerMaterial> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let _ = rustls::crypto::ring::default_provider().install_default();
    let rcgen::CertifiedKey { cert, key_pair } =
        rcgen::generate_simple_self_signed(vec!["rustdesk-quic".to_owned()])?;
    let cert_der = cert.der().clone();
    let fingerprint = hex::encode(Sha256::digest(cert_der.as_ref()));
    let key = PrivatePkcs8KeyDer::from(key_pair.serialize_der());
    let mut crypto = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key.into())?;
    crypto.alpn_protocols = vec![QUIC_ALPN.to_vec()];
    let quic_crypto = QuicServerConfig::try_from(crypto)?;
    let mut config = ServerConfig::with_crypto(Arc::new(quic_crypto));
    config.transport_config(Arc::new(transport_config(false)?));
    Ok(QuicServerMaterial {
        config,
        fingerprint,
    })
}

pub fn server_material_direct() -> ResultType<QuicServerMaterial> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let key_pair = rcgen::KeyPair::generate()?;
    let mut params = rcgen::CertificateParams::new(vec!["rustdesk-quic".to_owned()])?;
    params.distinguished_name = rcgen::DistinguishedName::new();
    let cert = params.self_signed(&key_pair)?;
    let cert_der = cert.der().clone();
    let fingerprint = hex::encode(Sha256::digest(cert_der.as_ref()));
    let key = PrivatePkcs8KeyDer::from(key_pair.serialize_der());
    let mut crypto = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key.into())?;
    crypto.alpn_protocols = vec![QUIC_ALPN.to_vec()];
    let quic_crypto = QuicServerConfig::try_from(crypto)?;
    let mut config = ServerConfig::with_crypto(Arc::new(quic_crypto));
    config.transport_config(Arc::new(transport_config(true)?));
    Ok(QuicServerMaterial {
        config,
        fingerprint,
    })
}

pub async fn accept_via_udp_relay(
    material: QuicServerMaterial,
    relay_addr: SocketAddr,
    uuid: &str,
    key: &str,
    attempt: u32,
    timeout: Duration,
) -> ResultType<Stream> {
    let relay = udp_relay::open_session(relay_addr, uuid, key, attempt, false, timeout).await?;
    let local_addr = relay.local_addr;
    let socket = Arc::new(RelayAsyncSocket::new(relay, relay_addr));
    let runtime = quinn::default_runtime()
        .ok_or_else(|| anyhow!("QUIC runtime is unavailable"))?;
    let endpoint = Endpoint::new_with_abstract_socket(
        quinn::EndpointConfig::default(),
        Some(material.config),
        socket,
        runtime,
    )?;
    let incoming = tokio::time::timeout(timeout, endpoint.accept())
        .await
        .map_err(|_| anyhow!("QUIC relay accept timed out"))?
        .ok_or_else(|| anyhow!("QUIC relay endpoint closed before accept"))?;
    let connection = tokio::time::timeout(timeout, incoming)
        .await
        .map_err(|_| anyhow!("QUIC relay handshake timed out"))??;
    let (send, mut recv) = tokio::time::timeout(timeout, connection.accept_bi())
        .await
        .map_err(|_| anyhow!("QUIC relay stream accept timed out"))??;
    let mut marker = [0u8; 4];
    recv.read_exact(&mut marker)
        .await
        .map_err(|err| anyhow!("QUIC relay stream marker failed: {err}"))?;
    if &marker != b"RDM1" {
        bail!("invalid QUIC relay stream marker");
    }
    let media = media_datagram_channel(&connection);

    let transport = QuicTransport {
        connection,
        endpoint,
    };
    Ok(framed_stream(
        QuicDuplex {
            send,
            recv,
            _transport: transport,
        },
        local_addr,
        media,
    ))
}

pub async fn connect_via_udp_relay(
    relay_addr: SocketAddr,
    uuid: &str,
    key: &str,
    attempt: u32,
    expected_fingerprint: &str,
    timeout: Duration,
) -> ResultType<Stream> {
    let config = client_config(expected_fingerprint, false)?;
    let relay = udp_relay::open_session(relay_addr, uuid, key, attempt, true, timeout).await?;
    let local_addr = relay.local_addr;
    let socket = Arc::new(RelayAsyncSocket::new(relay, relay_addr));
    let runtime = quinn::default_runtime()
        .ok_or_else(|| anyhow!("QUIC runtime is unavailable"))?;
    let endpoint = Endpoint::new_with_abstract_socket(
        quinn::EndpointConfig::default(),
        None,
        socket,
        runtime,
    )?;
    let connecting = endpoint.connect_with(config, relay_addr, "rustdesk-quic")?;
    let connection = tokio::time::timeout(timeout, connecting)
        .await
        .map_err(|_| anyhow!("QUIC relay handshake timed out"))?
        .map_err(|err| anyhow!("QUIC relay connect failed: {err}"))?;
    let (mut send, recv) = tokio::time::timeout(timeout, connection.open_bi())
        .await
        .map_err(|_| anyhow!("QUIC relay stream open timed out"))??;
    send.write_chunk(bytes::Bytes::from_static(b"RDM1"))
        .await
        .map_err(|err| anyhow!("QUIC relay stream marker failed: {err}"))?;
    let media = media_datagram_channel(&connection);
    let transport = QuicTransport {
        connection,
        endpoint,
    };
    Ok(framed_stream(
        QuicDuplex {
            send,
            recv,
            _transport: transport,
        },
        local_addr,
        media,
    ))

}

/// A rustls client config that only accepts the exact peer certificate fingerprint.
fn client_config(expected_fingerprint: &str, direct: bool) -> ResultType<quinn::ClientConfig> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let expected: [u8; 32] = hex::decode(expected_fingerprint)
        .context("invalid QUIC certificate fingerprint")?
        .try_into()
        .map_err(|_| anyhow!("QUIC certificate fingerprint must be 32 bytes"))?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = PinnedVerifier {
        expected,
        provider: provider.clone(),
    };
    let mut crypto = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    crypto.alpn_protocols = vec![QUIC_ALPN.to_vec()];
    let quic_crypto = QuicClientConfig::try_from(crypto)?;
    let mut config = quinn::ClientConfig::new(Arc::new(quic_crypto));
    config.transport_config(Arc::new(transport_config(direct)?));
    Ok(config)
}

/// Accepts direct QUIC over an already-punched, peer-connected UDP socket. The caller
/// generated `material` and already delivered its fingerprint to the connector out of band.
#[cfg_attr(not(test), allow(dead_code))]
pub async fn accept_direct(
    material: QuicServerMaterial,
    socket: Arc<UdpSocket>,
    remote_addr: SocketAddr,
    timeout: Duration,
) -> ResultType<Stream> {
    accept_direct_with_initial(material, socket, remote_addr, None, timeout).await
}

async fn accept_direct_with_initial(
    material: QuicServerMaterial,
    socket: Arc<UdpSocket>,
    remote_addr: SocketAddr,
    initial_packet: Option<Vec<u8>>,
    timeout: Duration,
) -> ResultType<Stream> {
    let local_addr = socket
        .local_addr()
        .unwrap_or(hbb_common::config::Config::get_any_listen_addr(true));
    let socket = DirectUdpSocket::new_with_initial(socket, local_addr, remote_addr, initial_packet);
    let runtime = quinn::default_runtime()
        .ok_or_else(|| anyhow!("QUIC runtime is unavailable"))?;
    let endpoint = Endpoint::new_with_abstract_socket(
        quinn::EndpointConfig::default(),
        Some(material.config),
        socket,
        runtime,
    )?;
    let incoming = tokio::time::timeout(timeout, endpoint.accept())
        .await
        .map_err(|_| anyhow!("direct QUIC accept timed out"))?
        .ok_or_else(|| anyhow!("direct QUIC endpoint closed before accept"))?;
    let connection = tokio::time::timeout(timeout, incoming)
        .await
        .map_err(|_| anyhow!("direct QUIC handshake timed out"))??;
    let (send, mut recv) = tokio::time::timeout(timeout, connection.accept_bi())
        .await
        .map_err(|_| anyhow!("direct QUIC stream accept timed out"))??;
    let mut marker = [0u8; 4];
    recv.read_exact(&mut marker)
        .await
        .map_err(|err| anyhow!("direct QUIC stream marker failed: {err}"))?;
    if &marker != b"RDM1" {
        bail!("invalid direct QUIC stream marker");
    }
    let media = media_datagram_channel(&connection);
    let transport = QuicTransport {
        connection,
        endpoint,
    };
    Ok(framed_stream(
        QuicDuplex {
            send,
            recv,
            _transport: transport,
        },
        local_addr,
        media,
    ))
}

pub enum DirectQuicAccept {
    Quic(Stream),
    FallbackKcp(Option<hbb_common::bytes::BytesMut>),
}

fn is_quic_initial_packet(packet: &[u8]) -> bool {
    // QUIC v1 Initial packets carry a long header with fixed bit set (0xc0..0xcf),
    // version 0x00000001, and must be padded to at least 1200 bytes (RFC 9000 §14.1).
    packet.len() >= 1200
        && (packet[0] & 0xc0) == 0xc0
        && packet[1..5] == [0x00, 0x00, 0x00, 0x01]
}

/// Listener half of the direct QUIC offer exchange. Answers the controller's hello with our
/// one-time certificate fingerprint and retransmits briefly so a single lost offer packet does
/// not deadlock the pair. If the controller falls back to KCP before sending a QUIC Initial
/// packet, returns `FallbackKcp` with the first KCP packet so the caller can accept KCP cleanly.
pub async fn accept_direct_after_hello(
    socket: Arc<UdpSocket>,
    remote_addr: SocketAddr,
    tid: u64,
    connect_timeout: Duration,
) -> ResultType<DirectQuicAccept> {
    let material = server_material_direct()?;
    let offer = crate::common::quic_offer(tid, material.fingerprint())?;
    let _ = socket.send(&offer).await;
    let wait_window = connect_timeout.min(Duration::from_millis(1200));
    let deadline = tokio::time::Instant::now() + wait_window;
    let retry_interval = Duration::from_millis(150);
    let mut next_offer = tokio::time::Instant::now() + retry_interval;
    let mut buf = [0u8; 2048];
    while tokio::time::Instant::now() < deadline {
        let now = tokio::time::Instant::now();
        let step_deadline = deadline.min(next_offer);
        let remaining = step_deadline.saturating_duration_since(now);
        match tokio::time::timeout(remaining, socket.recv(&mut buf)).await {
            Ok(Ok(n)) if n > 0 => {
                let pkt = &buf[..n];
                if let Some(hello_tid) = crate::common::quic_hello_tid(pkt) {
                    if let Ok(reply) = crate::common::quic_offer(hello_tid, material.fingerprint()) {
                        let _ = socket.send(&reply).await;
                    }
                    continue;
                }
                if pkt.len() == 12 && (&pkt[..4] == b"RDP?" || &pkt[..4] == b"RDP!") {
                    continue;
                }
                if is_quic_initial_packet(pkt) {
                    let stream = accept_direct_with_initial(
                        material,
                        socket,
                        remote_addr,
                        Some(pkt.to_vec()),
                        connect_timeout,
                    )
                    .await?;
                    return Ok(DirectQuicAccept::Quic(stream));
                }
                return Ok(DirectQuicAccept::FallbackKcp(Some(
                    hbb_common::bytes::BytesMut::from(pkt),
                )));
            }
            Ok(Ok(_)) => continue,
            Ok(Err(err)) if is_transient_udp_recv_error(&err) => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok(Err(err)) => {
                hbb_common::log::debug!("direct QUIC listener recv error: {err}");
                break;
            }
            Err(_) => {
                if tokio::time::Instant::now() >= next_offer {
                    let _ = socket.send(&offer).await;
                    next_offer = tokio::time::Instant::now() + retry_interval;
                }
            }
        }
    }
    Ok(DirectQuicAccept::FallbackKcp(None))
}

/// Connects direct QUIC over an already-punched, peer-connected UDP socket.
/// Wired into the live punch race once fingerprint signaling lands.
#[allow(dead_code)]
pub async fn connect_direct(
    socket: Arc<UdpSocket>,
    remote_addr: SocketAddr,
    expected_fingerprint: &str,
    timeout: Duration,
) -> ResultType<Stream> {
    let local_addr = socket
        .local_addr()
        .unwrap_or(hbb_common::config::Config::get_any_listen_addr(true));
    let socket = DirectUdpSocket::new(socket, local_addr, remote_addr);
    let runtime = quinn::default_runtime()
        .ok_or_else(|| anyhow!("QUIC runtime is unavailable"))?;
    let endpoint = Endpoint::new_with_abstract_socket(
        quinn::EndpointConfig::default(),
        None,
        socket,
        runtime,
    )?;
    let connecting = endpoint.connect_with(
        client_config(expected_fingerprint, true)?,
        remote_addr,
        "rustdesk-quic",
    )?;
    let connection = tokio::time::timeout(timeout, connecting)
        .await
        .map_err(|_| anyhow!("direct QUIC handshake timed out"))?
        .map_err(|err| anyhow!("direct QUIC connect failed: {err}"))?;
    let (mut send, recv) = tokio::time::timeout(timeout, connection.open_bi())
        .await
        .map_err(|_| anyhow!("direct QUIC stream open timed out"))??;
    send.write_chunk(bytes::Bytes::from_static(b"RDM1"))
        .await
        .map_err(|err| anyhow!("direct QUIC stream marker failed: {err}"))?;
    let media = media_datagram_channel(&connection);
    let transport = QuicTransport {
        connection,
        endpoint,
    };
    Ok(framed_stream(
        QuicDuplex {
            send,
            recv,
            _transport: transport,
        },
        local_addr,
        media,
    ))
}
/// Controller half of the direct QUIC punch: sends a hello with short retransmits, waits
/// briefly for the listener's certificate offer, then connects with the pinned fingerprint.
/// Any failure returns an error so the caller can fall back to KCP on the same socket.
pub async fn connect_direct_with_offer(
    socket: Arc<UdpSocket>,
    connect_timeout: std::time::Duration,
) -> ResultType<Stream> {
    let tid = ((hbb_common::time_based_rand() as u64) << 32)
        | hbb_common::time_based_rand() as u64;
    let remote_addr = socket.peer_addr()?;
    let hello = crate::common::quic_hello(tid);
    socket.send(&hello).await?;
    let offer_window = connect_timeout.min(Duration::from_millis(400));
    let retry_interval = Duration::from_millis(100);
    let deadline = tokio::time::Instant::now() + offer_window;
    let mut next_hello = tokio::time::Instant::now() + retry_interval;
    let mut buf = [0u8; 512];
    while tokio::time::Instant::now() < deadline {
        let now = tokio::time::Instant::now();
        let step_deadline = deadline.min(next_hello);
        let remaining = step_deadline.saturating_duration_since(now);
        let n = match tokio::time::timeout(remaining, socket.recv(&mut buf)).await {
            Ok(Ok(n)) => n,
            Ok(Err(err)) => {
                hbb_common::log::debug!("direct QUIC offer recv error: {err}");
                tokio::time::sleep(Duration::from_millis(10)).await;
                continue;
            }
            Err(_) => {
                if tokio::time::Instant::now() >= next_hello
                    && tokio::time::Instant::now() < deadline
                {
                    let _ = socket.send(&hello).await;
                    next_hello = tokio::time::Instant::now() + retry_interval;
                }
                continue;
            }
        };
        let pkt = &buf[..n];
        if let Some((offer_tid, fingerprint)) = crate::common::parse_quic_offer(pkt) {
            if offer_tid != tid {
                continue;
            }
            let handshake_timeout = connect_timeout.max(Duration::from_millis(2000));
            return connect_direct(socket, remote_addr, fingerprint, handshake_timeout).await;
        }
        // Ignore stray punch packets; bail immediately if the peer already sent another protocol.
        if pkt.len() == 12 && (&pkt[..4] == b"RDP?" || &pkt[..4] == b"RDP!") {
            continue;
        }
        bail!("peer answered with non-QUIC data during direct QUIC offer");
    }
    bail!("direct QUIC offer not received");
}
/// Builds the unreliable media side channel for one QUIC connection. Returns `None` when
/// the peer did not enable QUIC datagrams, in which case video stays on the reliable stream.
fn media_datagram_channel(
    connection: &quinn::Connection,
) -> Option<media_datagram::MediaDatagramChannel> {
    let max = connection
        .max_datagram_size()?
        .min(crate::stream_transport::MEDIA_DATAGRAM_MAX);
    if max <= crate::stream_transport::MEDIA_PACKET_HEADER {
        return None;
    }
    let (channel, feed) = media_datagram::channel(
        max,
        {
            let connection = connection.clone();
            move |bytes| connection.send_datagram(bytes).map_err(|err| err.to_string())
        },
        Arc::new(QuinnMediaStats {
            connection: connection.clone(),
        }),
    );
    let reader = connection.clone();
    tokio::spawn(async move {
        while let Ok(bytes) = reader.read_datagram().await {
            feed.deliver(bytes);
        }
    });
    Some(channel)
}

struct QuinnMediaStats {
    connection: quinn::Connection,
}

impl media_datagram::MediaDatagramStats for QuinnMediaStats {
    fn rtt(&self) -> Option<Duration> {
        Some(self.connection.stats().path.rtt)
    }

    fn sent_packets(&self) -> u64 {
        self.connection.stats().path.sent_packets
    }

    fn lost_packets(&self) -> u64 {
        self.connection.stats().path.lost_packets
    }
}
fn transport_config(direct: bool) -> ResultType<TransportConfig> {
    let mut config = TransportConfig::default();
    let mut bbr = quinn::congestion::BbrConfig::default();
    // 128 KiB initial window prevents slow-start freezes on the first 1080p/4K keyframe
    // while BBR avoids Cubic's 30% cwnd slash on isolated LAN/Wi-Fi micro-burst losses.
    bbr.initial_window(128 * 1024);
    let mut ack_freq = quinn::AckFrequencyConfig::default();
    ack_freq.max_ack_delay(Some(Duration::from_millis(5)));
    config
        .congestion_controller_factory(Arc::new(bbr))
        .max_idle_timeout(Some(Duration::from_secs(12).try_into()?))
        .keep_alive_interval(Some(Duration::from_secs(2)))
        .send_window(8 * 1024 * 1024)
        .receive_window(quinn::VarInt::from_u32(8 * 1024 * 1024))
        .stream_receive_window(quinn::VarInt::from_u32(4 * 1024 * 1024))
        .datagram_send_buffer_size(2 * 1024 * 1024)
        .datagram_receive_buffer_size(Some(2 * 1024 * 1024))
        .ack_frequency_config(Some(ack_freq))
        .initial_mtu(QUIC_MTU)
        .min_mtu(QUIC_MTU);
    if direct {
        // Direct QUIC can safely discover larger LAN/WAN MTU (e.g. 1400-1452 bytes),
        // cutting keyframe packet bursts by ~20%.
        config.mtu_discovery_config(Some(quinn::MtuDiscoveryConfig::default()));
    } else {
        // Relay QUIC rides inside hbbr RDU2 frames capped at UDP_RELAY_MAX_BODY (1200 bytes).
        config.mtu_discovery_config(None);
    }
    Ok(config)
}

fn framed_stream(
    duplex: QuicDuplex,
    local_addr: SocketAddr,
    media: Option<media_datagram::MediaDatagramChannel>,
) -> Stream {
    let mut framed = FramedStream(
        tokio_util::codec::Framed::new(
            DynTcpStream(Box::new(duplex)),
            BytesCodec::new(),
        ),
        local_addr,
        None,
        0,
        None,
    );
    if let Some(media) = media {
        framed.set_media_datagrams(media);
    }
    Stream::Tcp(framed)
}

struct QuicDuplex {
    send: quinn::SendStream,
    recv: quinn::RecvStream,
    _transport: QuicTransport,
}

impl Drop for QuicDuplex {
    fn drop(&mut self) {
        // Send a graceful QUIC stream FIN so any queued final message (such as CloseReason)
        // is delivered cleanly before QuicTransport closes the connection.
        let _ = self.send.finish();
    }
}

impl AsyncRead for QuicDuplex {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.recv).poll_read(cx, buf)
    }
}

impl AsyncWrite for QuicDuplex {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match Pin::new(&mut self.send).poll_write(cx, buf) {
            Poll::Ready(Ok(written)) => Poll::Ready(Ok(written)),
            Poll::Ready(Err(err)) => Poll::Ready(Err(io::Error::new(
                io::ErrorKind::Other,
                err.to_string(),
            ))),
            Poll::Pending => Poll::Pending,
        }
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.send).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.send).poll_shutdown(cx)
    }
}

fn is_transient_udp_recv_error(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::WouldBlock
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::Interrupted
    )
}

#[derive(Debug)]
struct RelayAsyncSocket {
    io: Arc<UdpSocket>,
    local_addr: SocketAddr,
    remote_addr: SocketAddr,
    channel: [u8; udp_relay::UDP_RELAY_CHANNEL_LEN],
    attempt: u32,
    sequence: AtomicU64,
    stats: Arc<udp_relay::UdpRelayStatsCounters>,
}

impl RelayAsyncSocket {
    fn new(relay: udp_relay::UdpRelaySocket, remote_addr: SocketAddr) -> Self {
        hbb_common::udp::tune_udp_socket_buffers(
            &relay.socket,
            hbb_common::udp::STREAMING_UDP_BUF_BYTES,
            hbb_common::udp::STREAMING_UDP_BUF_BYTES,
        );
        Self {
            io: Arc::new(relay.socket),
            local_addr: relay.local_addr,
            remote_addr,
            channel: relay.channel,
            attempt: relay.attempt,
            sequence: AtomicU64::new(1),
            stats: relay.stats,
        }
    }
}

#[derive(Debug)]
struct RelayPoller {
    io: Arc<UdpSocket>,
}

impl quinn::UdpPoller for RelayPoller {
    fn poll_writable(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<io::Result<()>> {
        self.io.poll_send_ready(cx)
    }
}

impl quinn::AsyncUdpSocket for RelayAsyncSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn quinn::UdpPoller>> {
        Box::pin(RelayPoller {
            io: self.io.clone(),
        })
    }

    fn try_send(&self, transmit: &quinn::udp::Transmit<'_>) -> io::Result<()> {
        let body = transmit.contents;
        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed);
        let frame = udp_relay::encode(
            udp_relay::UdpRelayFrameKind::Data,
            self.channel,
            self.attempt,
            sequence,
            body,
        )
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;
        match self.io.try_send(&frame) {
            Ok(sent) => {
                self.stats.sent_datagrams.fetch_add(1, Ordering::Relaxed);
                self.stats
                    .sent_bytes
                    .fetch_add(sent as u64, Ordering::Relaxed);
                Ok(())
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => Err(err),
            Err(err) => {
                self.stats
                    .dropped_datagrams
                    .fetch_add(1, Ordering::Relaxed);
                Err(err)
            }
        }
    }

    fn poll_recv(
        &self,
        cx: &mut TaskContext<'_>,
        bufs: &mut [io::IoSliceMut<'_>],
        meta: &mut [quinn::udp::RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let max_batch = bufs.len().min(meta.len());
        if max_batch == 0 {
            return Poll::Ready(Ok(0));
        }
        let mut received = 0usize;
        loop {
            if received == 0 {
                std::task::ready!(self.io.poll_recv_ready(cx))?;
            }
            match self.io.try_recv_from(bufs[received].as_mut()) {
                Ok((size, _)) => {
                    let frame = match udp_relay::parse(&bufs[received][..size]) {
                        Ok(frame)
                            if frame.channel == self.channel
                                && frame.attempt == self.attempt =>
                        {
                            frame
                        }
                        _ => {
                            self.stats
                                .dropped_datagrams
                                .fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                    };
                    let body_len = size - frame.body_offset;
                    match frame.kind {
                        udp_relay::UdpRelayFrameKind::Data => {
                            bufs[received].copy_within(frame.body_offset..size, 0);
                            meta[received].addr = self.remote_addr;
                            meta[received].len = body_len;
                            meta[received].stride = body_len;
                            meta[received].ecn = None;
                            meta[received].dst_ip = None;
                            self.stats
                                .received_datagrams
                                .fetch_add(1, Ordering::Relaxed);
                            self.stats
                                .received_bytes
                                .fetch_add(body_len as u64, Ordering::Relaxed);
                            received += 1;
                            if received >= max_batch {
                                return Poll::Ready(Ok(received));
                            }
                        }
                        udp_relay::UdpRelayFrameKind::Close => {
                            if received > 0 {
                                return Poll::Ready(Ok(received));
                            }
                            return Poll::Ready(Err(io::Error::new(
                                io::ErrorKind::ConnectionAborted,
                                "QUIC relay closed",
                            )));
                        }
                        _ => {
                            self.stats
                                .dropped_datagrams
                                .fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                    }
                }
                Err(err) if is_transient_udp_recv_error(&err) => {
                    if received > 0 {
                        return Poll::Ready(Ok(received));
                    }
                    continue;
                }
                Err(err) => {
                    if received > 0 {
                        return Poll::Ready(Ok(received));
                    }
                    return Poll::Ready(Err(err));
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.local_addr)
    }

    fn max_transmit_segments(&self) -> usize {
        1
    }

    fn max_receive_segments(&self) -> usize {
        1
    }

    fn may_fragment(&self) -> bool {
        false
    }
}

/// A raw, already-punched UDP socket carrying QUIC packets directly between two peers.
#[derive(Debug)]
struct DirectUdpSocket {
    io: Arc<UdpSocket>,
    local_addr: SocketAddr,
    remote_addr: SocketAddr,
    pending_packet: std::sync::Mutex<Option<Vec<u8>>>,
}

impl DirectUdpSocket {
    fn new(io: Arc<UdpSocket>, local_addr: SocketAddr, remote_addr: SocketAddr) -> Arc<Self> {
        Self::new_with_initial(io, local_addr, remote_addr, None)
    }

    fn new_with_initial(
        io: Arc<UdpSocket>,
        local_addr: SocketAddr,
        remote_addr: SocketAddr,
        initial_packet: Option<Vec<u8>>,
    ) -> Arc<Self> {
        hbb_common::udp::tune_udp_socket_buffers(
            &io,
            hbb_common::udp::STREAMING_UDP_BUF_BYTES,
            hbb_common::udp::STREAMING_UDP_BUF_BYTES,
        );
        Arc::new(Self {
            io,
            local_addr,
            remote_addr,
            pending_packet: std::sync::Mutex::new(initial_packet),
        })
    }
}

#[derive(Debug)]
struct DirectPoller {
    io: Arc<UdpSocket>,
}

impl quinn::UdpPoller for DirectPoller {
    fn poll_writable(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<io::Result<()>> {
        self.io.poll_send_ready(cx)
    }
}

impl quinn::AsyncUdpSocket for DirectUdpSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn quinn::UdpPoller>> {
        Box::pin(DirectPoller { io: self.io.clone() })
    }

    fn try_send(&self, transmit: &quinn::udp::Transmit<'_>) -> io::Result<()> {
        // The socket is already connected to the peer, so the transmit destination is ignored.
        self.io.try_send(transmit.contents).map(|_| ())
    }

    fn poll_recv(
        &self,
        cx: &mut TaskContext<'_>,
        bufs: &mut [io::IoSliceMut<'_>],
        meta: &mut [quinn::udp::RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let max_batch = bufs.len().min(meta.len());
        if max_batch == 0 {
            return Poll::Ready(Ok(0));
        }
        let mut received = 0usize;
        if let Ok(mut guard) = self.pending_packet.lock() {
            if let Some(packet) = guard.take() {
                let len = packet.len().min(bufs[0].len());
                bufs[0][..len].copy_from_slice(&packet[..len]);
                meta[0] = quinn::udp::RecvMeta {
                    len,
                    stride: len,
                    addr: self.remote_addr,
                    ecn: None,
                    dst_ip: None,
                };
                received = 1;
                if received >= max_batch {
                    return Poll::Ready(Ok(received));
                }
            }
        }
        loop {
            if received == 0 {
                std::task::ready!(self.io.poll_recv_ready(cx))?;
            }
            match self.io.try_recv_from(bufs[received].as_mut()) {
                Ok((size, _)) => {
                    meta[received] = quinn::udp::RecvMeta {
                        len: size,
                        stride: size,
                        addr: self.remote_addr,
                        ecn: None,
                        dst_ip: None,
                    };
                    received += 1;
                    if received >= max_batch {
                        return Poll::Ready(Ok(received));
                    }
                }
                Err(err) if is_transient_udp_recv_error(&err) => {
                    if received > 0 {
                        return Poll::Ready(Ok(received));
                    }
                    continue;
                }
                Err(err) => {
                    if received > 0 {
                        return Poll::Ready(Ok(received));
                    }
                    return Poll::Ready(Err(err));
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.local_addr)
    }

    fn max_transmit_segments(&self) -> usize {
        1
    }

    fn max_receive_segments(&self) -> usize {
        1
    }

    fn may_fragment(&self) -> bool {
        false
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::{bytes::Bytes, tokio::net::UdpSocket};
    use std::{collections::HashMap, net::SocketAddr};

    #[test]
    fn pinned_verifier_accepts_only_the_expected_certificate() {
        fn certificate() -> CertificateDer<'static> {
            let rcgen::CertifiedKey { cert, .. } =
                rcgen::generate_simple_self_signed(vec!["rustdesk-quic".to_owned()]).unwrap();
            cert.der().clone()
        }

        let expected_cert = certificate();
        let other_cert = certificate();
        let expected: [u8; 32] = Sha256::digest(expected_cert.as_ref()).into();
        let verifier = PinnedVerifier {
            expected,
            provider: Arc::new(rustls::crypto::ring::default_provider()),
        };
        let name = ServerName::try_from("rustdesk-quic").unwrap();
        let now = UnixTime::now();
        assert!(verifier
            .verify_server_cert(&expected_cert, &[], &name, &[], now)
            .is_ok());
        assert!(verifier
            .verify_server_cert(&other_cert, &[], &name, &[], now)
            .is_err());
        assert!(!verifier.supported_verify_schemes().is_empty());
    }

    #[tokio::test]
    async fn quic_over_udp_relay_roundtrip() {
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
                    udp_relay::UdpRelayFrameKind::Offer => {
                        let pair = pairs.entry(frame.channel).or_insert((addr, None));
                        if pair.0 != addr {
                            pair.1 = Some(addr);
                        }
                        if let Some(peer) = pair.1 {
                            for recipient in [pair.0, peer] {
                                if let Ok(accept) = udp_relay::encode(
                                    udp_relay::UdpRelayFrameKind::Accept,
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
                    udp_relay::UdpRelayFrameKind::Data
                    | udp_relay::UdpRelayFrameKind::Close => {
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

        let material = server_material().expect("QUIC server certificate");
        let fingerprint = material.fingerprint().to_owned();
        let (server, client) = tokio::join!(
            accept_via_udp_relay(
                material,
                relay_addr,
                "quic-relay-test",
                "key",
                99,
                Duration::from_secs(8),
            ),
            connect_via_udp_relay(
                relay_addr,
                "quic-relay-test",
                "key",
                99,
                &fingerprint,
                Duration::from_secs(8),
            )
        );
        let mut server_stream = server.expect("QUIC relay server");
        let mut client_stream = client.expect("QUIC relay client");
        let mut server_media = server_stream
            .take_media_datagrams()
            .expect("server QUIC datagrams");
        let client_media = client_stream
            .take_media_datagrams()
            .expect("client QUIC datagrams");
        client_stream
            .send_bytes(Bytes::from_static(b"quic-hello"))
            .await
            .unwrap();
        let received = server_stream.next_timeout(5000).await.unwrap().unwrap();
        assert_eq!(&received[..], b"quic-hello");
        server_stream
            .send_bytes(Bytes::from_static(b"quic-world"))
            .await
            .unwrap();
        let received = client_stream.next_timeout(5000).await.unwrap().unwrap();
        assert_eq!(&received[..], b"quic-world");
        client_media
            .send(Bytes::from_static(b"quic-datagram"))
            .expect("send QUIC datagram");
        let datagram = tokio::time::timeout(Duration::from_secs(2), server_media.recv())
            .await
            .expect("QUIC datagram receive timed out")
            .expect("QUIC datagram channel closed");
        assert_eq!(&datagram[..], b"quic-datagram");
        relay_task.abort();
    }

    #[tokio::test]
    async fn direct_quic_roundtrip_and_datagram() {
        let material = server_material().expect("direct QUIC server certificate");
        let fingerprint = material.fingerprint().to_owned();
        let server_socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server_addr = server_socket.local_addr().unwrap();
        let client_socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let client_addr = client_socket.local_addr().unwrap();
        server_socket.connect(client_addr).await.unwrap();
        client_socket.connect(server_addr).await.unwrap();
        let (server, client) = tokio::join!(
            accept_direct(
                material,
                Arc::new(server_socket),
                client_addr,
                Duration::from_secs(8),
            ),
            connect_direct(
                Arc::new(client_socket),
                server_addr,
                &fingerprint,
                Duration::from_secs(8),
            ),
        );
        let mut server = server.expect("direct QUIC server");
        let mut client = client.expect("direct QUIC client");
        client
            .send_bytes(Bytes::from_static(b"direct-hello"))
            .await
            .unwrap();
        let received = server.next_timeout(5000).await.unwrap().unwrap();
        assert_eq!(&received[..], b"direct-hello");
        server
            .send_bytes(Bytes::from_static(b"direct-world"))
            .await
            .unwrap();
        let received = client.next_timeout(5000).await.unwrap().unwrap();
        assert_eq!(&received[..], b"direct-world");
        let mut server_media = server.take_media_datagrams().expect("server datagrams");
        let client_media = client.take_media_datagrams().expect("client datagrams");
        client_media
            .send(Bytes::from_static(b"direct-dgram"))
            .expect("send direct datagram");
        let datagram = tokio::time::timeout(Duration::from_secs(2), server_media.recv())
            .await
            .expect("direct datagram receive timed out")
            .expect("direct datagram channel closed");
        assert_eq!(&datagram[..], b"direct-dgram");
    }

    #[tokio::test]
    async fn direct_quic_offer_exchange_and_roundtrip() {
        let material = server_material().expect("server material");
        let fingerprint = material.fingerprint().to_owned();
        let server_socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server_addr = server_socket.local_addr().unwrap();
        let client_socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let client_addr = client_socket.local_addr().unwrap();
        server_socket.connect(client_addr).await.unwrap();
        client_socket.connect(server_addr).await.unwrap();

        let server_task = tokio::spawn(async move {
            let mut buf = [0u8; 512];
            let n = server_socket.recv(&mut buf).await.unwrap();
            let tid = crate::common::quic_hello_tid(&buf[..n]).expect("QUIC hello");
            let offer = crate::common::quic_offer(tid, &fingerprint).unwrap();
            server_socket.send(&offer).await.unwrap();
            accept_direct(
                material,
                Arc::new(server_socket),
                client_addr,
                Duration::from_secs(8),
            )
            .await
        });

        let mut client = connect_direct_with_offer(Arc::new(client_socket), Duration::from_secs(8))
            .await
            .expect("direct QUIC client via offer");
        let mut server = server_task.await.unwrap().expect("direct QUIC server");

        client
            .send_bytes(Bytes::from_static(b"offer-hello"))
            .await
            .unwrap();
        let received = server.next_timeout(5000).await.unwrap().unwrap();
        assert_eq!(&received[..], b"offer-hello");

        let mut server_media = server.take_media_datagrams().expect("server datagrams");
        let client_media = client.take_media_datagrams().expect("client datagrams");
        client_media
            .send(Bytes::from_static(b"offer-dgram"))
            .expect("send datagram");
        let datagram = tokio::time::timeout(Duration::from_secs(2), server_media.recv())
            .await
            .expect("datagram receive timed out")
            .expect("datagram channel closed");
        assert_eq!(&datagram[..], b"offer-dgram");
    }

    #[tokio::test]
    async fn accept_direct_after_hello_hands_off_quic_and_falls_back_to_kcp() {
        // 1) Normal direct QUIC over accept_direct_after_hello + connect_direct_with_offer.
        let server_socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let server_addr = server_socket.local_addr().unwrap();
        let client_socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let client_addr = client_socket.local_addr().unwrap();
        server_socket.connect(client_addr).await.unwrap();
        client_socket.connect(server_addr).await.unwrap();

        let server_sock_task = server_socket.clone();
        let server_task = tokio::spawn(async move {
            let mut buf = [0u8; 512];
            let n = server_sock_task.recv(&mut buf).await.unwrap();
            let tid = crate::common::quic_hello_tid(&buf[..n]).expect("QUIC hello");
            accept_direct_after_hello(server_sock_task, client_addr, tid, Duration::from_secs(8))
                .await
        });

        let mut client = connect_direct_with_offer(client_socket, Duration::from_secs(8))
            .await
            .expect("direct QUIC connect");
        let mut server = match server_task.await.unwrap().expect("server accept") {
            DirectQuicAccept::Quic(stream) => stream,
            DirectQuicAccept::FallbackKcp(_) => panic!("expected QUIC stream"),
        };
        client
            .send_bytes(Bytes::from_static(b"after-hello"))
            .await
            .unwrap();
        let received = server.next_timeout(5000).await.unwrap().unwrap();
        assert_eq!(&received[..], b"after-hello");

        // Sending a final message (such as CloseReason) and immediately dropping the stream
        // must still deliver that message before tearing down the QUIC connection cleanly.
        client
            .send_bytes(Bytes::from_static(b"close-reason"))
            .await
            .unwrap();
        drop(client);
        let final_msg = tokio::time::timeout(Duration::from_secs(2), server.next())
            .await
            .expect("peer did not receive final message before QUIC close")
            .expect("expected final message frame")
            .expect("final message frame should decode cleanly");
        assert_eq!(&final_msg[..], b"close-reason");
        let closed = tokio::time::timeout(Duration::from_secs(2), server.next())
            .await
            .expect("peer did not observe QUIC close promptly");
        assert!(
            matches!(closed, None | Some(Err(_))),
            "expected closed stream, got {closed:?}"
        );

        // 2) Fallback when the controller switches to KCP instead of sending QUIC Initial.
        let server_socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let server_addr = server_socket.local_addr().unwrap();
        let client_socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let client_addr = client_socket.local_addr().unwrap();
        server_socket.connect(client_addr).await.unwrap();
        client_socket.connect(server_addr).await.unwrap();

        let tid = 0x1234_5678_9abc_def0u64;
        let server_task = tokio::spawn(accept_direct_after_hello(
            server_socket,
            client_addr,
            tid,
            Duration::from_secs(4),
        ));
        let mut offer_buf = [0u8; 256];
        let n = tokio::time::timeout(Duration::from_secs(2), client_socket.recv(&mut offer_buf))
            .await
            .expect("offer timeout")
            .unwrap();
        assert!(crate::common::parse_quic_offer(&offer_buf[..n]).is_some());
        let fake_kcp_syn = vec![0x01u8; 24];
        client_socket.send(&fake_kcp_syn).await.unwrap();
        match server_task.await.unwrap().expect("fallback result") {
            DirectQuicAccept::FallbackKcp(Some(pkt)) => assert_eq!(&pkt[..], &fake_kcp_syn[..]),
            _ => panic!("expected KCP fallback carrying the first KCP packet"),
        }
    }

    #[test]
    fn current_thread_runtime_flushes_close_reason_with_drain_pending_closes() {
        let server_rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (addr_tx, addr_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let server_thread = std::thread::spawn(move || {
            server_rt.block_on(async move {
                let server_socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
                let server_addr = server_socket.local_addr().unwrap();
                addr_tx.send(server_addr).unwrap();
                let mut buf = [0u8; 512];
                let (n, client_addr) = server_socket.recv_from(&mut buf).await.unwrap();
                server_socket.connect(client_addr).await.unwrap();
                let tid = crate::common::quic_hello_tid(&buf[..n]).expect("QUIC hello");
                let mut server = match accept_direct_after_hello(
                    server_socket,
                    client_addr,
                    tid,
                    Duration::from_secs(5),
                )
                .await
                .expect("accept")
                {
                    DirectQuicAccept::Quic(stream) => stream,
                    DirectQuicAccept::FallbackKcp(_) => panic!("expected QUIC"),
                };
                let msg = tokio::time::timeout(Duration::from_secs(2), server.next())
                    .await
                    .expect("final message timeout")
                    .expect("final message frame")
                    .expect("decode final message");
                let closed = tokio::time::timeout(Duration::from_secs(2), server.next())
                    .await
                    .expect("close timeout");
                done_tx.send((msg.to_vec(), matches!(closed, None | Some(Err(_))))).unwrap();
            });
        });

        let server_addr = addr_rx.recv().unwrap();
        // Run the client on an isolated single-threaded runtime that shuts down immediately
        // after drain_pending_closes returns, mirroring real io_loop teardown.
        let client_rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        client_rt.block_on(async move {
            let client_socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
            client_socket.connect(server_addr).await.unwrap();
            let mut client = connect_direct_with_offer(client_socket, Duration::from_secs(5))
                .await
                .expect("connect");
            client
                .send_bytes(Bytes::from_static(b"manual-close"))
                .await
                .unwrap();
            drop(client);
            drain_pending_closes(Duration::from_millis(500)).await;
        });
        drop(client_rt);

        let (payload, closed_cleanly) = done_rx.recv().unwrap();
        server_thread.join().unwrap();
        assert_eq!(&payload[..], b"manual-close");
        assert!(closed_cleanly, "server should observe immediate QUIC close");
    }
}
