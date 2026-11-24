// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Maven (`mvn`) adapter: TLS interception for repository artifact downloads.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use p12_keystore::{Certificate, KeyStore, KeyStoreEntry, Pkcs12ImportPolicy};
use tracing::warn;

mod jks;

use crate::cli::PkgRequest;
use crate::pm::{
    InterceptionKind, InterceptionMode, LaunchWorkspace, PackageManager, PreparationError,
    PreparedLaunch, path_to_env_value,
};
use crate::purl::Purl;

/// The adapter for the Apache Maven build tool.
#[derive(Debug)]
pub(super) struct Maven;

impl PackageManager for Maven {
    fn id(&self) -> &'static str {
        "maven"
    }

    fn matches(&self, executable: &str) -> bool {
        matches!(executable, "mvn" | "mvnw")
    }

    fn preferred_interception(&self) -> InterceptionKind {
        InterceptionKind::TlsProxy
    }

    fn supported_interceptions(&self) -> &'static [InterceptionKind] {
        &[InterceptionKind::TlsProxy]
    }

    fn prepare_launch(
        &self,
        request: &PkgRequest,
        interception: Option<&InterceptionMode>,
        workspace: &mut LaunchWorkspace,
    ) -> Result<PreparedLaunch, PreparationError> {
        let mut launch = PreparedLaunch::from_request(request);
        match interception {
            None => Ok(launch),
            Some(InterceptionMode::TlsProxy {
                proxy_address,
                ca_certificate_path,
            }) => {
                // Maven does not honor HTTP(S)_PROXY: routing lives in settings.xml.
                // Supply it as the global settings file (-gs), which Maven merges
                // under the user's dominant ~/.m2/settings.xml, rather than the user
                // slot (-s) which would replace their servers and proxies.
                let settings = workspace.write_file(SETTINGS_FILE, settings_xml(proxy_address))?;
                launch.add_adapter_argument("-gs");
                launch.add_adapter_argument(path_to_env_value(&settings));
                // -gs replaces the installation's conf/settings.xml. Finding and
                // merging that file differs across mvn, mvnw and Homebrew's wrapper,
                // and across settings versions, so cscf says so instead.
                warn!("{INSTALLATION_SETTINGS_WARNING}");

                // Maven gives a user-settings proxy precedence over the global one
                // supplied above, so an active <proxy> in ~/.m2/settings.xml routes
                // around cscf.
                if user_settings_has_active_proxy() {
                    warn!(
                        "an active <proxy> in ~/.m2/settings.xml takes precedence over \
                         cscf; this run's downloads are NOT inspected"
                    );
                }
                if args_override_settings(&request.args) {
                    warn!(
                        "a -s/-gs settings argument takes precedence over cscf; \
                         this run's downloads are NOT inspected"
                    );
                }

                // The JVM trust store replaces, not extends, the default roots, so
                // the child is given one holding the system roots plus the cscf
                // CA.
                let truststore = build_truststore(ca_certificate_path, workspace)?;
                launch.add_adapter_argument(format!(
                    "-Djavax.net.ssl.trustStore={}",
                    path_to_env_value(&truststore)
                ));
                launch.add_adapter_argument(format!(
                    "-Djavax.net.ssl.trustStorePassword={TRUSTSTORE_PASSWORD}"
                ));
                Ok(launch)
            }
            Some(InterceptionMode::RegistryProxy { .. }) => {
                Err(PreparationError::UnsupportedInterception(
                    "maven does not support registry-proxy interception".to_string(),
                ))
            }
        }
    }

    fn recognize_artifact(&self, request_path: &str) -> Option<Purl> {
        let (group_id, artifact_id, version) = artifact_download(request_path)?;
        Some(Purl::from_raw(format!(
            "pkg:maven/{group_id}/{artifact_id}@{version}"
        )))
    }
}

const SETTINGS_FILE: &str = "settings.xml";

