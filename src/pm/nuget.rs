// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! NuGet (`dotnet`) adapter: TLS interception for V3 flat-container downloads.

use std::path::{Path, PathBuf};

use crate::cli::PkgRequest;
use crate::pm::{
    EnvVar, InterceptionKind, InterceptionMode, LaunchWorkspace, PackageManager, PreparationError,
    PreparedLaunch, env_var, path_to_env_value, standard_proxy_environment,
};
use crate::purl::Purl;

/// Adapter for the NuGet package manager, driven through the .NET SDK.
#[derive(Debug)]
pub(super) struct NuGet;

const MERGED_BUNDLE_FILENAME: &str = "nuget-ca-bundle.pem";
const SSL_CERT_FILE_ENV: &str = "SSL_CERT_FILE";
const MSBUILD_NODE_REUSE_ENV: &str = "MSBUILDDISABLENODEREUSE";

/// System CA bundles tried, in order, when `SSL_CERT_FILE` is unset or unreadable.
const DEFAULT_CA_BUNDLE_CANDIDATES: &[&str] = &[
    "/etc/ssl/certs/ca-certificates.crt", // Debian, Ubuntu, Alpine
    "/etc/pki/tls/certs/ca-bundle.crt",   // RHEL, Fedora, Amazon Linux
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    "/etc/ssl/ca-bundle.pem", // openSUSE
];

impl PackageManager for NuGet {
    fn id(&self) -> &'static str {
        "nuget"
    }

    fn matches(&self, executable: &str) -> bool {
        // Restore runs implicitly from build/run/test/publish/pack, so match the
        // driver and always configure interception rather than parsing subcommands.
        executable == "dotnet"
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
                launch.environment =
                    tls_environment(proxy_address, ca_certificate_path, workspace)?;
                Ok(launch)
            }
            Some(InterceptionMode::RegistryProxy { .. }) => {
                Err(PreparationError::UnsupportedInterception(
                    "nuget does not support registry-proxy interception".to_string(),
                ))
            }
        }
    }

    fn recognize_artifact(&self, request_path: &str) -> Option<Purl> {
        let (id, version) = package_content_download(request_path)?;
        // Lowercase even though the flat container already does: a feed that
        // preserved published casing would otherwise relay with no verdict. Safe
        // because ids are case-insensitive and the version is already normalized.
        let purl = format!(
            "pkg:nuget/{}@{}",
            id.to_ascii_lowercase(),
            version.to_ascii_lowercase()
        );
        Some(Purl::from_raw(purl))
    }
}

fn tls_environment(
    proxy_address: &str,
    cscf_ca_path: &Path,
    workspace: &mut LaunchWorkspace,
) -> Result<Vec<EnvVar>, PreparationError> {
    let inherited = std::env::var_os(SSL_CERT_FILE_ENV).map(PathBuf::from);
    let candidates: Vec<&Path> = DEFAULT_CA_BUNDLE_CANDIDATES
        .iter()
        .map(|path| Path::new(*path))
        .collect();
    let base_bundle = select_base_bundle(inherited.as_deref(), &candidates)?;
    build_tls_environment(proxy_address, &base_bundle, cscf_ca_path, workspace)
}

fn build_tls_environment(
    proxy_address: &str,
    base_bundle_path: &Path,
    cscf_ca_path: &Path,
    workspace: &mut LaunchWorkspace,
) -> Result<Vec<EnvVar>, PreparationError> {
    let merged = merge_bundle(base_bundle_path, cscf_ca_path)?;
    let bundle_path = workspace.write_file(MERGED_BUNDLE_FILENAME, merged)?;

    let mut environment = standard_proxy_environment(proxy_address);
    environment.push(env_var(SSL_CERT_FILE_ENV, path_to_env_value(&bundle_path)));
    environment.push(env_var(MSBUILD_NODE_REUSE_ENV, "1"));
    Ok(environment)
}

