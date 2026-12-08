// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Per-session certificate authority for TLS interception.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose, SanType,
};

// Long enough for any install, short enough that a CA left behind by a killed
// run soon stops being usable.
const VALIDITY: Duration = Duration::from_secs(24 * 60 * 60);
// Keeps new leaves valid if the clock is set back during the run.
const BACKDATE: Duration = Duration::from_secs(60 * 60);

/// Certificate authority that signs one session's leaf certificates.
pub struct CertificateAuthority {
    params: CertificateParams,
    key_pair: KeyPair,
    certificate_pem: String,
    certificate_path: PathBuf,
}

impl std::fmt::Debug for CertificateAuthority {
    /// Redacts the certificate and key material — a CA's private key must never
    /// land in a debug dump.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CertificateAuthority")
            .field("certificate_path", &self.certificate_path)
            .finish_non_exhaustive()
    }
}

/// Anything that can go wrong loading, creating, or persisting the CA.
#[derive(Debug)]
pub enum CaError {
    /// Certificate/key generation failed.
    Generation(String),
    /// Writing the CA certificate or key to disk failed.
    Io {
        /// The path involved.
        path: PathBuf,
        /// The underlying I/O error.
        source: std::io::Error,
    },
}

impl std::fmt::Display for CaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CaError::Generation(why) => write!(f, "certificate generation failed: {why}"),
            CaError::Io { path, source } => {
                write!(f, "CA file I/O failed for {}: {source}", path.display())
            }
        }
    }
}

impl std::error::Error for CaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            CaError::Io { source, .. } => Some(source),
            CaError::Generation(_) => None,
        }
    }
}

/// Per-session paths for the CA certificate and key.
#[derive(Clone, Debug)]
pub struct CaPaths {
    /// Path to the PEM-encoded CA certificate (the file a client trusts).
    pub certificate: PathBuf,
    /// Path to the PEM-encoded CA private key.
    pub key: PathBuf,
}

impl CaPaths {
    /// Returns CA certificate and key paths inside `directory`.
    pub fn in_directory(directory: &Path) -> CaPaths {
        CaPaths {
            certificate: directory.join("cscf-ca.crt"),
            key: directory.join("cscf-ca.key"),
        }
    }
}

impl CertificateAuthority {
    /// Generates and persists a fresh CA for this session.
    pub fn create(common_name: &str, paths: &CaPaths) -> Result<Self, CaError> {
        let key_pair = KeyPair::generate().map_err(|e| CaError::Generation(e.to_string()))?;
        let params = Self::build_ca_params(common_name)?;
        let certificate_pem = params
            .self_signed(&key_pair)
            .map_err(|e| CaError::Generation(e.to_string()))?
            .pem();

        // Restrict the interception key to its owner even within the private workspace.
        write_file(&paths.certificate, certificate_pem.as_bytes())?;
        write_private_file(&paths.key, key_pair.serialize_pem().as_bytes())?;

        Ok(CertificateAuthority {
            params,
            key_pair,
            certificate_pem,
            certificate_path: paths.certificate.clone(),
        })
    }