const INSTALLATION_SETTINGS_WARNING: &str = "Maven's installation settings (conf/settings.xml) \
     don't apply during a cscf run; put mirrors, servers and other settings in \
     ~/.m2/settings.xml";

const TRUSTSTORE_FILE: &str = "truststore.p12";

/// Password for the generated per-run trust store. The store lives only in the
/// private workspace for one run, so the password guards nothing secret; it
/// exists because PKCS12 requires one.
const TRUSTSTORE_PASSWORD: &str = "cscf";

/// A child-scoped `settings.xml` with an active proxy pointing every HTTP and
/// HTTPS repository request at the cscf local interception proxy.
fn settings_xml(proxy_address: &str) -> String {
    let (host, port) = split_host_port(proxy_address);
    format!(
        "<settings>\n  <proxies>\n    \
         <proxy>\n      <id>cscf-http</id>\n      <active>true</active>\n      \
         <protocol>http</protocol>\n      <host>{host}</host>\n      <port>{port}</port>\n    \
         </proxy>\n    \
         <proxy>\n      <id>cscf-https</id>\n      <active>true</active>\n      \
         <protocol>https</protocol>\n      <host>{host}</host>\n      <port>{port}</port>\n    \
         </proxy>\n  </proxies>\n</settings>\n"
    )
}

/// Best-effort scan of `~/.m2/settings.xml` for a `<proxy>` Maven would treat as
/// active.
fn user_settings_has_active_proxy() -> bool {
    let Some(home) = std::env::home_dir() else {
        return false;
    };
    match std::fs::read_to_string(home.join(".m2/settings.xml")) {
        Ok(contents) => settings_declares_active_proxy(&contents),
        Err(_) => false,
    }
}

fn settings_declares_active_proxy(settings: &str) -> bool {
    settings.split("<proxy>").skip(1).any(|proxy| {
        let block = proxy.split("</proxy>").next().unwrap_or("");
        !block
            .replace(char::is_whitespace, "")
            .contains("<active>false</active>")
    })
}

fn args_override_settings(args: &[String]) -> bool {
    args.iter().any(|arg| {
        matches!(
            arg.as_str(),
            "-s" | "--settings" | "-gs" | "--global-settings"
        ) || arg.starts_with("-s=")
            || arg.starts_with("--settings=")
            || arg.starts_with("-gs=")
            || arg.starts_with("--global-settings=")
            || (arg.starts_with("-s") && !arg.starts_with("-s="))
    })
}

fn split_host_port(proxy_address: &str) -> (&str, &str) {
    let authority = proxy_address
        .split_once("://")
        .map_or(proxy_address, |(_, rest)| rest);
    authority.rsplit_once(':').unwrap_or((authority, "80"))
}

/// Write a per-run PKCS12 trust store holding the active JDK's default roots plus
/// the cscf CA, and return its path.
fn build_truststore(
    ca_certificate_path: &Path,
    workspace: &mut LaunchWorkspace,
) -> Result<PathBuf, PreparationError> {
    let cacerts_path = locate_jdk_cacerts().ok_or_else(|| {
        PreparationError::UnsupportedInterception(
            "could not locate the JDK trust store (cacerts): `java` did not report a \
             java.home containing lib/security/cacerts; put a JDK's `java` on PATH or set \
             JAVA_HOME"
                .to_string(),
        )
    })?;
    let cacerts = std::fs::read(&cacerts_path)?;
    let mut store = read_jdk_trust_store(&cacerts, &cacerts_path)?;

    let ca_der = ca_certificate_der(ca_certificate_path)?;
    let certificate = Certificate::from_der(&ca_der).map_err(|error| {
        PreparationError::UnsupportedInterception(format!(
            "could not parse the cscf CA certificate: {error}"
        ))
    })?;
    store.add_entry("cscf-ca", KeyStoreEntry::Certificate(certificate));

    let bytes = store.writer(TRUSTSTORE_PASSWORD).write().map_err(|error| {
        PreparationError::UnsupportedInterception(format!(
            "could not write the per-run trust store: {error}"
        ))
    })?;
    workspace.write_file(TRUSTSTORE_FILE, bytes)
}