fn select_base_bundle(
    inherited_ssl_cert_file: Option<&Path>,
    candidate_paths: &[&Path],
) -> Result<PathBuf, PreparationError> {
    if let Some(inherited) = inherited_ssl_cert_file
        && is_readable(inherited)
    {
        return Ok(inherited.to_path_buf());
    }
    for candidate in candidate_paths {
        if is_readable(candidate) {
            return Ok(candidate.to_path_buf());
        }
    }

    let mut tried: Vec<String> = Vec::new();
    if let Some(inherited) = inherited_ssl_cert_file {
        tried.push(inherited.display().to_string());
    }
    tried.extend(
        candidate_paths
            .iter()
            .map(|path| path.display().to_string()),
    );
    Err(PreparationError::UnsupportedInterception(format!(
        "no readable system CA bundle found to merge the cscf CA into \
         (tried: {}); set SSL_CERT_FILE to a readable PEM bundle and retry",
        tried.join(", ")
    )))
}

/// Concatenate a base bundle and the cscf CA PEM with a separating newline so
/// the base's trailing `-----END CERTIFICATE-----` cannot glue onto the next PEM.
fn merge_bundle(base_bundle_path: &Path, cscf_ca_path: &Path) -> Result<Vec<u8>, PreparationError> {
    let mut merged = std::fs::read(base_bundle_path)?;
    if !merged.ends_with(b"\n") {
        merged.push(b'\n');
    }
    merged.extend_from_slice(&std::fs::read(cscf_ca_path)?);
    Ok(merged)
}

fn is_readable(path: &Path) -> bool {
    std::fs::File::open(path).is_ok()
}