    fn build_ca_params(common_name: &str) -> Result<CertificateParams, CaError> {
        let mut params = CertificateParams::new(Vec::<String>::new())
            .map_err(|e| CaError::Generation(e.to_string()))?;
        set_validity(&mut params, SystemTime::now())?;
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
            KeyUsagePurpose::DigitalSignature,
        ];
        params
            .distinguished_name
            .push(DnType::CommonName, common_name);
        params
            .distinguished_name
            .push(DnType::OrganizationName, "Continuum Supply Chain Firewall");
        Ok(params)
    }

    /// The CA certificate in PEM form.
    pub fn certificate_pem(&self) -> &str {
        &self.certificate_pem
    }

    /// Returns the persisted CA certificate path.
    pub fn certificate_path(&self) -> &Path {
        &self.certificate_path
    }

    /// Mints a server-auth leaf certificate for `host`.
    pub fn mint_leaf(&self, host: &str) -> Result<LeafCertificate, CaError> {
        // rcgen accepts an empty DNS SAN, but CONNECT targets must name a host.
        if host.is_empty() {
            return Err(CaError::Generation(
                "cannot mint a leaf certificate for an empty host".to_string(),
            ));
        }
        let mut params = CertificateParams::new(vec![host.to_string()])
            .map_err(|e| CaError::Generation(e.to_string()))?;
        params.not_before = self.params.not_before;
        params.not_after = self.params.not_after;
        params.distinguished_name.push(DnType::CommonName, host);
        params.subject_alt_names = vec![san_for_host(host)?];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];

        let leaf_key = KeyPair::generate().map_err(|e| CaError::Generation(e.to_string()))?;
        let leaf_certificate = params
            .signed_by(
                &leaf_key,
                &Issuer::from_params(&self.params, &self.key_pair),
            )
            .map_err(|e| CaError::Generation(e.to_string()))?;

        Ok(LeafCertificate {
            certificate_pem: leaf_certificate.pem(),
            key_pem: leaf_key.serialize_pem(),
        })
    }
}

/// Makes a certificate valid from shortly before `now` until a day after it.
fn set_validity(params: &mut CertificateParams, now: SystemTime) -> Result<(), CaError> {
    let since_epoch = now
        .duration_since(UNIX_EPOCH)
        .map_err(|e| CaError::Generation(format!("system clock is before 1970: {e}")))?;
    let now = rcgen::date_time_ymd(1970, 1, 1) + since_epoch;
    params.not_before = now - BACKDATE;
    params.not_after = now + VALIDITY;
    Ok(())
}

/// Selects the SAN type required by a CONNECT host.
fn san_for_host(host: &str) -> Result<SanType, CaError> {
    match host.parse::<IpAddr>() {
        Ok(ip) => Ok(SanType::IpAddress(ip)),
        Err(_) => Ok(SanType::DnsName(host.to_string().try_into().map_err(
            |e| CaError::Generation(format!("invalid host '{host}': {e}")),
        )?)),
    }
}

/// A freshly-minted, CA-signed leaf certificate for one host, PEM-encoded.
#[derive(Clone, Debug)]
pub struct LeafCertificate {
    /// The leaf certificate in PEM form.
    pub certificate_pem: String,
    /// The leaf's private key in PEM form.
    pub key_pem: String,
}