/// Load the JDK's default trust anchors from its `cacerts` bytes.
///
/// JDK 18+ ships `cacerts` as PKCS12; earlier JDKs, including the JDK 17 LTS,
/// ship JKS.
fn read_jdk_trust_store(cacerts: &[u8], cacerts_path: &Path) -> Result<KeyStore, PreparationError> {
    let unreadable = |error: &dyn std::fmt::Display| {
        PreparationError::UnsupportedInterception(format!(
            "could not read the JDK trust store at {} ({error}); Maven interception \
             requires a PKCS12 or JKS cacerts",
            cacerts_path.display()
        ))
    };
    if !jks::is_jks(cacerts) {
        return KeyStore::from_pkcs12(cacerts, "", Pkcs12ImportPolicy::Relaxed)
            .map_err(|error| unreadable(&error));
    }

    let mut store = KeyStore::new();
    for trusted in jks::trusted_certificates(cacerts).map_err(|error| unreadable(&error))? {
        match Certificate::from_der(&trusted.der) {
            Ok(certificate) => {
                store.add_entry(&trusted.alias, KeyStoreEntry::Certificate(certificate));
            }
            Err(error) => warn!(
                "skipping JDK trust anchor '{}' from {}: {error}",
                trusted.alias,
                cacerts_path.display()
            ),
        }
    }
    Ok(store)
}

fn ca_certificate_der(ca_certificate_path: &Path) -> Result<Vec<u8>, PreparationError> {
    let pem = std::fs::read(ca_certificate_path)?;
    rustls_pemfile::certs(&mut pem.as_slice())
        .next()
        .and_then(Result::ok)
        .map(|certificate| certificate.to_vec())
        .ok_or_else(|| {
            PreparationError::UnsupportedInterception(
                "no certificate found in the cscf CA PEM".to_string(),
            )
        })
}

/// Locate the `cacerts` trust store of the JDK Maven will run on.
///
/// Mirrors the `mvn` launcher's choice of JVM (`$JAVA_HOME/bin/java`, else `java`
/// on `PATH`) and asks that JVM for its `java.home`. The JDK cannot be inferred
/// from the launcher's location: macOS `/usr/bin/java` is a stub outside any JDK.
fn locate_jdk_cacerts() -> Option<PathBuf> {
    let launcher = if cfg!(windows) { "java.exe" } else { "java" };
    let java = match std::env::var_os("JAVA_HOME") {
        Some(java_home) if !java_home.is_empty() => {
            Path::new(&java_home).join("bin").join(launcher)
        }
        _ => PathBuf::from(launcher),
    };
    let output = Command::new(java)
        .args(["-XshowSettings:properties", "-version"])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let java_home = java_home_from_settings(&String::from_utf8_lossy(&output.stderr))?;
    let candidate = java_home.join("lib").join("security").join("cacerts");
    candidate.is_file().then_some(candidate)
}

/// Extract `java.home` from `java -XshowSettings:properties` output (stderr).
fn java_home_from_settings(settings: &str) -> Option<PathBuf> {
    settings
        .lines()
        .find_map(|line| line.trim().strip_prefix("java.home = "))
        .map(PathBuf::from)
}

const CENTRAL_CONTEXT: &str = "maven2";

