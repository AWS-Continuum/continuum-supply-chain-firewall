// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Minimal reader for the trusted-certificate entries of a Java KeyStore (JKS).
//!
//! JDKs before 18 (including the JDK 17 LTS) ship `lib/security/cacerts` in the
//! JKS format; it only became PKCS12 in JDK 18 (JDK-8275252). The Maven adapter
//! needs just the trust anchors from it to build the per-run PKCS12 trust store,
//! so this reads the JKS layout and returns the trusted certificates.
//!
//! JKS has no published specification; the layout is defined by OpenJDK's
//! [`JavaKeyStore`](https://github.com/openjdk/jdk/blob/master/src/java.base/share/classes/sun/security/provider/JavaKeyStore.java)
//! (`engineLoad`).

/// The JKS file signature.
const MAGIC: [u8; 4] = [0xFE, 0xED, 0xFE, 0xED];

/// Entry tag for a private key with its certificate chain.
const PRIVATE_KEY_TAG: u32 = 1;

/// Entry tag for a trusted certificate.
const TRUSTED_CERTIFICATE_TAG: u32 = 2;

/// Length of the trailing SHA-1 integrity digest.
const DIGEST_LENGTH: usize = 20;

/// The only certificate type a JDK trust store holds.
const X509_TYPE: &str = "X.509";

#[derive(Debug, PartialEq, Eq)]
pub(super) struct TrustedCertificate {
    pub(super) alias: String,
    pub(super) der: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum JksError {
    /// The data does not start with the JKS signature.
    NotJks,
    /// The data ends before the structure it declares.
    Truncated,
    /// A store version other than 1 or 2.
    UnsupportedVersion(u32),
    /// An entry tag other than private key or trusted certificate.
    UnknownEntryTag(u32),
    /// A certificate whose type is not X.509.
    UnsupportedCertificateType(String),
}

impl std::fmt::Display for JksError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JksError::NotJks => formatter.write_str("not a JKS key store"),
            JksError::Truncated => formatter.write_str("JKS key store is truncated"),
            JksError::UnsupportedVersion(version) => {
                write!(formatter, "unsupported JKS version {version}")
            }
            JksError::UnknownEntryTag(tag) => write!(formatter, "unknown JKS entry tag {tag}"),
            JksError::UnsupportedCertificateType(certificate_type) => {
                write!(
                    formatter,
                    "unsupported certificate type '{certificate_type}'"
                )
            }
        }
    }
}

impl std::error::Error for JksError {}

pub(super) fn is_jks(bytes: &[u8]) -> bool {
    bytes.starts_with(&MAGIC)
}

/// Read every trusted-certificate entry from a JKS store, in store order.
pub(super) fn trusted_certificates(bytes: &[u8]) -> Result<Vec<TrustedCertificate>, JksError> {
    if !is_jks(bytes) {
        return Err(JksError::NotJks);
    }
    let mut reader = Reader {
        bytes,
        position: MAGIC.len(),
    };
    let version = reader.u32()?;
    if version != 1 && version != 2 {
        return Err(JksError::UnsupportedVersion(version));
    }
    let typed_certificates = version == 2;

    let entry_count = reader.u32()?;
    let mut certificates = Vec::new();
    for _ in 0..entry_count {
        let tag = reader.u32()?;
        let alias = reader.utf()?;
        reader.take(8)?; // creation date
        match tag {
            PRIVATE_KEY_TAG => {
                let key_length = reader.length()?;
                reader.take(key_length)?;
                let chain_length = reader.u32()?;
                for _ in 0..chain_length {
                    reader.certificate(typed_certificates)?;
                }
            }
            TRUSTED_CERTIFICATE_TAG => {
                let der = reader.certificate(typed_certificates)?.to_vec();
                certificates.push(TrustedCertificate { alias, der });
            }
            other => return Err(JksError::UnknownEntryTag(other)),
        }
    }
    reader.take(DIGEST_LENGTH)?;
    Ok(certificates)
}

