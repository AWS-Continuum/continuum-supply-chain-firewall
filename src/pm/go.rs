// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Go (`go`) adapter: inspects module downloads through a GOPROXY facade.

use crate::cli::PkgRequest;
use crate::pm::{
    EnvVar, InterceptionKind, InterceptionMode, LaunchWorkspace, PackageManager, PreparationError,
    PreparedLaunch, env_var,
};
use crate::purl::Purl;

/// The adapter for the Go module toolchain.
#[derive(Debug)]
pub(super) struct Go;

impl PackageManager for Go {
    fn id(&self) -> &'static str {
        "go"
    }

    fn matches(&self, executable: &str) -> bool {
        executable == "go"
    }

    fn preferred_interception(&self) -> InterceptionKind {
        InterceptionKind::RegistryProxy
    }

    fn supported_interceptions(&self) -> &'static [InterceptionKind] {
        &[InterceptionKind::RegistryProxy]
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
            Some(InterceptionMode::RegistryProxy { registry_url, .. }) => {
                launch.environment = registry_environment(registry_url);
                Ok(launch)
            }
            Some(InterceptionMode::TlsProxy { .. }) => {
                Err(PreparationError::UnsupportedInterception(
                    "go does not support tls-proxy interception".to_string(),
                ))
            }
        }
    }

    fn recognize_artifact(&self, request_path: &str) -> Option<Purl> {
        let (module, version) = module_download(request_path)?;
        Some(Purl::from_raw(format!("pkg:golang/{module}@{version}")))
    }
}

/// HTTP status the facade returns to block a module. The GOPROXY protocol reads
/// 410 Gone (like 404) as "not available"; with no fallback configured that fails
/// resolution — the intended block.
pub(crate) const FACADE_BLOCK_STATUS: u16 = 410;

/// The public Go module proxy the facade forwards module requests to.
///
/// Hardcoded to the public proxy: this first cut inspects public dependencies
/// only.
const MODULE_PROXY_UPSTREAM: &str = "https://proxy.golang.org";

/// Map a facade request path to its real upstream URL.
pub(crate) fn upstream_url(request_path: &str) -> String {
    let trimmed = request_path.strip_prefix('/').unwrap_or(request_path);
    if let Some(rest) = trimmed.strip_prefix("sumdb/")
        && let Some((host, tail)) = rest.split_once('/')
    {
        return format!("https://{host}/{tail}");
    }
    format!("{MODULE_PROXY_UPSTREAM}/{trimmed}")
}

/// Build Go's child-only configuration pointing it at the facade.
fn registry_environment(registry_url: &str) -> Vec<EnvVar> {
    vec![
        // Single entry, no `direct`/`off` fallback: a 404/410 fails resolution
        // rather than falling through to an uninspected source.
        env_var("GOPROXY", registry_url),
        // Both cleared so an inherited value cannot route matching modules direct.
        env_var("GONOPROXY", ""),
        env_var("GOPRIVATE", ""),
    ]
}

/// Extract the module path and version from a Go module-proxy download request.
///
/// The proxy serves the resolved source archive at `/<module>/@v/<version>.zip`.
/// See <https://go.dev/ref/mod#goproxy-protocol> and
/// <https://github.com/package-url/purl-spec/blob/main/docs/types/definitions/golang-definition.md>.
fn module_download(request_path: &str) -> Option<(String, String)> {
    let path = request_path
        .split(['#', '?'])
        .next()
        .unwrap_or(request_path);
    let path = path.strip_prefix('/').unwrap_or(path);

    let (module_encoded, after) = path.split_once("/@v/")?;
    let version_encoded = after.strip_suffix(".zip")?;
    if module_encoded.is_empty() || version_encoded.is_empty() {
        return None;
    }
    let module = decode_case(module_encoded).to_ascii_lowercase();
    let version = decode_case(version_encoded);
    Some((module, version))
}

