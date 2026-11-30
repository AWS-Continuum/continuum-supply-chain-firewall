// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! npm-specific cscf adapter.

use crate::cli::PkgRequest;
use crate::pm::{
    EnvVar, InterceptionKind, InterceptionMode, LaunchWorkspace, PackageManager, PreparationError,
    PreparedLaunch, env_var, git_tls_environment, normalized_request_path, path_to_env_value,
    proxy_url, standard_proxy_environment, tool_output,
};
use crate::purl::Purl;

/// The adapter for the npm package manager.
#[derive(Debug)]
pub(super) struct Npm;

impl PackageManager for Npm {
    fn id(&self) -> &'static str {
        "npm"
    }

    fn matches(&self, executable: &str) -> bool {
        matches!(executable, "npm" | "npx")
    }

    fn preferred_interception(&self) -> InterceptionKind {
        InterceptionKind::TlsProxy
    }

    fn supported_interceptions(&self) -> &'static [InterceptionKind] {
        // npm can be pointed at a TLS proxy (HTTPS_PROXY + CA) or a
        // registry facade (npm_config_registry); `environment_for` configures
        // either. Whether a registry *backend* exists is the session's concern.
        &[InterceptionKind::TlsProxy, InterceptionKind::RegistryProxy]
    }

    fn prepare_launch(
        &self,
        request: &PkgRequest,
        interception: Option<&InterceptionMode>,
        _workspace: &mut LaunchWorkspace,
    ) -> Result<PreparedLaunch, PreparationError> {
        let mut launch = PreparedLaunch::from_request(request);
        if let Some(interception) = interception {
            let git_config_count = std::env::var("GIT_CONFIG_COUNT").ok();
            launch.environment = environment_for(interception, git_config_count.as_deref());
        }
        Ok(launch)
    }

    fn recognize_artifact(&self, request_path: &str) -> Option<Purl> {
        let request_path = normalized_request_path(request_path);
        // A registry may serve from any base path, but an npm name is `name` or
        // `@scope/name`, so only the last one or two segments before `/-/` name
        // the package: https://github.com/npm/validate-npm-package-name
        let (head, file) = request_path.rsplit_once("/-/")?;
        // The registry merges repeated slashes: `//name` is `name` and
        // `/@scope//name` is `@scope/name`.
        let mut segments = head.rsplit('/').filter(|segment| !segment.is_empty());
        let last = segments.next()?;
        let (scope, package) = match scope_name(last) {
            Some(scoped) => {
                let (scope, package) = scoped
                    .split_once("%2F")
                    .filter(|(_, package)| !package.contains("%2F"))?;
                (Some(scope), package)
            }
            None => (segments.next().and_then(scope_name), last),
        };
        let version = file
            .strip_suffix(".tgz")?
            .strip_prefix(package)?
            .strip_prefix('-')?;
        if package.is_empty() || version.is_empty() || scope == Some("") {
            return None;
        }

        let purl = match scope {
            Some(scope) => format!("pkg:npm/%40{scope}/{package}@{version}"),
            None => format!("pkg:npm/{package}@{version}"),
        };
        Some(Purl::from_raw(purl))
    }

    fn configured_proxy(&self, _request: &PkgRequest) -> Option<String> {
        // `npx config list` would fetch and run a registry package named `config`.
        proxy_in_config_list(&tool_output("npm", &["config", "list"])?)
    }
}

/// The scope an `@scope` segment names, with its `@` sent bare or as `%40`.
fn scope_name(segment: &str) -> Option<&str> {
    segment
        .strip_prefix('@')
        .or_else(|| segment.strip_prefix("%40"))
}

/// The proxy setting `npm config list` shows in effect, with the file or source that sets it.
///
/// The listing comments out a value that a higher-ranked source overrides.
fn proxy_in_config_list(listing: &str) -> Option<String> {
    let mut source = "";
    for line in listing.lines() {
        if let Some(header) = line.strip_prefix("; \"") {
            source = header
                .split_once("\" config from ")
                .map_or("", |(_, from)| from);
            continue;
        }
        let Some((key, value)) = line.split_once(" = ") else {
            continue;
        };
        if matches!(key, "https-proxy" | "proxy") && !matches!(value, "null" | "false" | "\"\"") {
            return Some(match source {
                "environment" => format!("{key} from an npm_config_ environment variable"),
                file => format!("{key} in {file}"),
            });
        }
    }
    None
}