/// A bounds-checked big-endian cursor over the store bytes.
struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8], JksError> {
        let end = self
            .position
            .checked_add(length)
            .ok_or(JksError::Truncated)?;
        let slice = self
            .bytes
            .get(self.position..end)
            .ok_or(JksError::Truncated)?;
        self.position = end;
        Ok(slice)
    }

    fn u16(&mut self) -> Result<u16, JksError> {
        let bytes = self.take(2)?;
        Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&mut self) -> Result<u32, JksError> {
        let bytes = self.take(4)?;
        Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn length(&mut self) -> Result<usize, JksError> {
        usize::try_from(self.u32()?).map_err(|_| JksError::Truncated)
    }

    /// A Java `writeUTF` string. Modified UTF-8 differs from UTF-8 only for NUL
    /// and supplementary characters, which matter nowhere this reader uses
    /// strings (aliases are labels; the type is compared to ASCII), so a lossy
    /// UTF-8 decode is enough.
    fn utf(&mut self) -> Result<String, JksError> {
        let length = usize::from(self.u16()?);
        Ok(String::from_utf8_lossy(self.take(length)?).into_owned())
    }

    fn certificate(&mut self, typed: bool) -> Result<&'a [u8], JksError> {
        if typed {
            let certificate_type = self.utf()?;
            if certificate_type != X509_TYPE {
                return Err(JksError::UnsupportedCertificateType(certificate_type));
            }
        }
        let length = self.length()?;
        self.take(length)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// One entry for [`jks_store`]: a trusted certificate, or a private key with
    /// a certificate chain.
    pub(in crate::pm::maven) enum TestEntry<'a> {
        Trusted(&'a str, &'a [u8]),
        PrivateKey(&'a str, &'a [&'a [u8]]),
    }

    fn put_utf(out: &mut Vec<u8>, value: &str) {
        out.extend_from_slice(&u16::try_from(value.len()).unwrap().to_be_bytes());
        out.extend_from_slice(value.as_bytes());
    }

    fn put_certificate(out: &mut Vec<u8>, version: u32, der: &[u8]) {
        if version == 2 {
            put_utf(out, X509_TYPE);
        }
        out.extend_from_slice(&u32::try_from(der.len()).unwrap().to_be_bytes());
        out.extend_from_slice(der);
    }

    /// Serialize a JKS store in the layout the JDK writes, with a placeholder
    /// digest (the reader does not verify it).
    pub(in crate::pm::maven) fn jks_store(version: u32, entries: &[TestEntry<'_>]) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&version.to_be_bytes());
        out.extend_from_slice(&u32::try_from(entries.len()).unwrap().to_be_bytes());
        for entry in entries {
            match entry {
                TestEntry::Trusted(alias, der) => {
                    out.extend_from_slice(&TRUSTED_CERTIFICATE_TAG.to_be_bytes());
                    put_utf(&mut out, alias);
                    out.extend_from_slice(&1_700_000_000_000_u64.to_be_bytes());
                    put_certificate(&mut out, version, der);
                }
                TestEntry::PrivateKey(alias, chain) => {
                    out.extend_from_slice(&PRIVATE_KEY_TAG.to_be_bytes());
                    put_utf(&mut out, alias);
                    out.extend_from_slice(&1_700_000_000_000_u64.to_be_bytes());
                    let key = [0xAB_u8; 16];
                    out.extend_from_slice(&u32::try_from(key.len()).unwrap().to_be_bytes());
                    out.extend_from_slice(&key);
                    out.extend_from_slice(&u32::try_from(chain.len()).unwrap().to_be_bytes());
                    for der in *chain {
                        put_certificate(&mut out, version, der);
                    }
                }
            }
        }
        out.extend_from_slice(&[0; DIGEST_LENGTH]);
        out
    }

    #[test]
    fn reads_trusted_certificates_in_order() {
        let store = jks_store(
            2,
            &[
                TestEntry::Trusted("root-a", b"der-a"),
                TestEntry::Trusted("root-b", b"der-b"),
            ],
        );
        assert!(is_jks(&store));
        assert_eq!(
            trusted_certificates(&store).unwrap(),
            vec![
                TrustedCertificate {
                    alias: "root-a".into(),
                    der: b"der-a".to_vec()
                },
                TrustedCertificate {
                    alias: "root-b".into(),
                    der: b"der-b".to_vec()
                },
            ]
        );
    }

    #[test]
    fn reads_version_1_stores_without_certificate_types() {
        let store = jks_store(1, &[TestEntry::Trusted("root", b"der")]);
        let certificates = trusted_certificates(&store).unwrap();
        assert_eq!(certificates.len(), 1);
        assert_eq!(certificates[0].der, b"der");
    }

    #[test]
    fn skips_private_key_entries_and_keeps_reading() {
        let store = jks_store(
            2,
            &[
                TestEntry::PrivateKey("server", &[b"leaf", b"intermediate"]),
                TestEntry::Trusted("root", b"der"),
            ],
        );
        let certificates = trusted_certificates(&store).unwrap();
        assert_eq!(certificates.len(), 1);
        assert_eq!(certificates[0].alias, "root");
    }

    #[test]
    fn every_truncation_is_an_error_not_a_panic() {
        let store = jks_store(
            2,
            &[
                TestEntry::PrivateKey("k", &[b"leaf"]),
                TestEntry::Trusted("root", b"der"),
            ],
        );
        for length in MAGIC.len()..store.len() {
            assert_eq!(
                trusted_certificates(&store[..length]),
                Err(JksError::Truncated),
                "truncated at {length}"
            );
        }
    }

    #[test]
    fn rejects_non_jks_data() {
        assert!(!is_jks(b"\x30\x82\x01\x00 pkcs12"));
        assert_eq!(trusted_certificates(b"\x30\x82"), Err(JksError::NotJks));
    }

    #[test]
    fn rejects_unknown_versions_tags_and_certificate_types() {
        let mut store = jks_store(2, &[]);
        store[7] = 3;
        assert_eq!(
            trusted_certificates(&store),
            Err(JksError::UnsupportedVersion(3))
        );

        let mut store = jks_store(2, &[TestEntry::Trusted("root", b"der")]);
        store[15] = 3; // first entry's tag
        assert_eq!(
            trusted_certificates(&store),
            Err(JksError::UnknownEntryTag(3))
        );

        let mut store = jks_store(2, &[TestEntry::Trusted("root", b"der")]);
        // The type string follows tag (4), alias (2 + 4), and date (8).
        let type_offset = 12 + 4 + 2 + 4 + 8 + 2;
        store[type_offset] = b'Y';
        assert_eq!(
            trusted_certificates(&store),
            Err(JksError::UnsupportedCertificateType("Y.509".into()))
        );
    }
}
