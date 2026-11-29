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
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    task::{Context as TaskContext, Poll},
    time::Duration,
};

const QUIC_ALPN: &[u8] = b"rustdesk-quic/1";
const QUIC_MTU: u16 = 1200;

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
        self.connection.close(0u32.into(), b"closed");
        self.endpoint.close(0u32.into(), b"closed");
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
    let _ = rustls::crypto::ring::default_provider().install_default();
    let rcgen::CertifiedKey { cert, key_pair } =
        rcgen::generate_simple_self_signed(vec!["rustdesk-quic".to_owned()])?;
    let cert_der = cert.der().clone();
    let fingerprint = hex::encode(Sha256::digest(cert_der.as_ref()));
    let key = PrivatePkcs8KeyDer::from(key_pair.serialize_der());
    let mut crypto = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key.into())?;
    crypto.alpn_protocols = vec![QUIC_ALPN.to_vec()];
    let quic_crypto = QuicServerConfig::try_from(crypto)?;
    let mut config = ServerConfig::with_crypto(Arc::new(quic_crypto));
    config.transport_config(Arc::new(transport_config()?));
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
    let config = client_config(expected_fingerprint)?;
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
fn client_config(expected_fingerprint: &str) -> ResultType<quinn::ClientConfig> {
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
    config.transport_config(Arc::new(transport_config()?));
    Ok(config)
}

/// Accepts direct QUIC over an already-punched, peer-connected UDP socket. The caller
/// generated `material` and already delivered its fingerprint to the connector out of band.
pub async fn accept_direct(
    material: QuicServerMaterial,
    socket: Arc<UdpSocket>,
    remote_addr: SocketAddr,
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
    let connecting = endpoint.connect_with(client_config(expected_fingerprint)?, remote_addr, "rustdesk-quic")?;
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
/// Controller half of the direct QUIC punch: sends a hello, waits briefly for the listener's
/// certificate offer, then connects with the pinned fingerprint. Any failure returns an error so
/// the caller can fall back to KCP on the same socket.
pub async fn connect_direct_with_offer(
    socket: Arc<UdpSocket>,
    connect_timeout: std::time::Duration,
) -> ResultType<Stream> {
    let tid = ((hbb_common::time_based_rand() as u64) << 32)
        | hbb_common::time_based_rand() as u64;
    let remote_addr = socket.peer_addr()?;
    socket.send(&crate::common::quic_hello(tid)).await?;
    let offer_window = connect_timeout.min(Duration::from_millis(1500));
    let deadline = tokio::time::Instant::now() + offer_window;
    let mut buf = [0u8; 512];
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let n = match tokio::time::timeout(remaining, socket.recv(&mut buf)).await {
            Ok(Ok(n)) => n,
            Ok(Err(err)) => {
                hbb_common::log::debug!("direct QUIC offer recv error: {err}");
                tokio::time::sleep(Duration::from_millis(10)).await;
                continue;
            }
            Err(_) => continue,
        };
        if let Some((offer_tid, fingerprint)) = crate::common::parse_quic_offer(&buf[..n]) {
            if offer_tid != tid {
                continue;
            }
            return connect_direct(socket, remote_addr, fingerprint, connect_timeout).await;
        }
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
fn transport_config() -> ResultType<TransportConfig> {
    let mut config = TransportConfig::default();
    config
        .max_idle_timeout(Some(Duration::from_secs(20).try_into()?))
        .keep_alive_interval(Some(Duration::from_secs(5)))
        .initial_mtu(QUIC_MTU)
        .min_mtu(QUIC_MTU)
        .mtu_discovery_config(None);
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

#[derive(Debug)]
struct RelayAsyncSocket {
    io: UdpSocket,
    local_addr: SocketAddr,
    remote_addr: SocketAddr,
    channel: [u8; udp_relay::UDP_RELAY_CHANNEL_LEN],
    attempt: u32,
    sequence: AtomicU64,
    stats: Arc<udp_relay::UdpRelayStatsCounters>,
}

impl RelayAsyncSocket {
    fn new(relay: udp_relay::UdpRelaySocket, remote_addr: SocketAddr) -> Self {
        Self {
            io: relay.socket,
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
struct RelayPoller;

impl quinn::UdpPoller for RelayPoller {
    fn poll_writable(
        self: Pin<&mut Self>,
        _cx: &mut TaskContext<'_>,
    ) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl quinn::AsyncUdpSocket for RelayAsyncSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn quinn::UdpPoller>> {
        Box::pin(RelayPoller)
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
        loop {
            std::task::ready!(self.io.poll_recv_ready(cx))?;
            match self.io.try_recv_from(bufs[0].as_mut()) {
                Ok((size, _)) => {
                    let frame = match udp_relay::parse(&bufs[0][..size]) {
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
                            bufs[0].copy_within(frame.body_offset..size, 0);
                            meta[0].addr = self.remote_addr;
                            meta[0].len = body_len;
                            meta[0].stride = body_len;
                            meta[0].ecn = None;
                            meta[0].dst_ip = None;
                            self.stats
                                .received_datagrams
                                .fetch_add(1, Ordering::Relaxed);
                            self.stats
                                .received_bytes
                                .fetch_add(body_len as u64, Ordering::Relaxed);
                            return Poll::Ready(Ok(1));
                        }
                        udp_relay::UdpRelayFrameKind::Close => {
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
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
                Err(err) => return Poll::Ready(Err(err)),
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
#[allow(dead_code)]
#[derive(Debug)]
struct DirectUdpSocket {
    io: Arc<UdpSocket>,
    local_addr: SocketAddr,
    remote_addr: SocketAddr,
}

impl DirectUdpSocket {
    fn new(io: Arc<UdpSocket>, local_addr: SocketAddr, remote_addr: SocketAddr) -> Arc<Self> {
        Arc::new(Self {
            io,
            local_addr,
            remote_addr,
        })
    }
}

#[allow(dead_code)]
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
        loop {
            std::task::ready!(self.io.poll_recv_ready(cx))?;
            match self.io.try_recv_from(bufs[0].as_mut()) {
                Ok((size, _)) => {
                    meta[0] = quinn::udp::RecvMeta {
                        len: size,
                        stride: size,
                        addr: self.remote_addr,
                        ecn: None,
                        dst_ip: None,
                    };
                    return Poll::Ready(Ok(1));
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
                Err(err) => return Poll::Ready(Err(err)),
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
}
