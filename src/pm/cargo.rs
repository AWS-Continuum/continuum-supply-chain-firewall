// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Cargo-specific cscf adapter.

use crate::cli::PkgRequest;
use crate::pm::{
    EnvVar, InterceptionKind, InterceptionMode, LaunchWorkspace, PackageManager, PreparationError,
    PreparedLaunch, env_var, git_tls_environment, path_to_env_value, proxy_url,
    standard_proxy_environment, tool_output,
};
use crate::purl::Purl;

/// The adapter for the Cargo package manager.
#[derive(Debug)]
pub(super) struct Cargo;

impl PackageManager for Cargo {
    fn id(&self) -> &'static str {
        "cargo"
    }

    fn matches(&self, executable: &str) -> bool {
        executable == "cargo"
    }

    fn preferred_interception(&self) -> InterceptionKind {
        InterceptionKind::TlsProxy
    }

    fn supported_interceptions(&self) -> &'static [InterceptionKind] {
        // Cargo honors HTTPS_PROXY and takes a child-scoped CA bundle, so TLS
        // interception works. A Cargo registry facade (sparse-index source
        // replacement) is a separate, unbuilt effort, so registry mode is not
        // offered here; forcing it is rejected before startup.
        &[InterceptionKind::TlsProxy]
    }

    fn prepare_launch(
        &self,
        request: &PkgRequest,
        interception: Option<&InterceptionMode>,
        _workspace: &mut LaunchWorkspace,
    ) -> Result<PreparedLaunch, PreparationError> {
        let mut launch = PreparedLaunch::from_request(request);
        match interception {
            None => Ok(launch),
            Some(InterceptionMode::TlsProxy {
                proxy_address,
                ca_certificate_path,
            }) => {
                let git_config_count = std::env::var("GIT_CONFIG_COUNT").ok();
                launch.environment = tls_environment(
                    proxy_address,
                    ca_certificate_path,
                    git_config_count.as_deref(),
                );
                Ok(launch)
            }
            Some(InterceptionMode::RegistryProxy { .. }) => {
                Err(PreparationError::UnsupportedInterception(
                    "cargo does not support registry-proxy interception".to_string(),
                ))
            }
        }
    }

    fn recognize_artifact(&self, request_path: &str) -> Option<Purl> {
        let (name, version) = crate_download(request_path)?;
        Some(Purl::from_raw(format!("pkg:cargo/{name}@{version}")))
    }

    fn configured_proxy(&self, _request: &PkgRequest) -> Option<String> {
        if std::env::var_os("CARGO_HTTP_PROXY").is_some_and(|value| !value.is_empty()) {
            return Some("CARGO_HTTP_PROXY".to_string());
        }
        let cargo_home = std::env::var_os("CARGO_HOME")
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::home_dir().map(|home| home.join(".cargo")));
        let working_directory = std::env::current_dir().ok();
        let config_directories = working_directory
            .iter()
            .flat_map(|directory| directory.ancestors().map(|dir| dir.join(".cargo")))
            .chain(cargo_home);
        for directory in config_directories {
            for name in ["config", "config.toml"] {
                let file = directory.join(name);
                if std::fs::read_to_string(&file).is_ok_and(|config| sets_http_proxy(&config)) {
                    return Some(format!("http.proxy in {}", file.display()));
                }
            }
        }
        tool_output("git", &["config", "--global", "--get", "http.proxy"])
            .filter(|proxy| !proxy.trim().is_empty())
            .map(|_| "http.proxy in git's global configuration, which Cargo reads".to_string())
    }
}

/// Whether a Cargo configuration file sets a non-empty `http.proxy`.
///
/// A line check stands in for a TOML parse. It reads only the key at the start
/// of a line, in the table the line is under, so a `proxy` in a value or in
/// another table such as `[env]` doesn't count.
fn sets_http_proxy(config: &str) -> bool {
    let mut table = String::new();
    config.lines().any(|line| {
        let line = line.split('#').next().unwrap_or_default().trim();
        if let Some(header) = line.strip_prefix('[') {
            table = toml_key(header.trim_end_matches(']'));
            return false;
        }
        let Some((key, value)) = line.split_once('=') else {
            return false;
        };
        match (table.as_str(), toml_key(key).as_str()) {
            ("http", "proxy") | ("", "http.proxy") => is_set(value),
            ("", "http") => value
                .trim()
                .trim_start_matches('{')
                .trim_end_matches('}')
                .split(',')
                .filter_map(|entry| entry.split_once('='))
                .any(|(key, value)| toml_key(key) == "proxy" && is_set(value)),
            _ => false,
        }
    })
}