/// Extract `(groupId, artifactId, version)` from a Maven repository-layout
/// artifact download request.
///
/// See <https://github.com/package-url/purl-spec/blob/main/docs/types/definitions/maven-definition.md>.
fn artifact_download(request_path: &str) -> Option<(String, String, String)> {
    let path = request_path
        .split(['#', '?'])
        .next()
        .unwrap_or(request_path);
    let path = path.strip_prefix('/').unwrap_or(path);

    let mut segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.first() != Some(&CENTRAL_CONTEXT) {
        return None;
    }
    segments.remove(0);
    // group path (>=1) + artifactId + version + filename.
    if segments.len() < 4 {
        return None;
    }
    let file = segments[segments.len() - 1];
    let version = segments[segments.len() - 2];
    let artifact_id = segments[segments.len() - 3];
    let group_segments = &segments[..segments.len() - 3];
    if group_segments.is_empty() || version.is_empty() || artifact_id.is_empty() {
        return None;
    }

    if !is_artifact_file(file) {
        return None;
    }
    if !file_matches_coordinate(file, artifact_id, version) {
        return None;
    }

    let group_id = group_segments.join(".");
    Some((group_id, artifact_id.to_string(), version.to_string()))
}

/// Whether `file` belongs to the `<artifactId>, <version>` directory coordinate.
fn file_matches_coordinate(file: &str, artifact_id: &str, version: &str) -> bool {
    if let Some(stem) = file.strip_prefix(&format!("{artifact_id}-{version}")) {
        return matches!(stem.bytes().next(), Some(b'.') | Some(b'-'));
    }
    if let Some(base) = version.strip_suffix("-SNAPSHOT") {
        return file.starts_with(&format!("{artifact_id}-{base}-"));
    }
    false
}

fn is_artifact_file(file: &str) -> bool {
    const NON_ARTIFACT_SUFFIXES: &[&str] = &[".sha1", ".md5", ".sha256", ".sha512", ".asc"];
    if file.starts_with("maven-metadata.xml") {
        return false;
    }
    !NON_ARTIFACT_SUFFIXES
        .iter()
        .any(|suffix| file.ends_with(suffix))
}

#[cfg(test)]
mod tests {
    use super::jks::tests::{TestEntry, jks_store};
    use super::*;

    fn self_signed_der(name: &str) -> Vec<u8> {
        rcgen::generate_simple_self_signed(vec![name.to_string()])
            .unwrap()
            .cert
            .der()
            .to_vec()
    }

    #[test]
    fn a_jks_cacerts_yields_its_roots_and_round_trips_as_pkcs12() {
        let root_a = self_signed_der("root-a.example");
        let root_b = self_signed_der("root-b.example");
        let cacerts = jks_store(
            2,
            &[
                TestEntry::Trusted("root-a", &root_a),
                TestEntry::Trusted("root-b", &root_b),
            ],
        );

        let mut store = read_jdk_trust_store(&cacerts, Path::new("cacerts")).unwrap();
        assert_eq!(store.entries_len(), 2);

        let ca = Certificate::from_der(&self_signed_der("cscf-ca.example")).unwrap();
        store.add_entry("cscf-ca", KeyStoreEntry::Certificate(ca));
        let written = store.writer(TRUSTSTORE_PASSWORD).write().unwrap();
        let reloaded =
            KeyStore::from_pkcs12(&written, TRUSTSTORE_PASSWORD, Pkcs12ImportPolicy::Strict)
                .unwrap();
        assert_eq!(reloaded.entries_len(), 3);
    }

    #[test]
    fn an_unparseable_jks_root_is_skipped_not_fatal() {
        let root = self_signed_der("root.example");
        let cacerts = jks_store(
            2,
            &[
                TestEntry::Trusted("broken", b"not a certificate"),
                TestEntry::Trusted("root", &root),
            ],
        );
        let store = read_jdk_trust_store(&cacerts, Path::new("cacerts")).unwrap();
        assert_eq!(store.entries_len(), 1);
    }

    #[test]
    fn an_unreadable_cacerts_names_both_accepted_formats() {
        let truncated_jks = &jks_store(2, &[TestEntry::Trusted("root", b"der")])[..20];
        for cacerts in [b"neither format".as_slice(), truncated_jks] {
            match read_jdk_trust_store(cacerts, Path::new("cacerts")) {
                Err(PreparationError::UnsupportedInterception(message)) => {
                    assert!(message.contains("PKCS12 or JKS"), "{message}");
                }
                Err(other) => panic!("expected an unreadable-trust-store error, got {other}"),
                Ok(_) => panic!("an unreadable cacerts must not load"),
            }
        }
    }