/// Build npm's child-only configuration for an interception strategy.
fn environment_for(
    interception: &InterceptionMode,
    inherited_git_config_count: Option<&str>,
) -> Vec<EnvVar> {
    const EXTRA_CA_ENV: &str = "NODE_EXTRA_CA_CERTS";
    const CA_FILE_ENV: &str = "npm_config_cafile";
    const REGISTRY_ENV: &str = "npm_config_registry";

    match interception {
        InterceptionMode::TlsProxy {
            proxy_address,
            ca_certificate_path,
        } => {
            let mut environment = standard_proxy_environment(proxy_address);
            // npm ranks these above every npmrc, which would otherwise outrank HTTPS_PROXY.
            for name in ["npm_config_https_proxy", "npm_config_proxy"] {
                environment.push(env_var(name, proxy_url(proxy_address)));
            }
            let ca_certificate = path_to_env_value(ca_certificate_path);
            // A `cafile` or `ca` in an npmrc replaces Node's roots and NODE_EXTRA_CA_CERTS, so npm
            // would reject the proxy's certificates. npm ranks npm_config_cafile above every npmrc,
            // and its requests go through the proxy, whose certificates cscf's CA signs.
            environment.push(env_var(CA_FILE_ENV, ca_certificate.clone()));
            environment.push(env_var(EXTRA_CA_ENV, ca_certificate));
            // npm clones git dependencies with git, which reads none of npm's CA settings.
            environment.extend(git_tls_environment(
                ca_certificate_path,
                inherited_git_config_count,
            ));
            environment
        }
        InterceptionMode::RegistryProxy {
            registry_url,
            ca_certificate_path,
        } => {
            let mut environment = vec![env_var(REGISTRY_ENV, registry_url.clone())];
            if let Some(ca_path) = ca_certificate_path {
                environment.push(env_var(CA_FILE_ENV, path_to_env_value(ca_path)));
            }
            environment
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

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

    #[test]
    fn tls_proxy_makes_git_trust_the_ca() {
        let environment = environment_for(&tls_proxy(), None);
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
        let environment = environment_for(&tls_proxy(), Some("2"));
        assert_eq!(
            value_of(&environment, "GIT_CONFIG_KEY_2"),
            Some("http.schannelUseSSLCAInfo")
        );
        assert_eq!(value_of(&environment, "GIT_CONFIG_VALUE_2"), Some("true"));
        assert_eq!(value_of(&environment, "GIT_CONFIG_COUNT"), Some("3"));
        assert_eq!(value_of(&environment, "GIT_CONFIG_KEY_0"), None);
    }

    #[test]
    fn tls_proxy_sets_proxy_and_ca() {
        let environment = environment_for(&tls_proxy(), None);
        assert_eq!(
            value_of(&environment, "HTTPS_PROXY"),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(
            value_of(&environment, "NODE_EXTRA_CA_CERTS"),
            Some("/tmp/cscf-ca.crt")
        );
        // A cafile or ca in an npmrc would otherwise replace the extra CA.
        assert_eq!(
            value_of(&environment, "npm_config_cafile"),
            Some("/tmp/cscf-ca.crt")
        );
        assert_eq!(value_of(&environment, "npm_config_registry"), None);
        // The inherited NO_PROXY exclusion list must be cleared, or an ambient
        // `NO_PROXY=*` would route npm around the proxy and skip inspection.
        assert_eq!(value_of(&environment, "NO_PROXY"), Some(""));
        assert_eq!(value_of(&environment, "no_proxy"), Some(""));
        for name in ["npm_config_https_proxy", "npm_config_proxy"] {
            assert_eq!(
                value_of(&environment, name),
                Some("http://127.0.0.1:8080"),
                "{name}"
            );
        }
    }

    /// `npm config list` from npm 11.19.0 with `proxy` in the user npmrc and
    /// `npm_config_https_proxy` set.
    const LISTING_WITH_PROXIES: &str = r#"; "builtin" config from /opt/homebrew/lib/node_modules/npm/npmrc

prefix = "/opt/homebrew"

; "user" config from /home/dev/.npmrc

proxy = "http://user:***@corp.example:3128"

; "env" config from environment

https-proxy = "http://env.example:8080"

; node bin location = /opt/homebrew/bin/node
; npm version = 11.19.0
; Run `npm config ls -l` to show all defaults.
"#;

    #[test]
    fn a_proxy_in_effect_is_named_with_its_file() {
        assert_eq!(
            proxy_in_config_list(LISTING_WITH_PROXIES).as_deref(),
            Some("proxy in /home/dev/.npmrc")
        );
    }

    #[test]
    fn a_proxy_from_the_environment_names_the_variable_prefix() {
        let listing =
            "; \"env\" config from environment\n\nhttps-proxy = \"http://env.example:8080\"\n";
        assert_eq!(
            proxy_in_config_list(listing).as_deref(),
            Some("https-proxy from an npm_config_ environment variable")
        );
    }

    #[test]
    fn an_overridden_or_null_proxy_is_not_in_effect() {
        let listing = r#"; "user" config from /home/dev/.npmrc

; proxy = "http://user:***@corp.example:3128" ; overridden by project

; "project" config from /home/dev/project/.npmrc

proxy = null
"#;
        assert_eq!(proxy_in_config_list(listing), None);
    }

    #[test]
    fn registry_proxy_sets_registry_and_optional_ca() {
        let environment = environment_for(
            &InterceptionMode::RegistryProxy {
                registry_url: "https://127.0.0.1:8443/".to_string(),
                ca_certificate_path: Some(PathBuf::from("/tmp/facade-ca.crt")),
            },
            None,
        );
        assert_eq!(
            value_of(&environment, "npm_config_registry"),
            Some("https://127.0.0.1:8443/")
        );
        assert_eq!(
            value_of(&environment, "npm_config_cafile"),
            Some("/tmp/facade-ca.crt")
        );
    }

    #[test]
    fn matches_npm_and_npx() {
        assert!(Npm.matches("npm"));
        assert!(Npm.matches("npx"));
        assert!(!Npm.matches("npm-run"));
    }

    // npm no longer accepts a new name with a leading hyphen, but the registry
    // still serves older ones such as `-` and `-pem-misa`.
    #[test]
    fn recognizes_tarballs_of_names_with_a_leading_hyphen() {
        let purl = Npm
            .recognize_artifact("/-pem-misa/-/-pem-misa-1.3.3.tgz")
            .unwrap();
        assert_eq!(purl.as_str(), "pkg:npm/-pem-misa@1.3.3");
        let purl = Npm.recognize_artifact("/-/-/--0.0.1.tgz").unwrap();
        assert_eq!(purl.as_str(), "pkg:npm/-@0.0.1");
    }

    #[test]
    fn recognizes_scoped_tarballs_as_purls() {
        let purl = Npm
            .recognize_artifact("/@angular/core/-/core-17.0.0.tgz")
            .unwrap();
        assert_eq!(purl.as_str(), "pkg:npm/%40angular/core@17.0.0");
    }

    // All three canonical example pURLs from the npm type definition are
    // covered. Definition:
    // https://github.com/package-url/purl-spec/blob/main/docs/types/definitions/npm-definition.md

    #[test]
    fn matches_spec_example_unscoped() {
        let purl = Npm
            .recognize_artifact("/foobar/-/foobar-12.3.1.tgz")
            .unwrap();
        assert_eq!(purl.as_str(), "pkg:npm/foobar@12.3.1");
    }

    #[test]
    fn matches_spec_example_scoped() {
        // Spec example: `pkg:npm/%40angular/animation@12.3.1` — the scope's `@`
        // prefix is always percent-encoded as `%40`, while the version `@` stays
        // a literal delimiter.
        let purl = Npm
            .recognize_artifact("/@angular/animation/-/animation-12.3.1.tgz")
            .unwrap();
        assert_eq!(purl.as_str(), "pkg:npm/%40angular/animation@12.3.1");
    }

    #[test]
    fn matches_spec_example_with_qualifier() {
        // The third npm spec example carries a `?vcs_url=` qualifier:
        // `pkg:npm/mypackage@12.4.5?vcs_url=git:%2F%2Fhost.com%2F%2Fpath%2Fto%2Frepo.git%404345abcd34343`.
        // A qualifier is optional provenance metadata (not part of core
        // identity), so `Purl` carries such a spec-valid string verbatim and
        // still extracts the package type with the qualifier present.
        let example = "pkg:npm/mypackage@12.4.5?vcs_url=git:%2F%2Fhost.com%2F%2Fpath%2Fto%2Frepo.git%404345abcd34343";
        let purl = Purl::from_raw(example);
        assert_eq!(purl.as_str(), example);
        assert_eq!(purl.package_type(), Some("npm"));

        // The recognizer sees only the fetched tarball path, which carries no
        // VCS provenance, so from that path it yields the base name@version
        // identity the verdict lookup keys on — without a fabricated qualifier.
        let recognized = Npm
            .recognize_artifact("/mypackage/-/mypackage-12.4.5.tgz")
            .unwrap();
        assert_eq!(recognized.as_str(), "pkg:npm/mypackage@12.4.5");
    }

    #[test]
    fn keeps_a_percent_encoded_scope() {
        let purl = Npm
            .recognize_artifact("/%40angular/animation/-/animation-12.3.1.tgz")
            .unwrap();
        assert_eq!(purl.as_str(), "pkg:npm/%40angular/animation@12.3.1");
    }

    #[test]
    fn decodes_percent_encoded_dots() {
        let purl = Npm
            .recognize_artifact("/foobar/-/foobar-12%2E3%2E1%2Etgz")
            .unwrap();
        assert_eq!(purl.as_str(), "pkg:npm/foobar@12.3.1");
    }

    #[test]
    fn ignores_registry_base_paths() {
        for (path, expected) in [
            (
                "/npm/private-npm/fs/-/fs-0.0.1-security.tgz",
                "pkg:npm/fs@0.0.1-security",
            ),
            (
                "/npm/private-npm/@types/node/-/node-20.11.0.tgz",
                "pkg:npm/%40types/node@20.11.0",
            ),
        ] {
            let purl = Npm.recognize_artifact(path).unwrap();
            assert_eq!(purl.as_str(), expected, "{path}");
        }
    }

    #[test]
    fn preserves_name_case() {
        let purl = Npm
            .recognize_artifact("/JSONStream/-/JSONStream-1.3.5.tgz")
            .unwrap();
        assert_eq!(purl.as_str(), "pkg:npm/JSONStream@1.3.5");
    }

    #[test]
    fn rejects_paths_that_do_not_name_a_package() {
        for path in [
            "/-/fs-1.0.0.tgz",
            "/@angular/-/angular-1.0.0.tgz",
            "/@/core/-/core-1.0.0.tgz",
            "/fs/-/other-1.0.0.tgz",
            "/fs/-/fs-.tgz",
            "/fs/-/fs-1.0.0.tar.gz",
            "/%40angular%2Fanimation%2Fx/-/animation%2Fx-12.3.1.tgz",
        ] {
            assert!(Npm.recognize_artifact(path).is_none(), "{path}");
        }
    }

    #[test]
    fn recognizes_a_scope_joined_by_an_encoded_slash() {
        for path in [
            "/@angular/core/-/core-17.0.0.tgz",
            "/%40angular%2Fcore/-/core-17.0.0.tgz",
            "/@angular%2fcore/-/core-17.0.0.tgz",
        ] {
            let purl = Npm.recognize_artifact(path).unwrap();
            assert_eq!(purl.as_str(), "pkg:npm/%40angular/core@17.0.0", "{path}");
        }
    }

    #[test]
    fn reads_an_empty_segment_as_a_merged_slash() {
        for (path, expected) in [
            ("//pkg/-/pkg-1.0.0.tgz", "pkg:npm/pkg@1.0.0"),
            ("/pkg//-/pkg-1.0.0.tgz", "pkg:npm/pkg@1.0.0"),
            (
                "/@angular//core/-/core-17.0.0.tgz",
                "pkg:npm/%40angular/core@17.0.0",
            ),
            ("/%40evil//pkg/-/pkg-1.0.0.tgz", "pkg:npm/%40evil/pkg@1.0.0"),
        ] {
            let purl = Npm.recognize_artifact(path).unwrap();
            assert_eq!(purl.as_str(), expected, "{path}");
        }
    }
}