/// A TOML key with each dotted part's whitespace and quotes removed.
fn toml_key(key: &str) -> String {
    key.split('.')
        .map(|part| part.trim().trim_matches(['"', '\'']))
        .collect::<Vec<_>>()
        .join(".")
}

fn is_set(value: &str) -> bool {
    !matches!(value.trim(), "" | "\"\"" | "''")
}

/// Build Cargo's child-only configuration: route it through the interceptor and
/// trust only the cscf CA, in Cargo and in the git it runs for git dependencies.
fn tls_environment(
    proxy_address: &str,
    ca_certificate_path: &std::path::Path,
    inherited_git_config_count: Option<&str>,
) -> Vec<EnvVar> {
    const CARGO_PROXY_ENV: &str = "CARGO_HTTP_PROXY";
    const CAINFO_ENV: &str = "CARGO_HTTP_CAINFO";
    const PROXY_CAINFO_ENV: &str = "CARGO_HTTP_PROXY_CAINFO";
    const CHECK_REVOKE_ENV: &str = "CARGO_HTTP_CHECK_REVOKE";

    let proxy_url = proxy_url(proxy_address);
    let mut environment = standard_proxy_environment(proxy_address);
    environment.push(env_var(CARGO_PROXY_ENV, proxy_url));
    let ca_value = path_to_env_value(ca_certificate_path);
    environment.push(env_var(CAINFO_ENV, ca_value.clone()));
    environment.push(env_var(PROXY_CAINFO_ENV, ca_value));
    // Windows Cargo checks revocation through Schannel, which rejects the
    // interceptor's certificates because they name no CRL or OCSP endpoint.
    // The check would only ever see those certificates, never the registry's.
    environment.push(env_var(CHECK_REVOKE_ENV, "false"));
    // With `net.git-fetch-with-cli`, Cargo clones git dependencies with the
    // git CLI, which reads none of Cargo's CA settings.
    environment.extend(git_tls_environment(
        ca_certificate_path,
        inherited_git_config_count,
    ));
    environment
}