fn write_file(path: &Path, contents: &[u8]) -> Result<(), CaError> {
    std::fs::write(path, contents).map_err(|source| CaError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Write `contents` to `path` as an owner-only-readable file (`0600` on Unix).
///
/// Used for the CA private key. On Unix the file is created via `OpenOptions`
/// with mode `0600` so it is never briefly world-readable, and any existing
/// file is truncated (an interception CA key is not append-only). On non-Unix
/// platforms it falls back to a plain write.
fn write_private_file(path: &Path, contents: &[u8]) -> Result<(), CaError> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let io = |source| CaError::Io {
            path: path.to_path_buf(),
            source,
        };
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map_err(io)?;
        file.write_all(contents).map_err(io)?;
    }
    #[cfg(not(unix))]
    {
        write_file(path, contents)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use tempfile::TempDir;

    /// A private session directory plus this run's CA paths inside it. The
    /// returned [`TempDir`] must be kept alive for the duration of the test; it
    /// removes the directory (and the CA material) when dropped.
    fn session_paths() -> (TempDir, CaPaths) {
        let dir = TempDir::new().unwrap();
        let paths = CaPaths::in_directory(dir.path());
        (dir, paths)
    }

    #[test]
    fn create_writes_certificate_and_key() {
        let (_dir, paths) = session_paths();

        let ca = CertificateAuthority::create("cscf-ca", &paths).unwrap();
        assert!(ca.certificate_pem().contains("BEGIN CERTIFICATE"));
        assert!(paths.certificate.exists());
        assert!(paths.key.exists());
        assert_eq!(ca.certificate_path(), paths.certificate);
    }

    #[cfg(unix)]
    #[test]
    fn created_private_key_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let (_dir, paths) = session_paths();
        CertificateAuthority::create("cscf-ca", &paths).unwrap();

        // The enclosing directory is created 0700 by the session workspace, not
        // by this module.
        let key_mode = std::fs::metadata(&paths.key).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            key_mode, 0o600,
            "CA private key must be 0600, was {key_mode:o}"
        );
    }

    #[test]
    fn each_session_generates_a_distinct_ephemeral_ca() {
        let (_dir_a, paths_a) = session_paths();
        let (_dir_b, paths_b) = session_paths();

        CertificateAuthority::create("cscf-ca", &paths_a).unwrap();
        CertificateAuthority::create("cscf-ca", &paths_b).unwrap();

        let key_a = std::fs::read_to_string(&paths_a.key).unwrap();
        let key_b = std::fs::read_to_string(&paths_b.key).unwrap();
        assert_ne!(key_a, key_b, "each session must generate a fresh CA key");

        let cert_a = std::fs::read_to_string(&paths_a.certificate).unwrap();
        let cert_b = std::fs::read_to_string(&paths_b.certificate).unwrap();
        assert_ne!(cert_a, cert_b, "each session must generate a fresh CA cert");
    }

    #[test]
    fn presents_exactly_the_certificate_it_wrote() {
        // The client trusts the certificate file cscf writes (via
        // CARGO_HTTP_CAINFO / NODE_EXTRA_CA_CERTS / REQUESTS_CA_BUNDLE), so the
        // proxy must present byte-for-byte that certificate. Generating once per
        // session makes this trivially true — there is no rebuilt certificate
        // with a mismatched serial to trip strict verifiers (OpenSSL error 19).
        let (_dir, paths) = session_paths();
        let ca = CertificateAuthority::create("cscf-ca", &paths).unwrap();
        let written = std::fs::read_to_string(&paths.certificate).unwrap();
        assert_eq!(ca.certificate_pem(), written);
    }

    #[test]
    fn mints_a_leaf_for_a_host() {
        let (_dir, paths) = session_paths();

        let ca = CertificateAuthority::create("cscf-ca", &paths).unwrap();
        let leaf = ca.mint_leaf("registry.npmjs.org").unwrap();
        assert!(leaf.certificate_pem.contains("BEGIN CERTIFICATE"));
        assert!(leaf.key_pem.contains("BEGIN PRIVATE KEY"));
        let other = ca.mint_leaf("files.pythonhosted.org").unwrap();
        assert_ne!(leaf.certificate_pem, other.certificate_pem);
    }

    #[test]
    fn san_type_matches_the_host_shape() {
        // A hostname gets a DNS SAN; IPv4/IPv6 literals get an IP-address SAN,
        // which is what TLS clients validate an IP-addressed server against.
        assert!(matches!(
            san_for_host("registry.npmjs.org").unwrap(),
            SanType::DnsName(_)
        ));
        assert!(matches!(
            san_for_host("140.82.112.3").unwrap(),
            SanType::IpAddress(_)
        ));
        assert!(matches!(
            san_for_host("2606:50c0:8000::153").unwrap(),
            SanType::IpAddress(_)
        ));
    }

    #[test]
    fn mints_a_leaf_for_an_ip_host() {
        let (_dir, paths) = session_paths();
        let ca = CertificateAuthority::create("cscf-ca", &paths).unwrap();
        let ip_leaf = ca.mint_leaf("140.82.112.3").unwrap();
        assert!(ip_leaf.certificate_pem.contains("BEGIN CERTIFICATE"));
    }

    #[test]
    fn rejects_an_invalid_host() {
        let (_dir, paths) = session_paths();
        let ca = CertificateAuthority::create("cscf-ca", &paths).unwrap();
        assert!(ca.mint_leaf("").is_err());
    }

    fn unix_now() -> i64 {
        let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        i64::try_from(since_epoch.as_secs()).unwrap()
    }

    fn parse_certificate(pem: &str) -> x509_parser::pem::Pem {
        x509_parser::pem::parse_x509_pem(pem.as_bytes()).unwrap().1
    }

    #[test]
    fn ca_and_leaves_are_valid_from_an_hour_ago_for_a_day() {
        let (_dir, paths) = session_paths();
        let before = unix_now();
        let ca = CertificateAuthority::create("cscf-ca", &paths).unwrap();
        let leaf = ca.mint_leaf("registry.npmjs.org").unwrap();
        let after = unix_now();

        for (name, pem) in [
            ("CA", ca.certificate_pem()),
            ("leaf", leaf.certificate_pem.as_str()),
        ] {
            let pem = parse_certificate(pem);
            let certificate = pem.parse_x509().unwrap();
            let not_before = certificate.validity().not_before.timestamp();
            let not_after = certificate.validity().not_after.timestamp();
            assert!(
                (before - 3600..=after - 3600).contains(&not_before),
                "{name} not_before {not_before} should be an hour before {before}..={after}"
            );
            assert!(
                (before + 86_400..=after + 86_400).contains(&not_after),
                "{name} not_after {not_after} should be a day after {before}..={after}"
            );
        }
    }

    #[test]
    fn ca_can_sign_leaves_but_not_other_cas() {
        let (_dir, paths) = session_paths();
        let ca = CertificateAuthority::create("cscf-ca", &paths).unwrap();

        let pem = parse_certificate(ca.certificate_pem());
        let certificate = pem.parse_x509().unwrap();
        let constraints = certificate
            .basic_constraints()
            .unwrap()
            .expect("the CA has basic constraints")
            .value;
        assert!(constraints.ca);
        assert_eq!(constraints.path_len_constraint, Some(0));
    }

    #[test]
    fn leaves_name_the_ca_as_their_issuer() {
        let (_dir, paths) = session_paths();
        let ca = CertificateAuthority::create("cscf-ca", &paths).unwrap();
        let leaf = ca.mint_leaf("registry.npmjs.org").unwrap();

        let ca_pem = parse_certificate(ca.certificate_pem());
        let ca_certificate = ca_pem.parse_x509().unwrap();
        let leaf_pem = parse_certificate(&leaf.certificate_pem);
        let leaf_certificate = leaf_pem.parse_x509().unwrap();
        assert_eq!(
            leaf_certificate.issuer().as_raw(),
            ca_certificate.subject().as_raw()
        );
    }

    #[test]
    fn leaves_verify_against_the_ca() {
        use rustls::client::WebPkiServerVerifier;
        use rustls::client::danger::ServerCertVerifier;
        use rustls_pki_types::{CertificateDer, ServerName, UnixTime};
        use std::sync::Arc;

        fn der(pem: &str) -> CertificateDer<'static> {
            rustls_pemfile::certs(&mut pem.as_bytes())
                .next()
                .unwrap()
                .unwrap()
        }

        let (_dir, paths) = session_paths();
        let ca = CertificateAuthority::create("cscf-ca", &paths).unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(der(ca.certificate_pem())).unwrap();
        // Installs the process-default crypto provider the verifier builds with.
        crate::proxy::tls::server_config_for_host(&ca, "registry.npmjs.org").unwrap();
        let verifier = WebPkiServerVerifier::builder(Arc::new(roots))
            .build()
            .unwrap();

        for host in ["registry.npmjs.org", "140.82.112.3"] {
            let leaf = ca.mint_leaf(host).unwrap();
            verifier
                .verify_server_cert(
                    &der(&leaf.certificate_pem),
                    &[],
                    &ServerName::try_from(host).unwrap(),
                    &[],
                    UnixTime::now(),
                )
                .unwrap_or_else(|e| panic!("leaf for {host} must chain to the CA: {e}"));
        }
    }
}