/// Match the V3 package-content tail `<id>/<version>/<id>.<version>.nupkg` and
/// return the id and version.
/// See <https://learn.microsoft.com/en-us/nuget/api/package-base-address-resource>.
fn package_content_download(request_path: &str) -> Option<(&str, &str)> {
    let path = request_path
        .split(['#', '?'])
        .next()
        .unwrap_or(request_path);

    let mut reversed = path.rsplit('/');
    let file = reversed.next()?;
    let version = reversed.next()?;
    let id = reversed.next()?;
    if id.is_empty() || version.is_empty() || file.is_empty() {
        return None;
    }

    let expected = format!("{id}.{version}.nupkg");
    if !file.eq_ignore_ascii_case(&expected) {
        return None;
    }
    Some((id, version))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::NamedTempFile;

    fn value_of<'a>(environment: &'a [EnvVar], name: &str) -> Option<&'a str> {
        environment
            .iter()
            .find(|(variable, _)| variable == name)
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn only_matches_dotnet() {
        assert!(NuGet.matches("dotnet"));
        assert!(!NuGet.matches("dotnet-script"));
        assert!(!NuGet.matches("nuget"));
        assert!(!NuGet.matches("msbuild"));
    }

    #[test]
    fn prefers_and_supports_only_tls() {
        assert_eq!(NuGet.preferred_interception(), InterceptionKind::TlsProxy);
        assert_eq!(
            NuGet.supported_interceptions(),
            &[InterceptionKind::TlsProxy]
        );
        assert!(
            !NuGet
                .supported_interceptions()
                .contains(&InterceptionKind::RegistryProxy)
        );
    }

    #[test]
    fn no_interception_is_transparent() {
        let request = PkgRequest {
            tool: "dotnet".to_string(),
            args: vec!["restore".to_string()],
            log_level: crate::logging::LogLevel::default(),
            forced_interception: None,
        };
        let launch = NuGet
            .prepare_launch(&request, None, &mut LaunchWorkspace::new().unwrap())
            .unwrap();
        assert!(launch.is_transparent());
    }

    #[test]
    fn registry_mode_is_rejected_defensively() {
        let error = NuGet
            .prepare_launch(
                &PkgRequest {
                    tool: "dotnet".to_string(),
                    args: vec!["restore".to_string()],
                    log_level: crate::logging::LogLevel::default(),
                    forced_interception: None,
                },
                Some(&InterceptionMode::RegistryProxy {
                    registry_url: "https://registry.example/".to_string(),
                    ca_certificate_path: None,
                }),
                &mut LaunchWorkspace::new().unwrap(),
            )
            .expect_err("registry mode must be rejected");
        assert!(
            error
                .to_string()
                .contains("nuget does not support registry-proxy")
        );
    }

    #[test]
    fn tls_environment_merges_bundle_in_workspace_and_sets_dotnet_vars() {
        let base = NamedTempFile::new().unwrap();
        std::fs::write(base.path(), b"BASE-ROOTS\n").unwrap();
        let ca = NamedTempFile::new().unwrap();
        std::fs::write(ca.path(), b"CSCF-CA\n").unwrap();

        let mut workspace = LaunchWorkspace::new().unwrap();
        let environment =
            build_tls_environment("127.0.0.1:8080", base.path(), ca.path(), &mut workspace)
                .unwrap();

        assert_eq!(
            value_of(&environment, "HTTPS_PROXY"),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(value_of(&environment, "NO_PROXY"), Some(""));
        assert_eq!(value_of(&environment, "no_proxy"), Some(""));
        assert_eq!(value_of(&environment, "MSBUILDDISABLENODEREUSE"), Some("1"));

        let ssl_cert_file = value_of(&environment, "SSL_CERT_FILE").unwrap();
        assert!(Path::new(ssl_cert_file).starts_with(workspace.directory()));
        assert_eq!(value_of(&environment, "SSL_CERT_DIR"), None);
        assert_eq!(
            value_of(&environment, "DOTNET_NUGET_SIGNATURE_VERIFICATION"),
            None
        );

        let written = std::fs::read(ssl_cert_file).unwrap();
        assert_eq!(written, b"BASE-ROOTS\nCSCF-CA\n");
    }

    #[test]
    fn merge_bundle_inserts_a_newline_between_base_and_ca() {
        let base = NamedTempFile::new().unwrap();
        std::fs::write(base.path(), b"BASE-NO-NEWLINE").unwrap();
        let ca = NamedTempFile::new().unwrap();
        std::fs::write(ca.path(), b"CSCF-CA\n").unwrap();
        assert_eq!(
            merge_bundle(base.path(), ca.path()).unwrap(),
            b"BASE-NO-NEWLINE\nCSCF-CA\n"
        );
    }

    #[test]
    fn merge_bundle_does_not_double_an_existing_newline() {
        let base = NamedTempFile::new().unwrap();
        std::fs::write(base.path(), b"BASE\n").unwrap();
        let ca = NamedTempFile::new().unwrap();
        std::fs::write(ca.path(), b"CA").unwrap();
        assert_eq!(merge_bundle(base.path(), ca.path()).unwrap(), b"BASE\nCA");
    }

    #[test]
    fn select_base_bundle_prefers_a_readable_inherited_file() {
        let inherited = NamedTempFile::new().unwrap();
        let candidate = NamedTempFile::new().unwrap();
        assert_eq!(
            select_base_bundle(Some(inherited.path()), &[candidate.path()]).unwrap(),
            inherited.path()
        );
    }

    #[test]
    fn select_base_bundle_falls_through_an_unreadable_inherited_file() {
        let candidate = NamedTempFile::new().unwrap();
        let missing = Path::new("/nonexistent/cscf-test/inherited.pem");
        assert_eq!(
            select_base_bundle(Some(missing), &[candidate.path()]).unwrap(),
            candidate.path()
        );
    }

    #[test]
    fn select_base_bundle_uses_the_first_readable_candidate() {
        let missing = Path::new("/nonexistent/cscf-test/first.pem");
        let candidate = NamedTempFile::new().unwrap();
        assert_eq!(
            select_base_bundle(None, &[missing, candidate.path()]).unwrap(),
            candidate.path()
        );
    }

    #[test]
    fn select_base_bundle_errors_and_lists_paths_when_none_readable() {
        let inherited = Path::new("/nonexistent/cscf-test/inherited.pem");
        let candidate = Path::new("/nonexistent/cscf-test/candidate.pem");
        let error = select_base_bundle(Some(inherited), &[candidate]).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("/nonexistent/cscf-test/inherited.pem"));
        assert!(message.contains("/nonexistent/cscf-test/candidate.pem"));
        assert!(message.contains("SSL_CERT_FILE"));
    }

    #[test]
    fn recognizes_a_v3_flat_container_download() {
        assert_eq!(
            NuGet
                .recognize_artifact(
                    "/v3-flatcontainer/newtonsoft.json/13.0.3/newtonsoft.json.13.0.3.nupkg"
                )
                .unwrap()
                .as_str(),
            "pkg:nuget/newtonsoft.json@13.0.3"
        );
        // Dotted id taken from the path segment, not a filename split.
        assert_eq!(
            NuGet
                .recognize_artifact(
                    "/v3-flatcontainer/microsoft.extensions.logging/8.0.0/\
                     microsoft.extensions.logging.8.0.0.nupkg"
                )
                .unwrap()
                .as_str(),
            "pkg:nuget/microsoft.extensions.logging@8.0.0"
        );
    }

    #[test]
    fn recognizes_a_prerelease_version() {
        assert_eq!(
            NuGet
                .recognize_artifact(
                    "/v3-flatcontainer/xunit.runner.visualstudio/3.0.0-pre.49/\
                     xunit.runner.visualstudio.3.0.0-pre.49.nupkg"
                )
                .unwrap()
                .as_str(),
            "pkg:nuget/xunit.runner.visualstudio@3.0.0-pre.49"
        );
    }

    #[test]
    fn recognizes_a_private_feed_with_its_own_flat_container_base() {
        assert_eq!(
            NuGet
                .recognize_artifact(
                    "/_packaging/feed/nuget/v3/flat2/contoso.core/1.2.0/contoso.core.1.2.0.nupkg"
                )
                .unwrap()
                .as_str(),
            "pkg:nuget/contoso.core@1.2.0"
        );
    }

    #[test]
    fn lowercases_a_feed_that_preserved_published_casing() {
        assert_eq!(
            NuGet
                .recognize_artifact(
                    "/v3-flatcontainer/Newtonsoft.Json/13.0.3/Newtonsoft.Json.13.0.3.nupkg"
                )
                .unwrap()
                .as_str(),
            "pkg:nuget/newtonsoft.json@13.0.3"
        );
    }

    #[test]
    fn recognizes_through_a_query_string() {
        assert_eq!(
            NuGet
                .recognize_artifact(
                    "/v3-flatcontainer/newtonsoft.json/13.0.3/newtonsoft.json.13.0.3.nupkg?token=a/b"
                )
                .unwrap()
                .as_str(),
            "pkg:nuget/newtonsoft.json@13.0.3"
        );
    }

    // Recognition emits the lowercased id the flat-container path carries; the
    // canonical casing from the nuget purl definition is only preserved by the
    // Purl wrapper (next test).
    // https://github.com/package-url/purl-spec/blob/main/docs/types/definitions/nuget-definition.md
    #[test]
    fn matches_the_nuget_spec_example_lowercased() {
        assert_eq!(
            NuGet
                .recognize_artifact(
                    "/v3-flatcontainer/enterpriselibrary.common/6.0.1304/\
                     enterpriselibrary.common.6.0.1304.nupkg"
                )
                .unwrap()
                .as_str(),
            "pkg:nuget/enterpriselibrary.common@6.0.1304"
        );
    }

    #[test]
    fn purl_wrapper_preserves_canonical_spec_casing() {
        assert_eq!(
            Purl::from_raw("pkg:nuget/EnterpriseLibrary.Common@6.0.1304").as_str(),
            "pkg:nuget/EnterpriseLibrary.Common@6.0.1304"
        );
    }

    #[test]
    fn ignores_metadata_and_non_v3_download_shapes() {
        assert!(NuGet.recognize_artifact("/v3/index.json").is_none());
        assert!(
            NuGet
                .recognize_artifact("/v3-flatcontainer/newtonsoft.json/index.json")
                .is_none()
        );
        assert!(
            NuGet
                .recognize_artifact(
                    "/v3-flatcontainer/newtonsoft.json/13.0.3/newtonsoft.json.nuspec"
                )
                .is_none()
        );
        assert!(
            NuGet
                .recognize_artifact("/v3/registration5-gz-semver2/newtonsoft.json/index.json")
                .is_none()
        );
        // Filename not repeating its two directory segments.
        assert!(
            NuGet
                .recognize_artifact("/v3-flatcontainer/foo/1.0.0/bar.1.0.0.nupkg")
                .is_none()
        );
        // V2 (OData) download — unsupported, relayed untouched.
        assert!(
            NuGet
                .recognize_artifact("/api/v2/package/Newtonsoft.Json/13.0.3")
                .is_none()
        );
        assert!(
            NuGet
                .recognize_artifact("/metadata/without/a-version")
                .is_none()
        );
    }
}