    /// Recognize a repository-relative path as it arrives through the proxy:
    /// prefixed with Maven Central's `/maven2` context path.
    fn recognize(repository_relative_path: &str) -> Option<String> {
        let proxied = format!("/{CENTRAL_CONTEXT}{repository_relative_path}");
        Maven
            .recognize_artifact(&proxied)
            .map(|purl| purl.as_str().to_string())
    }

    #[test]
    fn matches_mvn_and_wrapper() {
        assert!(Maven.matches("mvn"));
        assert!(Maven.matches("mvnw"));
        assert!(!Maven.matches("maven"));
        assert!(!Maven.matches("mvnd"));
    }

    #[test]
    fn prefers_and_supports_only_tls() {
        assert_eq!(Maven.preferred_interception(), InterceptionKind::TlsProxy);
        assert_eq!(
            Maven.supported_interceptions(),
            &[InterceptionKind::TlsProxy]
        );
        assert!(
            !Maven
                .supported_interceptions()
                .contains(&InterceptionKind::RegistryProxy)
        );
    }

    #[test]
    fn registry_mode_is_rejected_defensively() {
        let error = Maven
            .prepare_launch(
                &PkgRequest {
                    tool: "mvn".to_string(),
                    args: vec!["install".to_string()],
                    log_level: crate::logging::LogLevel::default(),
                    forced_interception: None,
                },
                Some(&InterceptionMode::RegistryProxy {
                    registry_url: "http://127.0.0.1:8080".to_string(),
                    ca_certificate_path: None,
                }),
                &mut LaunchWorkspace::new().unwrap(),
            )
            .expect_err("maven must reject registry mode directly as well as through the session");
        assert!(
            error
                .to_string()
                .contains("maven does not support registry-proxy")
        );
    }

    #[test]
    fn settings_route_both_protocols_through_the_proxy() {
        let xml = settings_xml("127.0.0.1:8080");
        assert!(xml.contains("<host>127.0.0.1</host>"), "{xml}");
        assert!(xml.contains("<port>8080</port>"), "{xml}");
        assert!(xml.contains("<protocol>http</protocol>"), "{xml}");
        assert!(xml.contains("<protocol>https</protocol>"), "{xml}");
        assert!(xml.contains("<active>true</active>"), "{xml}");
    }

    #[test]
    fn detects_an_active_user_proxy() {
        // A bare proxy (active defaults to true) and an explicitly-active one both
        // count; the bypass warning depends on catching these.
        assert!(settings_declares_active_proxy(
            "<settings><proxies><proxy><host>h</host></proxy></proxies></settings>"
        ));
        assert!(settings_declares_active_proxy(
            "<settings><proxies><proxy><active>true</active><host>h</host></proxy></proxies></settings>"
        ));
    }

    #[test]
    fn ignores_a_disabled_or_absent_user_proxy() {
        assert!(!settings_declares_active_proxy(
            "<settings><proxies><proxy><active>false</active><host>h</host></proxy></proxies></settings>"
        ));
        assert!(!settings_declares_active_proxy("<settings></settings>"));
        // Whitespace/newlines around the flag must not defeat the match.
        assert!(!settings_declares_active_proxy(
            "<settings><proxies><proxy>\n  <active>false</active>\n</proxy></proxies></settings>"
        ));
    }

    #[test]
    fn reads_java_home_from_jvm_settings() {
        let settings = "Property settings:\n    file.encoding = UTF-8\n    java.home = \
                        /Library/Java/JavaVirtualMachines/amazon-corretto-21.jdk/Contents/Home\n    \
                        java.version = 21.0.11\n\nopenjdk version \"21.0.11\" 2026-04-21 LTS\n";
        assert_eq!(
            java_home_from_settings(settings),
            Some(PathBuf::from(
                "/Library/Java/JavaVirtualMachines/amazon-corretto-21.jdk/Contents/Home"
            ))
        );
        assert_eq!(
            java_home_from_settings("    java.home = C:\\Program Files\\Java\\jdk-21\r\n"),
            Some(PathBuf::from("C:\\Program Files\\Java\\jdk-21"))
        );
    }

