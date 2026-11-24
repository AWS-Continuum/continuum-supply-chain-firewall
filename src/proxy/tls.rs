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

/// Install the `ring` crypto provider as the process default, once.
///
/// The dependency tree contains two rustls crypto backends (`ring`, which we
/// enable, and `aws-lc-rs`, pulled in transitively by the AWS SDK stack), so
/// rustls cannot auto-select one and panics on first use unless a default is
/// installed. We pick `ring` explicitly. `install_default` errors if a provider
/// is already installed, which is fine — we only need one to win the race, so
/// the result is intentionally ignored.
fn install_crypto_provider() {
    use std::sync::Once;
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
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
}