/// Extract the crate name and exact version from a crates.io download request.
///
/// Cargo downloads a resolved crate from one of two `dl` routes, both ending in
/// `<crate>/<version>/download`:
///
/// - `/crates/<crate>/<version>/download` — the sparse index default (served by
///   `static.crates.io`) used by Cargo 1.70+.
/// - `/api/v1/crates/<crate>/<version>/download` — the legacy git-index route.
///
/// Both are matched. Recognition is still restricted to these exact shapes so an
/// unrelated HTTPS request that merely ends in `name/version/download` is not
/// misread as a crate. The Cargo adapter is only selected when wrapping `cargo`,
/// so both routes are crates.io downloads in practice; gating on the request
/// authority (to safely support custom-registry `dl` templates) needs the engine
/// to pass the host to recognition and is deferred.
fn crate_download(request_path: &str) -> Option<(&str, &str)> {
    const SPARSE_DOWNLOAD_PREFIX: &str = "/crates/";
    const LEGACY_DOWNLOAD_PREFIX: &str = "/api/v1/crates/";

    let path = request_path
        .split(['#', '?'])
        .next()
        .unwrap_or(request_path);
    let route = path
        .strip_prefix(LEGACY_DOWNLOAD_PREFIX)
        .or_else(|| path.strip_prefix(SPARSE_DOWNLOAD_PREFIX))?;
    let route = route.strip_suffix("/download")?;
    let mut segments = route.split('/');
    let name = segments.next()?;
    let version = segments.next()?;
    if name.is_empty() || version.is_empty() || segments.next().is_some() {
        return None;
    }
    Some((name, version))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn tls_proxy() -> InterceptionMode {
        InterceptionMode::TlsProxy {
            proxy_address: "127.0.0.1:8080".to_string(),
            ca_certificate_path: PathBuf::from("/tmp/cscf-ca.crt"),
        }
    }

    fn value_of<'a>(environment: &'a [EnvVar], name: &str) -> Option<&'a str> {
        environment
            .iter()
            .find(|(variable, _)| variable == name)
            .map(|(_, value)| value.as_str())
    }

    /// Spellings from <https://doc.rust-lang.org/cargo/reference/config.html>.
    #[test]
    fn each_toml_spelling_of_http_proxy_is_found() {
        for config in [
            "[http]\nproxy = \"host:port\"\n",
            "[http]\n  proxy=\"http://user:pw@corp.example:3128\" # corporate\n",
            "http.proxy = \"host:port\"\n",
            "http = { proxy = \"host:port\", timeout = 30 }\n",
            "[http]\n\"proxy\" = \"host:port\"\n",
        ] {
            assert!(sets_http_proxy(config), "{config}");
        }
    }

    #[test]
    fn other_keys_comments_and_an_empty_proxy_are_not_a_proxy() {
        for config in [
            "[http]\nproxy-cainfo = \"/etc/ca.pem\"\n",
            "# [http]\n# proxy = \"host:port\"\n",
            "[http]\nproxy = \"\"\n",
            "[env]\nhttps_proxy = \"host:port\"\n",
            "[env]\nproxy = \"host:port\"\n",
            "[env]\nFOO = \"proxy = bar\"\n",
            "[target.x86_64-unknown-linux-gnu]\nhttp.proxy = \"host:port\"\n",
            "[registry]\ndefault = \"crates-io\"\n",
        ] {
            assert!(!sets_http_proxy(config), "{config}");
        }
    }

    #[test]
    fn only_matches_cargo() {
        assert!(Cargo.matches("cargo"));
        assert!(!Cargo.matches("cargofmt"));
        assert!(!Cargo.matches("cross"));
    }

    #[test]
    fn prefers_and_supports_only_tls() {
        assert_eq!(Cargo.preferred_interception(), InterceptionKind::TlsProxy);
        assert_eq!(
            Cargo.supported_interceptions(),
            &[InterceptionKind::TlsProxy]
        );
        assert!(
            !Cargo
                .supported_interceptions()
                .contains(&InterceptionKind::RegistryProxy)
        );
    }

    #[test]
    fn tls_proxy_sets_proxy_ca_and_revocation_variables() {
        let launch = Cargo
            .prepare_launch(
                &PkgRequest {
                    tool: "cargo".to_string(),
                    args: vec!["add".to_string(), "serde".to_string()],
                    log_level: crate::logging::LogLevel::default(),
                    forced_interception: None,
                },
                Some(&tls_proxy()),
                &mut LaunchWorkspace::new().unwrap(),
            )
            .unwrap();
        assert_eq!(
            value_of(&launch.environment, "HTTPS_PROXY"),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(
            value_of(&launch.environment, "CARGO_HTTP_PROXY"),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(value_of(&launch.environment, "NO_PROXY"), Some(""));
        assert_eq!(value_of(&launch.environment, "no_proxy"), Some(""));
        assert_eq!(
            value_of(&launch.environment, "CARGO_HTTP_CAINFO"),
            Some("/tmp/cscf-ca.crt")
        );
        assert_eq!(
            value_of(&launch.environment, "CARGO_HTTP_PROXY_CAINFO"),
            Some("/tmp/cscf-ca.crt")
        );
        assert_eq!(
            value_of(&launch.environment, "CARGO_HTTP_CHECK_REVOKE"),
            Some("false")
        );
    }

    #[test]
    fn tls_proxy_makes_the_git_cli_trust_the_ca() {
        let environment = tls_environment("127.0.0.1:8080", Path::new("/tmp/cscf-ca.crt"), None);
        assert_eq!(
            value_of(&environment, "GIT_SSL_CAINFO"),
            Some("/tmp/cscf-ca.crt")
        );
        assert_eq!(
            value_of(&environment, "GIT_CONFIG_KEY_0"),
            Some("http.schannelUseSSLCAInfo")
        );
        assert_eq!(value_of(&environment, "GIT_CONFIG_VALUE_0"), Some("true"));
        assert_eq!(value_of(&environment, "GIT_CONFIG_COUNT"), Some("1"));
    }

    #[test]
    fn git_config_entry_follows_an_inherited_git_config_count() {
        let environment =
            tls_environment("127.0.0.1:8080", Path::new("/tmp/cscf-ca.crt"), Some("2"));
        assert_eq!(
            value_of(&environment, "GIT_CONFIG_KEY_2"),
            Some("http.schannelUseSSLCAInfo")
        );
        assert_eq!(value_of(&environment, "GIT_CONFIG_COUNT"), Some("3"));
        assert_eq!(value_of(&environment, "GIT_CONFIG_KEY_0"), None);
    }

    #[test]
    fn matches_cargo_spec_examples() {
        // The canonical example pURLs from the cargo type definition. cargo names
        // are case-sensitive with no normalization (no namespace, no qualifiers),
        // so the crate segment maps verbatim into `pkg:cargo/<name>@<version>`.
        // https://github.com/package-url/purl-spec/blob/main/docs/types/definitions/cargo-definition.md
        for (name, version) in [
            ("rand", "0.7.2"),
            ("clap", "2.33.0"),
            ("structopt", "0.3.11"),
        ] {
            let expected = format!("pkg:cargo/{name}@{version}");
            assert_eq!(
                Cargo
                    .recognize_artifact(&format!("/crates/{name}/{version}/download"))
                    .unwrap()
                    .as_str(),
                expected
            );
            assert_eq!(
                Cargo
                    .recognize_artifact(&format!("/api/v1/crates/{name}/{version}/download"))
                    .unwrap()
                    .as_str(),
                expected
            );
        }
    }

    #[test]
    fn recognizes_a_legacy_crate_download_as_a_purl() {
        assert_eq!(
            Cargo
                .recognize_artifact("/api/v1/crates/serde/1.0.197/download")
                .unwrap()
                .as_str(),
            "pkg:cargo/serde@1.0.197"
        );
    }

    #[test]
    fn recognizes_a_sparse_index_crate_download_as_a_purl() {
        // Cargo 1.70+ downloads from static.crates.io at /crates/<c>/<v>/download.
        // This is the route observed in practice; missing it means crates install
        // unverified.
        assert_eq!(
            Cargo
                .recognize_artifact("/crates/libc/0.2.189/download")
                .unwrap()
                .as_str(),
            "pkg:cargo/libc@0.2.189"
        );
    }

    #[test]
    fn preserves_hyphenated_crate_names() {
        assert_eq!(
            Cargo
                .recognize_artifact("/api/v1/crates/tokio-util/0.7.10/download?foo=bar")
                .unwrap()
                .as_str(),
            "pkg:cargo/tokio-util@0.7.10"
        );
    }

    #[test]
    fn ignores_non_download_and_unrecognized_download_routes() {
        assert!(Cargo.recognize_artifact("/api/v1/crates/serde").is_none());
        assert!(Cargo.recognize_artifact("/config.json").is_none());
        assert!(Cargo.recognize_artifact("//download").is_none());
        assert!(
            Cargo
                .recognize_artifact("/other-api/widget/1.2.3/download")
                .is_none()
        );
        assert!(
            Cargo
                .recognize_artifact("/api/v1/crates/serde/1.0.197/extra/download")
                .is_none()
        );
    }

    #[test]
    fn registry_mode_is_rejected_defensively() {
        let error = Cargo
            .prepare_launch(
                &PkgRequest {
                    tool: "cargo".to_string(),
                    args: vec!["fetch".to_string()],
                    log_level: crate::logging::LogLevel::default(),
                    forced_interception: None,
                },
                Some(&InterceptionMode::RegistryProxy {
                    registry_url: "https://registry.example/".to_string(),
                    ca_certificate_path: None,
                }),
                &mut LaunchWorkspace::new().unwrap(),
            )
            .expect_err("Cargo must reject registry mode directly as well as through the session");
        assert!(
            error
                .to_string()
                .contains("cargo does not support registry-proxy")
        );
    }
}