    #[test]
    fn missing_java_home_setting_is_none() {
        assert_eq!(java_home_from_settings(""), None);
        assert_eq!(
            java_home_from_settings("    java.home.extra = /x\n    java.version = 21\n"),
            None
        );
    }

    #[test]
    fn detects_a_user_supplied_settings_argument() {
        let s = |a: &[&str]| {
            args_override_settings(&a.iter().map(|x| x.to_string()).collect::<Vec<_>>())
        };
        assert!(s(&["install", "-s", "my.xml"]));
        assert!(s(&["install", "--settings", "my.xml"]));
        assert!(s(&["-gs", "g.xml", "install"]));
        assert!(s(&["--global-settings=g.xml"]));
        assert!(s(&["-s=my.xml"]));
        assert!(s(&["-smy.xml"]));
        assert!(!s(&["install", "-DskipTests"]));
        assert!(!s(&["dependency:resolve"]));
    }

    #[test]
    fn proxy_address_is_split_into_host_and_port() {
        assert_eq!(split_host_port("127.0.0.1:8080"), ("127.0.0.1", "8080"));
        assert_eq!(
            split_host_port("http://127.0.0.1:8080"),
            ("127.0.0.1", "8080")
        );
        assert_eq!(split_host_port("proxy.local"), ("proxy.local", "80"));
    }

    #[test]
    fn recognizes_a_jar_download() {
        assert_eq!(
            recognize("/org/apache/commons/commons-lang3/3.14.0/commons-lang3-3.14.0.jar")
                .as_deref(),
            Some("pkg:maven/org.apache.commons/commons-lang3@3.14.0")
        );
    }

    #[test]
    fn recognizes_a_hyphenated_artifact_id() {
        assert_eq!(
            recognize("/org/apache/xmlgraphics/batik-anim/1.9.1/batik-anim-1.9.1.jar").as_deref(),
            Some("pkg:maven/org.apache.xmlgraphics/batik-anim@1.9.1")
        );
    }

    #[test]
    fn classifier_and_pom_resolve_to_the_same_base_identity() {
        assert_eq!(
            recognize("/org/apache/xmlgraphics/batik-anim/1.9.1/batik-anim-1.9.1-sources.jar")
                .as_deref(),
            Some("pkg:maven/org.apache.xmlgraphics/batik-anim@1.9.1")
        );
        assert_eq!(
            recognize("/org/apache/xmlgraphics/batik-anim/1.9.1/batik-anim-1.9.1.pom").as_deref(),
            Some("pkg:maven/org.apache.xmlgraphics/batik-anim@1.9.1")
        );
    }

    #[test]
    fn preserves_case_without_normalizing() {
        assert_eq!(
            recognize("/com/ExampleCorp/MyLib/2.0/MyLib-2.0.jar").as_deref(),
            Some("pkg:maven/com.ExampleCorp/MyLib@2.0")
        );
    }

    #[test]
    fn recognizes_a_snapshot_version() {
        assert_eq!(
            recognize("/com/example/widget/1.0-SNAPSHOT/widget-1.0-SNAPSHOT.jar").as_deref(),
            Some("pkg:maven/com.example/widget@1.0-SNAPSHOT")
        );
    }

    #[test]
    fn recognizes_a_timestamped_snapshot_as_its_logical_version() {
        // A resolved snapshot's filename carries a `<timestamp>-<build>` token in
        // place of SNAPSHOT, while the directory keeps `-SNAPSHOT`. Identity is the
        // logical `-SNAPSHOT` version from the directory.
        assert_eq!(
            recognize("/com/example/widget/1.0-SNAPSHOT/widget-1.0-20231001.123456-1.jar")
                .as_deref(),
            Some("pkg:maven/com.example/widget@1.0-SNAPSHOT")
        );
    }

