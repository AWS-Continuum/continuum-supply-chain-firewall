// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! pip-specific cscf adapter.

use crate::cli::PkgRequest;
use crate::pm::{
    EnvVar, InterceptionKind, InterceptionMode, LaunchWorkspace, PackageManager, PreparationError,
    PreparedLaunch, env_var, git_tls_environment, normalized_request_path, path_to_env_value,
    proxy_url, standard_proxy_environment, tool_output,
};
use crate::purl::Purl;

/// The adapter for pip and its versioned launcher aliases.
#[derive(Debug)]
pub(super) struct Pip;

impl PackageManager for Pip {
    fn id(&self) -> &'static str {
        "pip"
    }

    fn matches(&self, executable: &str) -> bool {
        let Some(suffix) = executable.strip_prefix("pip") else {
            return false;
        };
        suffix.is_empty() || is_version_suffix(suffix)
    }

    fn preferred_interception(&self) -> InterceptionKind {
        InterceptionKind::TlsProxy
    }

    fn supported_interceptions(&self) -> &'static [InterceptionKind] {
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
        let filename = last_segment(&request_path);
        if !is_artifact_filename(filename) {
            return None;
        }
        let (name, version) = name_and_version(filename)?;
        Some(Purl::from_raw(format!("pkg:pypi/{name}@{version}")))
    }

    fn configured_proxy(&self, request: &PkgRequest) -> Option<String> {
        proxy_in_config_list(&tool_output(&request.tool, &["config", "list"])?)
    }
}

/// The proxy setting `pip config list` shows, named by its section or `PIP_PROXY`.
fn proxy_in_config_list(listing: &str) -> Option<String> {
    listing.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        let section = key.strip_suffix(".proxy")?;
        (value != "''").then(|| match section {
            ":env:" => "PIP_PROXY".to_string(),
            section => format!("proxy in the [{section}] section of pip's configuration"),
        })
    })
}

/// Build pip's child-only configuration for an interception strategy.
fn environment_for(
    interception: &InterceptionMode,
    inherited_git_config_count: Option<&str>,
) -> Vec<EnvVar> {
    const INDEX_URL_ENV: &str = "PIP_INDEX_URL";
    const PIP_CERT_ENV: &str = "PIP_CERT";
    const REQUESTS_CA_BUNDLE_ENV: &str = "REQUESTS_CA_BUNDLE";

    match interception {
        InterceptionMode::TlsProxy {
            proxy_address,
            ca_certificate_path,
        } => {
            let mut environment = standard_proxy_environment(proxy_address);
            // pip ranks PIP_PROXY above its configuration files, whose proxy outranks HTTPS_PROXY.
            environment.push(env_var("PIP_PROXY", proxy_url(proxy_address)));
            environment.extend(ca_environment(
                ca_certificate_path,
                PIP_CERT_ENV,
                REQUESTS_CA_BUNDLE_ENV,
            ));
            // pip clones VCS requirements with git, which reads none of pip's CA settings.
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
            let mut environment = vec![env_var(INDEX_URL_ENV, registry_url.clone())];
            if let Some(ca_path) = ca_certificate_path {
                environment.extend(ca_environment(
                    ca_path,
                    PIP_CERT_ENV,
                    REQUESTS_CA_BUNDLE_ENV,
                ));
            }
            environment
        }
    }
}

/// Build the paired CA variables pip and requests need to trust one CA bundle.
fn ca_environment(
    ca_certificate_path: &std::path::Path,
    pip_cert_env: &str,
    requests_ca_bundle_env: &str,
) -> Vec<EnvVar> {
    let value = path_to_env_value(ca_certificate_path);
    vec![
        env_var(requests_ca_bundle_env, value.clone()),
        env_var(pip_cert_env, value),
    ]
}

fn is_version_suffix(suffix: &str) -> bool {
    suffix
        .split('.')
        .all(|group| !group.is_empty() && group.bytes().all(|byte| byte.is_ascii_digit()))
}

fn last_segment(path: &str) -> &str {
    let path = path.split(['#', '?']).next().unwrap_or(path);
    path.rsplit('/').next().unwrap_or(path)
}

/// Eggs remain unrecognized because their tags cannot be mapped safely to a pURL.
fn is_artifact_filename(filename: &str) -> bool {
    let lower = filename.to_ascii_lowercase();
    lower.ends_with(".whl")
        || lower.ends_with(".tar.gz")
        || lower.ends_with(".tar.bz2")
        || lower.ends_with(".zip")
}

/// Extract a normalized PyPI name and resolved version from a pip artifact name.
fn name_and_version(filename: &str) -> Option<(String, String)> {
    if let Some(base) = strip_suffix_ignore_ascii_case(filename, ".whl") {
        let (name, rest) = base.split_once('-')?;
        let version = rest.split('-').next().unwrap_or(rest);
        return non_empty(normalize_name(name), version.to_string());
    }
    for extension in [".tar.gz", ".tar.bz2", ".zip"] {
        if let Some(base) = strip_suffix_ignore_ascii_case(filename, extension) {
            // Names may contain hyphens, so source distributions split at the final delimiter.
            let (name, version) = base.rsplit_once('-')?;
            return non_empty(normalize_name(name), version.to_string());
        }
    }
    None
}

