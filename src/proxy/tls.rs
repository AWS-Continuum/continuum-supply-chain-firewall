// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Building a rustls server configuration that presents a CA-signed leaf.
//!
//! Given the proxy's [`CertificateAuthority`] and a host, this mints a leaf for
//! that host and wraps it in a [`rustls::ServerConfig`] the proxy uses to
//! terminate the client's TLS while impersonating the host.

use std::sync::Arc;

use rustls::ServerConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

use crate::proxy::ca::{CaError, CertificateAuthority};

/// Errors building a per-host TLS server configuration.
#[derive(Debug)]
pub enum TlsError {
    /// Minting the leaf certificate failed.
    Ca(CaError),
    /// Parsing the minted PEM or building the rustls config failed.
    Config(String),
}

impl std::fmt::Display for TlsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TlsError::Ca(e) => write!(f, "{e}"),
            TlsError::Config(why) => write!(f, "TLS config error: {why}"),
        }
    }
}

impl std::error::Error for TlsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            TlsError::Ca(e) => Some(e),
            TlsError::Config(_) => None,
        }
    }
}

/// Build a [`rustls::ServerConfig`] that presents a freshly-minted, CA-signed
/// leaf for `host`.
///
/// The returned config advertises only HTTP/1.1 via ALPN. Modern clients
/// (notably node/npm) offer HTTP/2 in the ClientHello; if we let them negotiate
/// h2 they'd send an HTTP/2 preface into our HTTP/1.1 parser and stall.
/// Advertising only `http/1.1` forces the fallback this proxy speaks.
pub fn server_config_for_host(
    ca: &CertificateAuthority,
    host: &str,
) -> Result<ServerConfig, TlsError> {
    install_crypto_provider();
    let leaf = ca.mint_leaf(host).map_err(TlsError::Ca)?;

    let leaf_cert = parse_single_cert(&leaf.certificate_pem)?;
    let ca_cert = parse_single_cert(ca.certificate_pem())?;
    let key = parse_private_key(&leaf.key_pem)?;

    // Chain is leaf first, then the CA, so the client can build the path to the
    // (installed & trusted) CA anchor.
    let chain = vec![leaf_cert, ca_cert];

    let mut config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .map_err(|e| TlsError::Config(format!("with_single_cert: {e}")))?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

/// Wrap a [`ServerConfig`] in the `Arc` rustls connections require.
pub fn shared(config: ServerConfig) -> Arc<ServerConfig> {
    Arc::new(config)
}

/// Install the `aws-lc-rs` crypto provider as the process default, once.
///
/// The dependency tree enables both rustls crypto backends (`aws-lc-rs` here
/// and in the AWS SDK stack, `ring` through reqwest), so rustls cannot
/// auto-select one and panics on first use unless a default is installed. We
/// pick `aws-lc-rs` because it offers the X25519MLKEM768 post-quantum hybrid
/// key exchange and `ring` does not. `install_default` errors if a provider is
/// already installed, which is fine — we only need one to win the race, so the
/// result is intentionally ignored.
fn install_crypto_provider() {
    use std::sync::Once;
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
}

fn parse_single_cert(pem: &str) -> Result<CertificateDer<'static>, TlsError> {
    rustls_pemfile::certs(&mut pem.as_bytes())
        .next()
        .ok_or_else(|| TlsError::Config("no certificate found in PEM".to_string()))?
        .map_err(|e| TlsError::Config(format!("certificate parse error: {e}")))
}