    #[test]
    fn recognizes_through_a_query_string() {
        assert_eq!(
            recognize("/org/apache/commons/commons-lang3/3.14.0/commons-lang3-3.14.0.jar?x=1/2")
                .as_deref(),
            Some("pkg:maven/org.apache.commons/commons-lang3@3.14.0")
        );
    }

    #[test]
    fn ignores_checksums_signatures_and_metadata() {
        let base = "/org/apache/commons/commons-lang3/3.14.0/commons-lang3-3.14.0.jar";
        for suffix in [".sha1", ".md5", ".sha256", ".sha512", ".asc"] {
            assert!(
                recognize(&format!("{base}{suffix}")).is_none(),
                "{suffix} must not be verdicted"
            );
        }
        assert!(recognize("/org/apache/commons/commons-lang3/maven-metadata.xml").is_none());
        assert!(recognize("/org/apache/commons/commons-lang3/3.14.0/maven-metadata.xml").is_none());
    }

    #[test]
    fn ignores_unrecognized_shapes() {
        assert!(recognize("/commons-lang3/3.14.0/commons-lang3-3.14.0.jar").is_none());
        assert!(recognize("/org/apache/commons/commons-lang3/3.14.0/unrelated-1.0.jar").is_none());
        assert!(
            recognize("/org/apache/commons/commons-lang3/3.14.0/commons-lang3-3.14.01.jar")
                .is_none()
        );
    }

    // The canonical example pURLs from the maven type definition.
    // https://github.com/package-url/purl-spec/blob/main/docs/types/definitions/maven-definition.md
    #[test]
    fn matches_maven_spec_examples() {
        assert_eq!(
            recognize("/org/apache/xmlgraphics/batik-anim/1.9.1/batik-anim-1.9.1.jar").as_deref(),
            Some("pkg:maven/org.apache.xmlgraphics/batik-anim@1.9.1")
        );
        // `jacob-projec` (no trailing `t`) is the spec's own spelling, verbatim.
        assert_eq!(
            recognize("/net/sf/jacob-projec/jacob/1.14.3/jacob-1.14.3.jar").as_deref(),
            Some("pkg:maven/net.sf.jacob-projec/jacob@1.14.3")
        );
        assert_eq!(
            recognize("/groovy/groovy/1.0/groovy-1.0.jar").as_deref(),
            Some("pkg:maven/groovy/groovy@1.0")
        );
        let qualified =
            Purl::from_raw("pkg:maven/org.apache.xmlgraphics/batik-anim@1.9.1?type=pom");
        assert_eq!(qualified.package_type(), Some("maven"));
    }

    #[test]
    fn strips_the_central_context_path_from_the_group_id() {
        // The exact proxied path observed from a live `mvn` resolve: the leading
        // `/maven2` context segment must not become part of the groupId.
        assert_eq!(
            Maven
                .recognize_artifact(
                    "/maven2/org/apache/commons/commons-lang3/3.14.0/commons-lang3-3.14.0.jar"
                )
                .unwrap()
                .as_str(),
            "pkg:maven/org.apache.commons/commons-lang3@3.14.0"
        );
    }

    #[test]
    fn declines_non_central_repository_paths() {
        // A different repository's context path (e.g. a snapshot repo) cannot be
        // mapped to a correct coordinate from the path alone, so it is relayed
        // unverified rather than yielding a wrong groupId.
        assert!(
            Maven
                .recognize_artifact("/snapshots/org/junit/junit-bom/5.10.0/junit-bom-5.10.0.jar")
                .is_none()
        );
        assert!(
            Maven
                .recognize_artifact(
                    "/org/apache/commons/commons-lang3/3.14.0/commons-lang3-3.14.0.jar"
                )
                .is_none()
        );
    }
}
