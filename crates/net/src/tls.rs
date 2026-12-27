//! TLS 1.3 with mutual authentication by public key.

use crate::{
    identity::{Identity, peer_id_of},
    node::{NodeConfig, PeerDirectory, PeerStatus},
};
use frameport_core::{Error, PeerId, Result};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::{
    CertificateError, DigitallySignedStruct, DistinguishedName, PeerIncompatible, SignatureScheme,
    client::{
        Resumption,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::{CryptoProvider, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
    server::{
        NoServerSessionStorage,
        danger::{ClientCertVerified, ClientCertVerifier},
    },
    version::TLS13,
};
use std::{fmt, sync::Arc};

/// Normal use between paired devices.
pub const ALPN_PEER: &[u8] = b"frameport-peer";
/// Pairing only. Offered while a code is shown.
pub const ALPN_PAIR: &[u8] = b"frameport-pair";

/// Bounds what a peer can make this side buffer when a consumer is slow.
const PEER_WINDOW: u32 = 16 * 1024 * 1024;
/// The same for a device that has not proved anything yet.
const STRANGER_WINDOW: u32 = 64 * 1024;

/// Which certificates a handshake accepts. The TLS signature is always checked,
/// so the other side always proves that it owns the key it presents.
#[derive(Clone)]
pub enum Policy {
    /// Any key. Only for pairing, where the code decides. The accept loop
    /// checks the directory again before it lets such a connection do more.
    AnyKey,
    /// Any peer the directory trusts.
    Trusted(Arc<dyn PeerDirectory>),
    /// One trusted peer, so another device at a stale address is refused.
    Exactly(PeerId, Arc<dyn PeerDirectory>),
}

struct Verifier {
    policy: Policy,
    provider: Arc<CryptoProvider>,
}

impl fmt::Debug for Verifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Verifier")
    }
}

impl Verifier {
    fn check(&self, certificate: &CertificateDer<'_>) -> Result<(), rustls::Error> {
        let id = peer_id_of(certificate)?;
        let directory = match &self.policy {
            Policy::AnyKey => return Ok(()),
            Policy::Exactly(expected, _) if *expected != id => {
                return Err(CertificateError::ApplicationVerificationFailure.into());
            }
            Policy::Trusted(d) | Policy::Exactly(_, d) => d,
        };
        match directory.status(&id) {
            PeerStatus::Trusted => Ok(()),
            PeerStatus::Revoked => Err(CertificateError::Revoked.into()),
            PeerStatus::Unknown => Err(CertificateError::ApplicationVerificationFailure.into()),
        }
    }

    fn signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, certificate, dss, &self.provider.signature_verification_algorithms)
    }
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.check(end_entity).map(|()| ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(PeerIncompatible::Tls13RequiredForQuic.into())
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.signature(message, cert, dss)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

impl ClientCertVerifier for Verifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        self.check(end_entity).map(|()| ClientCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(PeerIncompatible::Tls13RequiredForQuic.into())
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.signature(message, cert, dss)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

fn verifier(policy: Policy) -> Arc<Verifier> {
    Arc::new(Verifier { policy, provider: Arc::new(rustls::crypto::aws_lc_rs::default_provider()) })
}

fn setup_failed(e: impl fmt::Display) -> Error {
    Error::internal(format!("TLS could not be set up: {e}"))
}

pub fn server_config(
    identity: &Identity,
    policy: Policy,
    alpn: &[&[u8]],
    config: &NodeConfig,
) -> Result<quinn::ServerConfig> {
    let mut transport = transport(config)?;
    if matches!(policy, Policy::AnyKey) {
        // Enough for one exchange of small messages. `lift_limits` undoes it for trusted peers.
        transport.max_concurrent_bidi_streams(1u32.into()).receive_window(STRANGER_WINDOW.into());
    }
    let verifier = verifier(policy);
    let mut tls = rustls::ServerConfig::builder_with_provider(verifier.provider.clone())
        .with_protocol_versions(&[&TLS13])
        .map_err(setup_failed)?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![identity.certificate().clone()], identity.private_key())
        .map_err(setup_failed)?;
    tls.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    // A resumed session skips the certificate check, so a revoked peer could return.
    tls.session_storage = Arc::new(NoServerSessionStorage {});
    tls.send_tls13_tickets = 0;
    let crypto = QuicServerConfig::try_from(tls).map_err(setup_failed)?;
    let mut server = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    server.transport_config(Arc::new(transport));
    Ok(server)
}

/// Gives a connection the limits of a trusted peer, even when it was accepted
/// while a code is shown.
pub fn lift_limits(connection: &quinn::Connection, config: &NodeConfig) {
    connection.set_max_concurrent_bi_streams(config.max_calls_per_peer.into());
    connection.set_receive_window(PEER_WINDOW.into());
}

pub fn client_config(
    identity: &Identity,
    policy: Policy,
    alpn: &[u8],
    config: &NodeConfig,
) -> Result<quinn::ClientConfig> {
    let verifier = verifier(policy);
    let mut tls = rustls::ClientConfig::builder_with_provider(verifier.provider.clone())
        .with_protocol_versions(&[&TLS13])
        .map_err(setup_failed)?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(vec![identity.certificate().clone()], identity.private_key())
        .map_err(setup_failed)?;
    tls.alpn_protocols = vec![alpn.to_vec()];
    tls.enable_sni = false;
    tls.resumption = Resumption::disabled();
    let crypto = QuicClientConfig::try_from(tls).map_err(setup_failed)?;
    let mut client = quinn::ClientConfig::new(Arc::new(crypto));
    client.transport_config(Arc::new(transport(config)?));
    Ok(client)
}

fn transport(config: &NodeConfig) -> Result<quinn::TransportConfig> {
    let mut t = quinn::TransportConfig::default();
    t.max_idle_timeout(Some(
        config.idle_timeout.try_into().map_err(|_| Error::invalid("The idle timeout is too long."))?,
    ))
    .keep_alive_interval(Some(config.keep_alive))
    .max_concurrent_bidi_streams(config.max_calls_per_peer.into())
    .max_concurrent_uni_streams(0u32.into())
    .datagram_receive_buffer_size(None)
    .receive_window(PEER_WINDOW.into());
    Ok(t)
}