fn strip_suffix_ignore_ascii_case<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    let base_len = s.len().checked_sub(suffix.len())?;
    let (base, tail) = s.split_at_checked(base_len)?;
    tail.eq_ignore_ascii_case(suffix).then_some(base)
}

/// Normalizes a PyPI project name under PEP 503 for a stable pURL.
///
/// See <https://peps.python.org/pep-0503/#normalized-names> and <https://github.com/package-url/purl-spec/blob/main/docs/types/definitions/pypi-definition.md>.
fn normalize_name(name: &str) -> String {
    let mut normalized = String::with_capacity(name.len());
    let mut in_separator_run = false;
    for character in name.chars() {
        if matches!(character, '.' | '-' | '_') {
            if !in_separator_run {
                normalized.push('-');
                in_separator_run = true;
            }
        } else {
            normalized.push(character.to_ascii_lowercase());
            in_separator_run = false;
        }
    }
    normalized
}

fn non_empty(name: String, version: String) -> Option<(String, String)> {
    if name.is_empty() || version.is_empty() {
        None
    } else {
        Some((name, version))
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
    fn versioned_aliases_are_recognized() {
        // The real launchers: bare pip, the pip3 entry point, and the
        // interpreter-versioned pipX.Y form.
        assert!(Pip.matches("pip"));
        assert!(Pip.matches("pip3"));
        assert!(Pip.matches("pip3.12"));
        assert!(Pip.matches("pip3.13.1"));

        // Not pip: a different tool, and malformed version suffixes that name no
        // real executable. A `-` never appears in a pip launcher, and a dangling
        // or doubled dot is not a version — we must not match a command we can't
        // identify.
        assert!(!Pip.matches("pipenv"));
        assert!(!Pip.matches("pip-"));
        assert!(!Pip.matches("pip-3"));
        assert!(!Pip.matches("pip3."));
        assert!(!Pip.matches("pip.3"));
        assert!(!Pip.matches("pip3..1"));
        assert!(!Pip.matches("pip3a"));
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
        assert_eq!(value_of(&environment, "GIT_CONFIG_COUNT"), Some("3"));
        assert_eq!(value_of(&environment, "GIT_CONFIG_KEY_0"), None);
    }

    #[test]
    fn tls_proxy_sets_proxy_and_both_ca_variables() {
        let environment = environment_for(&tls_proxy(), None);
        assert_eq!(
            value_of(&environment, "HTTPS_PROXY"),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(
            value_of(&environment, "REQUESTS_CA_BUNDLE"),
            Some("/tmp/cscf-ca.crt")
        );
        assert_eq!(value_of(&environment, "PIP_CERT"), Some("/tmp/cscf-ca.crt"));
        // The inherited NO_PROXY exclusion list must be cleared, or an ambient
        // `NO_PROXY=*` would route pip around the proxy and skip inspection.
        assert_eq!(value_of(&environment, "NO_PROXY"), Some(""));
        assert_eq!(value_of(&environment, "no_proxy"), Some(""));
    }

    #[test]
    fn tls_proxy_sets_pip_proxy() {
        assert_eq!(
            value_of(&environment_for(&tls_proxy(), None), "PIP_PROXY"),
            Some("http://127.0.0.1:8080")
        );
    }

    /// Lines of `pip config list` from pip 26.2.1, which shows `PIP_PROXY` as `:env:.proxy`.
    #[test]
    fn a_proxy_is_named_by_its_section_or_pip_proxy() {
        assert_eq!(
            proxy_in_config_list(
                "install.timeout='5'\nglobal.proxy='http://bob:s3cret@g.example:8080'\n"
            )
            .as_deref(),
            Some("proxy in the [global] section of pip's configuration")
        );
        assert_eq!(
            proxy_in_config_list(":env:.proxy='http://env.example:1'\n").as_deref(),
            Some("PIP_PROXY")
        );
    }

    #[test]
    fn recognizes_wheels_and_source_distributions_as_purls() {
        assert_eq!(
            Pip.recognize_artifact("/packages/six-1.17.0-py3-none-any.whl?token=abc")
                .unwrap()
                .as_str(),
            "pkg:pypi/six@1.17.0"
        );
        assert_eq!(
            Pip.recognize_artifact("/packages/Django-4.2.tar.gz")
                .unwrap()
                .as_str(),
            "pkg:pypi/django@4.2"
        );
    }

    #[test]
    fn recognizes_artifact_when_query_string_contains_a_slash() {
        // The filename must be isolated by stripping the query/fragment before
        // splitting on `/`. A query value can itself contain `/` (e.g. a redirect
        // target, or a path-bearing signature parameter), which would otherwise
        // be mistaken for the last path segment.
        assert_eq!(
            Pip.recognize_artifact("/packages/six-1.17.0.tar.gz?redirect=/foo/bar")
                .unwrap()
                .as_str(),
            "pkg:pypi/six@1.17.0"
        );
        assert_eq!(
            Pip.recognize_artifact("/packages/six-1.17.0.tar.gz?scope=a/b/c&sig=xyz")
                .unwrap()
                .as_str(),
            "pkg:pypi/six@1.17.0"
        );
    }

    #[test]
    fn recognizes_mixed_case_extensions() {
        // `is_artifact_filename` matches extensions case-insensitively, so the
        // name/version parse must too — otherwise a mixed-case extension would
        // pass the gate but yield None. The version segment keeps its case; only
        // the name is canonicalized.
        assert_eq!(
            Pip.recognize_artifact("/packages/Django-4.2.TAR.GZ")
                .unwrap()
                .as_str(),
            "pkg:pypi/django@4.2"
        );
        assert_eq!(
            Pip.recognize_artifact("/packages/six-1.17.0-py3-none-any.WHL")
                .unwrap()
                .as_str(),
            "pkg:pypi/six@1.17.0"
        );
    }

    #[test]
    fn eggs_are_not_recognized() {
        // `.egg` names carry a `-py{X.Y}[-platform]` tag we do not parse, so
        // rather than emit a wrong pURL (and a wrong verdict-lookup key) the
        // recognizer declines them; an unrecognized request is relayed
        // untouched. Both a py-tag-only and a py+platform egg must yield None.
        assert!(
            Pip.recognize_artifact("/packages/six-1.17.0-py3.9.egg")
                .is_none()
        );
        assert!(
            Pip.recognize_artifact("/packages/six-1.17.0-py3.9-linux-x86_64.egg")
                .is_none()
        );
    }

    // The pypi purl type's canonical examples, verified against the definition.
    // The `?file_name=` qualifier in two of them is optional distribution
    // metadata (which specific archive), not part of core identity; our
    // recognizer derives identity from the artifact it observes and does not
    // synthesize that qualifier, so it yields the base name@version pURL.
    // Definition:
    // https://github.com/package-url/purl-spec/blob/main/docs/types/definitions/pypi-definition.md

    #[test]
    fn matches_spec_example_django() {
        // Spec examples `pkg:pypi/django@1.11.1` and its `?file_name=` variants
        // `pkg:pypi/django@1.11.1?file_name=Django-1.11.1.tar.gz` /
        // `...?file_name=Django-1.11.1-py2.py3-none-any.whl`. From either
        // distribution artifact the recognizer yields the base identity.
        assert_eq!(
            Pip.recognize_artifact("/packages/source/D/Django/Django-1.11.1.tar.gz")
                .unwrap()
                .as_str(),
            "pkg:pypi/django@1.11.1"
        );
        assert_eq!(
            Pip.recognize_artifact("/packages/py2.py3/D/Django/Django-1.11.1-py2.py3-none-any.whl")
                .unwrap()
                .as_str(),
            "pkg:pypi/django@1.11.1"
        );
    }

    #[test]
    fn matches_spec_example_hyphenated_name_django_allauth() {
        // Spec example `pkg:pypi/django-allauth@12.23`. The sdist filename is
        // `django-allauth-12.23.tar.gz`: the name itself contains a hyphen, so
        // the version must be split from the right. Splitting from the left
        // would wrongly yield `pkg:pypi/django@allauth-12.23` — a bogus
        // verdict-lookup key.
        assert_eq!(
            Pip.recognize_artifact("/packages/source/d/django-allauth/django-allauth-12.23.tar.gz")
                .unwrap()
                .as_str(),
            "pkg:pypi/django-allauth@12.23"
        );
    }

    #[test]
    fn decodes_percent_encoded_names() {
        assert_eq!(
            Pip.recognize_artifact("/packages/source/D/Django/Dj%61ngo-1.11.1.tar.gz")
                .unwrap()
                .as_str(),
            "pkg:pypi/django@1.11.1"
        );
    }

    #[test]
    fn decodes_percent_encoded_extensions() {
        assert_eq!(
            Pip.recognize_artifact(
                "/packages/source/d/django-allauth/django-allauth-12.23%2Etar.gz"
            )
            .unwrap()
            .as_str(),
            "pkg:pypi/django-allauth@12.23"
        );
    }

    #[test]
    fn normalizes_names_per_pep503() {
        // PEP 503: lowercase and collapse runs of `.`, `-`, `_` to a single `-`.
        // https://peps.python.org/pep-0503/#normalized-names
        assert_eq!(normalize_name("Django"), "django");
        assert_eq!(normalize_name("zope.interface"), "zope-interface");
        assert_eq!(normalize_name("my_pkg"), "my-pkg");
        assert_eq!(normalize_name("ruamel.yaml.clib"), "ruamel-yaml-clib");
        assert_eq!(normalize_name("foo.__.bar"), "foo-bar");

        // End to end through a real dotted-name wheel: the wheel name segment is
        // escaped (`zope_interface`), and PEP 503 normalization recovers the
        // canonical `zope-interface`.
        assert_eq!(
            Pip.recognize_artifact("/packages/zope_interface-5.4.0-cp39-cp39-any.whl")
                .unwrap()
                .as_str(),
            "pkg:pypi/zope-interface@5.4.0"
        );
    }
}