fn parse_private_key(pem: &str) -> Result<PrivateKeyDer<'static>, TlsError> {
    rustls_pemfile::private_key(&mut pem.as_bytes())
        .map_err(|e| TlsError::Config(format!("private key parse error: {e}")))?
        .ok_or_else(|| TlsError::Config("no private key found in PEM".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::ca::{CaPaths, CertificateAuthority};

    fn test_ca() -> CertificateAuthority {
        let dir = tempfile::TempDir::new().unwrap();
        let paths = CaPaths::in_directory(dir.path());
        CertificateAuthority::create("cscf-ca", &paths).unwrap()
    }

    #[test]
    fn builds_a_server_config_for_a_host() {
        let ca = test_ca();
        let config = server_config_for_host(&ca, "registry.npmjs.org").unwrap();
        assert_eq!(config.alpn_protocols, vec![b"http/1.1".to_vec()]);
    }

    #[test]
    fn empty_host_is_rejected() {
        let ca = test_ca();
        let err = server_config_for_host(&ca, "").unwrap_err();
        assert!(matches!(err, TlsError::Ca(_)));
    }

    use rustls::crypto::aws_lc_rs::{self, cipher_suite, kx_group};
    use rustls::crypto::{CryptoProvider, SupportedKxGroup};
    use rustls::{ClientConfig, ClientConnection, ServerConnection, SupportedCipherSuite};

    const HOST: &str = "registry.npmjs.org";

    struct Negotiated {
        version: rustls::ProtocolVersion,
        group: rustls::NamedGroup,
        suite: rustls::CipherSuite,
        alpn: Option<Vec<u8>>,
        kind: rustls::HandshakeKind,
    }

    fn handshake(
        versions: &[&'static rustls::SupportedProtocolVersion],
        kx_groups: Vec<&'static dyn SupportedKxGroup>,
        cipher_suites: Vec<SupportedCipherSuite>,
    ) -> Negotiated {
        let ca = test_ca();
        let server_config = shared(server_config_for_host(&ca, HOST).unwrap());

        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(parse_single_cert(ca.certificate_pem()).unwrap())
            .unwrap();
        let provider = CryptoProvider {
            kx_groups,
            cipher_suites,
            ..aws_lc_rs::default_provider()
        };
        let mut client_config = ClientConfig::builder_with_provider(Arc::new(provider))
            .with_protocol_versions(versions)
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        client_config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

        let mut client =
            ClientConnection::new(Arc::new(client_config), HOST.try_into().unwrap()).unwrap();
        let mut server = ServerConnection::new(server_config).unwrap();
        while client.is_handshaking() || server.is_handshaking() {
            let mut wire = Vec::new();
            while client.wants_write() {
                client.write_tls(&mut wire).unwrap();
            }
            server.read_tls(&mut wire.as_slice()).unwrap();
            server.process_new_packets().unwrap();
            wire.clear();
            while server.wants_write() {
                server.write_tls(&mut wire).unwrap();
            }
            client.read_tls(&mut wire.as_slice()).unwrap();
            client.process_new_packets().unwrap();
        }

        Negotiated {
            version: client.protocol_version().unwrap(),
            group: client.negotiated_key_exchange_group().unwrap().name(),
            suite: client.negotiated_cipher_suite().unwrap().suite(),
            alpn: client.alpn_protocol().map(<[u8]>::to_vec),
            kind: client.handshake_kind().unwrap(),
        }
    }

    fn default_client_handshake(
        versions: &[&'static rustls::SupportedProtocolVersion],
    ) -> Negotiated {
        let provider = aws_lc_rs::default_provider();
        handshake(versions, provider.kx_groups, provider.cipher_suites)
    }

    #[test]
    fn tls13_handshake_negotiates_hybrid_post_quantum_key_exchange() {
        let negotiated = default_client_handshake(&[&rustls::version::TLS13]);
        assert_eq!(negotiated.version, rustls::ProtocolVersion::TLSv1_3);
        assert_eq!(negotiated.group, rustls::NamedGroup::X25519MLKEM768);
        assert_eq!(
            negotiated.suite,
            rustls::CipherSuite::TLS13_AES_256_GCM_SHA384
        );
        assert_eq!(negotiated.alpn.as_deref(), Some(&b"http/1.1"[..]));
        assert_eq!(negotiated.kind, rustls::HandshakeKind::Full);
    }

    #[test]
    fn tls12_handshake_negotiates_ecdhe_ecdsa() {
        let negotiated = default_client_handshake(&[&rustls::version::TLS12]);
        assert_eq!(negotiated.version, rustls::ProtocolVersion::TLSv1_2);
        assert_eq!(negotiated.group, rustls::NamedGroup::secp384r1);
        assert_eq!(
            negotiated.suite,
            rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384
        );
    }

    #[test]
    fn classical_only_clients_negotiate_each_classical_group() {
        for (group, expected) in [
            (kx_group::X25519, rustls::NamedGroup::X25519),
            (kx_group::SECP256R1, rustls::NamedGroup::secp256r1),
            (kx_group::SECP384R1, rustls::NamedGroup::secp384r1),
        ] {
            for version in [&rustls::version::TLS13, &rustls::version::TLS12] {
                let suites = aws_lc_rs::default_provider().cipher_suites;
                let negotiated = handshake(&[version], vec![group], suites);
                assert_eq!(negotiated.group, expected);
            }
        }
    }

    #[test]
    fn chacha20_only_clients_negotiate() {
        for (version, suite) in [
            (
                &rustls::version::TLS13,
                cipher_suite::TLS13_CHACHA20_POLY1305_SHA256,
            ),
            (
                &rustls::version::TLS12,
                cipher_suite::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256,
            ),
        ] {
            let groups = vec![kx_group::X25519];
            let negotiated = handshake(&[version], groups, vec![suite]);
            assert_eq!(negotiated.suite, suite.suite());
        }
    }
}