/// Decode Go module-proxy case-encoding: `!x` represents uppercase `X`.
fn decode_case(encoded: &str) -> String {
    let mut decoded = String::with_capacity(encoded.len());
    let mut characters = encoded.chars();
    while let Some(character) = characters.next() {
        if character == '!' {
            if let Some(escaped) = characters.next() {
                decoded.push(escaped.to_ascii_uppercase());
            }
        } else {
            decoded.push(character);
        }
    }
    decoded
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value_of<'a>(environment: &'a [EnvVar], name: &str) -> Option<&'a str> {
        environment
            .iter()
            .find(|(variable, _)| variable == name)
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn only_matches_go() {
        assert!(Go.matches("go"));
        assert!(!Go.matches("gofmt"));
        assert!(!Go.matches("godoc"));
    }

    #[test]
    fn prefers_and_supports_only_registry() {
        assert_eq!(Go.preferred_interception(), InterceptionKind::RegistryProxy);
        assert_eq!(
            Go.supported_interceptions(),
            &[InterceptionKind::RegistryProxy]
        );
        assert!(
            !Go.supported_interceptions()
                .contains(&InterceptionKind::TlsProxy)
        );
    }

    #[test]
    fn registry_mode_points_go_at_the_facade_with_no_bypass() {
        let environment = registry_environment("http://127.0.0.1:8080");
        assert_eq!(
            value_of(&environment, "GOPROXY"),
            Some("http://127.0.0.1:8080")
        );
        assert!(!environment.iter().any(|(_, v)| v.contains("direct")));
        assert_eq!(value_of(&environment, "GONOPROXY"), Some(""));
        assert_eq!(value_of(&environment, "GOPRIVATE"), Some(""));
    }

    #[test]
    fn tls_mode_is_rejected_defensively() {
        let error = Go
            .prepare_launch(
                &PkgRequest {
                    tool: "go".to_string(),
                    args: vec!["get".to_string(), "example.com/foo".to_string()],
                    log_level: crate::logging::LogLevel::default(),
                    forced_interception: None,
                },
                Some(&InterceptionMode::TlsProxy {
                    proxy_address: "127.0.0.1:8080".to_string(),
                    ca_certificate_path: std::path::PathBuf::from("/tmp/ca.crt"),
                }),
                &mut LaunchWorkspace::new().unwrap(),
            )
            .expect_err("go must reject tls mode directly as well as through the session");
        assert!(error.to_string().contains("go does not support tls-proxy"));
    }

    #[test]
    fn recognizes_zip_downloads_as_purls() {
        // Plain path (the `v` prefix is kept, as the proxy serves it), a module
        // on its own domain, and a commit-based pseudo-version (lowercase hex +
        // timestamp emitted verbatim). A trailing query is stripped before parsing.
        for (request, expected) in [
            (
                "/github.com/gorilla/mux/@v/v1.8.0.zip",
                "pkg:golang/github.com/gorilla/mux@v1.8.0",
            ),
            (
                "/go.example.com/canary/@v/v1.0.0.zip",
                "pkg:golang/go.example.com/canary@v1.0.0",
            ),
            (
                "/golang.org/x/net/@v/v0.0.0-20210405180319-a5a99cb37ef4.zip?token=a/b",
                "pkg:golang/golang.org/x/net@v0.0.0-20210405180319-a5a99cb37ef4",
            ),
        ] {
            assert_eq!(
                Go.recognize_artifact(request).unwrap().as_str(),
                expected,
                "{request}"
            );
        }
    }

    #[test]
    fn lowercases_a_case_encoded_module_path() {
        // `github.com/Azure/azure-sdk-for-go` is served case-encoded as
        // `github.com/!azure/azure-sdk-for-go`. Decoding recovers `Azure`, which
        // the golang pURL spec then lowercases. The module path is the identity,
        // so this normalization is required for a stable verdict-lookup key.
        assert_eq!(
            Go.recognize_artifact(
                "/github.com/!azure/azure-sdk-for-go/@v/v68.0.0+incompatible.zip"
            )
            .unwrap()
            .as_str(),
            "pkg:golang/github.com/azure/azure-sdk-for-go@v68.0.0+incompatible"
        );
    }

    #[test]
    fn decodes_but_does_not_lowercase_the_version() {
        // A prerelease version can carry uppercase (`v1.0.0-RC1`), served
        // case-encoded as `v1.0.0-!r!c1`. The spec lowercases only namespace and
        // name, not the version, so the version is decoded and emitted with its
        // case intact while the module path is still lowercased.
        assert_eq!(
            Go.recognize_artifact("/github.com/!foo/bar/@v/v1.0.0-!r!c1.zip")
                .unwrap()
                .as_str(),
            "pkg:golang/github.com/foo/bar@v1.0.0-RC1"
        );
    }

    #[test]
    fn ignores_metadata_and_unrecognized_shapes() {
        // Version list and the `.info`/`.mod` metadata are not the source archive.
        assert!(
            Go.recognize_artifact("/github.com/gorilla/mux/@v/list")
                .is_none()
        );
        assert!(
            Go.recognize_artifact("/github.com/gorilla/mux/@v/v1.8.0.info")
                .is_none()
        );
        assert!(
            Go.recognize_artifact("/github.com/gorilla/mux/@v/v1.8.0.mod")
                .is_none()
        );
        assert!(
            Go.recognize_artifact("/github.com/gorilla/mux/@latest")
                .is_none()
        );
        assert!(
            Go.recognize_artifact("/github.com/gorilla/mux.zip")
                .is_none()
        );
        assert!(Go.recognize_artifact("/@v/v1.0.0.zip").is_none());
        assert!(
            Go.recognize_artifact("/github.com/gorilla/mux/@v/.zip")
                .is_none()
        );
    }

    #[test]
    fn module_paths_forward_to_the_module_proxy() {
        assert_eq!(
            upstream_url("/github.com/gorilla/mux/@v/v1.8.0.zip"),
            "https://proxy.golang.org/github.com/gorilla/mux/@v/v1.8.0.zip"
        );
        assert_eq!(
            upstream_url("/github.com/gorilla/mux/@v/list"),
            "https://proxy.golang.org/github.com/gorilla/mux/@v/list"
        );
    }

    #[test]
    fn sumdb_paths_forward_to_their_host() {
        assert_eq!(
            upstream_url("/sumdb/sum.golang.org/supported"),
            "https://sum.golang.org/supported"
        );
        assert_eq!(
            upstream_url("/sumdb/sum.golang.org/lookup/github.com/gorilla/mux@v1.8.0"),
            "https://sum.golang.org/lookup/github.com/gorilla/mux@v1.8.0"
        );
    }

    #[test]
    fn a_bare_sumdb_prefix_is_treated_as_a_module_path() {
        // Without a `<host>/<rest>` split it is not a sumdb lookup; relay it as a
        // module path rather than mis-forwarding to an empty host.
        assert_eq!(
            upstream_url("/sumdb/incomplete"),
            "https://proxy.golang.org/sumdb/incomplete"
        );
    }

    #[test]
    fn block_status_is_410_so_goproxy_reads_it_as_unavailable() {
        assert_eq!(FACADE_BLOCK_STATUS, 410);
    }
}
