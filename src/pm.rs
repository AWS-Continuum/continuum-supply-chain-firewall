// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Package-manager adapters and prepared child-process launches.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

use crate::cli::PkgRequest;
use crate::purl::Purl;

mod cargo;
mod gem;
pub(crate) mod go;
mod maven;
mod npm;
#[cfg(target_os = "linux")]
mod nuget;
mod pip;

use cargo::Cargo;
use gem::Gem;
use go::Go;
use maven::Maven;
use npm::Npm;
#[cfg(target_os = "linux")]
use nuget::NuGet;
use pip::Pip;

static NPM: Npm = Npm;
static PIP: Pip = Pip;
static CARGO: Cargo = Cargo;
static GEM: Gem = Gem;
static GO: Go = Go;
static MAVEN: Maven = Maven;
#[cfg(target_os = "linux")]
static NUGET: NuGet = NuGet;

#[cfg(target_os = "linux")]
static MANAGERS: &[&dyn PackageManager] = &[&NPM, &PIP, &CARGO, &GEM, &GO, &MAVEN, &NUGET];
#[cfg(not(target_os = "linux"))]
static MANAGERS: &[&dyn PackageManager] = &[&NPM, &PIP, &CARGO, &GEM, &GO, &MAVEN];

/// A single environment variable set on the wrapped child process.
pub type EnvVar = (String, String);

/// Construct an [`EnvVar`] from values that convert into strings.
pub fn env_var(name: impl Into<String>, value: impl Into<String>) -> EnvVar {
    (name.into(), value.into())
}

/// Inspection backend type before its runtime configuration is available.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InterceptionKind {
    /// Local TLS-terminating proxy.
    TlsProxy,
    /// Package-manager registry facade.
    RegistryProxy,
}

impl std::fmt::Display for InterceptionKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InterceptionKind::TlsProxy => formatter.write_str("tls-proxy"),
            InterceptionKind::RegistryProxy => formatter.write_str("registry-proxy"),
        }
    }
}

/// How cscf makes an inspection backend reachable by a package manager.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InterceptionMode {
    /// Route HTTPS requests through the cscf local TLS-terminating proxy and
    /// trust the CA it presents for this child process only.
    TlsProxy {
        /// Local proxy address, with an `http://` scheme added when needed.
        proxy_address: String,
        /// CA certificate the child must trust for TLS interception.
        ca_certificate_path: PathBuf,
    },
    /// Route package-manager registry requests through a registry facade.
    RegistryProxy {
        /// Registry facade URL.
        registry_url: String,
        /// Optional CA required by a privately trusted registry facade.
        ca_certificate_path: Option<PathBuf>,
    },
}

impl InterceptionMode {
    /// The [`InterceptionKind`] this configured mode belongs to.
    pub fn kind(&self) -> InterceptionKind {
        match self {
            InterceptionMode::TlsProxy { .. } => InterceptionKind::TlsProxy,
            InterceptionMode::RegistryProxy { .. } => InterceptionKind::RegistryProxy,
        }
    }
}

/// An error while preparing a package-manager launch.
#[derive(Debug)]
pub enum PreparationError {
    /// Child-scoped temporary resource failed.
    Workspace(std::io::Error),
    /// An adapter cannot use the requested interception backend.
    UnsupportedInterception(String),
    /// Workspace file name could escape the per-session directory.
    InvalidFileName(String),
}

impl std::fmt::Display for PreparationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PreparationError::Workspace(source) => {
                write!(
                    formatter,
                    "could not prepare child-scoped configuration: {source}"
                )
            }
            PreparationError::UnsupportedInterception(message) => formatter.write_str(message),
            PreparationError::InvalidFileName(name) => {
                write!(
                    formatter,
                    "'{name}' is not a plain file name; adapter temporary files \
                     must be a single path component with no separators or '..'"
                )
            }
        }
    }
}

impl std::error::Error for PreparationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            PreparationError::Workspace(source) => Some(source),
            PreparationError::UnsupportedInterception(_) => None,
            PreparationError::InvalidFileName(_) => None,
        }
    }
}

impl From<std::io::Error> for PreparationError {
    fn from(source: std::io::Error) -> Self {
        PreparationError::Workspace(source)
    }
}

/// Private per-session workspace for generated configuration and CA material.
#[derive(Debug)]
pub struct LaunchWorkspace {
    directory: TempDir,
}

impl LaunchWorkspace {
    /// Creates a user-private per-session workspace under `~/.cscf/`.
    pub fn new() -> Result<Self, PreparationError> {
        let home = cscf_home()?;
        let directory = TempDir::new_in(&home)?;
        Ok(Self { directory })
    }

    /// Writes a plain-named file into the workspace and returns its path.
    pub fn write_file(
        &mut self,
        file_name: &str,
        contents: impl AsRef<[u8]>,
    ) -> Result<PathBuf, PreparationError> {
        let relative = Path::new(file_name);
        if relative.components().count() != 1 || relative.file_name().is_none() {
            return Err(PreparationError::InvalidFileName(file_name.to_string()));
        }
        let path = self.directory.path().join(relative);
        fs::write(&path, contents)?;
        Ok(path)
    }

    /// The workspace directory, for a caller that needs to construct a path.
    pub fn directory(&self) -> &Path {
        self.directory.path()
    }
}

fn cscf_home() -> Result<PathBuf, PreparationError> {
    let home = std::env::home_dir().ok_or_else(|| {
        PreparationError::Workspace(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "could not determine the user's home directory for ~/.cscf",
        ))
    })?;
    let root = home.join(".cscf");

    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(&root)?;
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(&root)?;
    }
    Ok(root)
}

/// Child command retaining user inputs and adapter-scoped configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedLaunch {
    /// Program to execute.
    pub program: String,
    /// User arguments followed by adapter-owned arguments.
    pub arguments: Vec<String>,
    /// Environment variables scoped to this child process.
    pub environment: Vec<EnvVar>,
    user_argument_count: usize,
}

impl PreparedLaunch {
    /// Start a launch from the user's unmodified command and arguments.
    pub fn from_request(request: &PkgRequest) -> Self {
        Self {
            program: request.tool.clone(),
            arguments: request.args.clone(),
            environment: Vec::new(),
            user_argument_count: request.args.len(),
        }
    }

    /// Add one argument owned by the adapter, such as a generated settings path.
    pub fn add_adapter_argument(&mut self, argument: impl Into<String>) {
        self.arguments.push(argument.into());
    }

    /// Apply this prepared launch to a [`Command`].
    pub fn apply(&self, command: &mut Command) {
        command.args(&self.arguments);
        command.envs(self.environment.iter().map(|(name, value)| (name, value)));
    }

    /// Whether inspection changes the launched child process at all.
    pub fn is_transparent(&self) -> bool {
        self.environment.is_empty() && self.arguments.len() == self.user_argument_count
    }
}

/// Ecosystem-specific behavior required to run and observe a package manager.
pub trait PackageManager: Send + Sync {
    /// Stable human-facing identifier, used in diagnostics and documentation.
    fn id(&self) -> &'static str;

    /// Whether this adapter owns the executable name typed by the user.
    fn matches(&self, executable: &str) -> bool;

    /// Default interception backend.
    fn preferred_interception(&self) -> InterceptionKind;

    /// Interception backends this manager can configure.
    fn supported_interceptions(&self) -> &'static [InterceptionKind];

    /// Prepares a child launch for the selected backend.
    fn prepare_launch(
        &self,
        request: &PkgRequest,
        interception: Option<&InterceptionMode>,
        workspace: &mut LaunchWorkspace,
    ) -> Result<PreparedLaunch, PreparationError>;

    /// Return the exact package URL represented by an intercepted resolved
    /// artifact request, or `None` for metadata and unrecognized requests.
    fn recognize_artifact(&self, request_path: &str) -> Option<Purl>;

    /// The proxy setting in the manager's own configuration, which cscf doesn't support.
    fn configured_proxy(&self, _request: &PkgRequest) -> Option<String> {
        None
    }
}

/// The standard output of `program args`, or `None` when it can't run or fails.
pub(crate) fn tool_output(program: &str, args: &[&str]) -> Option<String> {
    let program = crate::runner::resolve_program(program.as_ref()).ok()?;
    let output = Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Return the adapter that owns `executable`, if cscf supports it.
pub fn find(executable: &str) -> Option<&'static dyn PackageManager> {
    let command = command_name(executable)?;
    supported().find(|manager| manager.matches(&command))
}

fn command_name(executable: &str) -> Option<String> {
    let stem = Path::new(executable).file_stem()?.to_str()?;
    if cfg!(windows) {
        Some(stem.to_ascii_lowercase())
    } else {
        Some(stem.to_string())
    }
}

/// Iterate over all compiled-in package-manager adapters.
pub fn supported() -> impl Iterator<Item = &'static dyn PackageManager> {
    MANAGERS.iter().copied()
}

/// Build the canonical URL for a local interception proxy.
pub(crate) fn proxy_url(proxy_address: &str) -> String {
    if proxy_address.contains("://") {
        proxy_address.to_string()
    } else {
        format!("http://{proxy_address}")
    }
}

pub(crate) fn standard_proxy_environment(proxy_address: &str) -> Vec<EnvVar> {
    let proxy_url = proxy_url(proxy_address);
    let mut environment: Vec<EnvVar> = ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"]
        .into_iter()
        .map(|name| env_var(name, proxy_url.clone()))
        .collect();
    // Clear both spellings of NO_PROXY in the child. cscf is a
    // supply-chain firewall: an inherited `NO_PROXY` (e.g. `*`, or one listing
    // the registry host) would route the package manager *around* the proxy,
    // silently disabling inspection. Every manager routed through the proxy must
    // start from an empty exclusion list so nothing bypasses the verdict check.
    environment.push(env_var("NO_PROXY", ""));
    environment.push(env_var("no_proxy", ""));
    environment
}

/// Make a `git` the package manager runs trust the interception CA.
///
/// `inherited_config_count` is the caller's `GIT_CONFIG_COUNT`, so the added
/// entry follows the caller's own environment-supplied configuration.
pub(crate) fn git_tls_environment(
    ca_certificate_path: &Path,
    inherited_config_count: Option<&str>,
) -> Vec<EnvVar> {
    let index = inherited_config_count
        .and_then(|count| count.trim().parse::<usize>().ok())
        .unwrap_or(0);
    vec![
        env_var("GIT_SSL_CAINFO", path_to_env_value(ca_certificate_path)),
        // Git for Windows' default Schannel backend ignores GIT_SSL_CAINFO
        // unless this is set.
        env_var(
            format!("GIT_CONFIG_KEY_{index}"),
            "http.schannelUseSSLCAInfo",
        ),
        env_var(format!("GIT_CONFIG_VALUE_{index}"), "true"),
        env_var("GIT_CONFIG_COUNT", (index + 1).to_string()),
    ]
}

pub(crate) fn path_to_env_value(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Decode the percent-encoded unreserved characters in a request path.
///
/// RFC 3986 section 6.2.2 makes them equivalent to the characters, which a pURL
/// carries unencoded. Other triplets, `%2F` included, stay encoded in uppercase,
/// a `%` that starts no triplet becomes `%25`, and a segment that would decode to
/// `.` or `..` stays as sent, so decoding never changes the path's structure.
pub(crate) fn normalized_request_path(request_path: &str) -> String {
    let query_start = request_path.find(['?', '#']).unwrap_or(request_path.len());
    let (path, query) = request_path.split_at(query_start);
    let mut normalized = String::with_capacity(request_path.len());
    for (index, segment) in path.split('/').enumerate() {
        if index > 0 {
            normalized.push('/');
        }
        let decoded = decode_unreserved(segment);
        if decoded == "." || decoded == ".." {
            normalized.push_str(segment);
        } else {
            normalized.push_str(&decoded);
        }
    }
    normalized.push_str(query);
    normalized
}

fn decode_unreserved(segment: &str) -> String {
    let mut decoded = String::with_capacity(segment.len());
    let mut rest = segment;
    while let Some(start) = rest.find('%') {
        decoded.push_str(&rest[..start]);
        let triplet = &rest[start..];
        let byte = triplet
            .get(1..3)
            .filter(|hex| hex.bytes().all(|digit| digit.is_ascii_hexdigit()))
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match byte {
            Some(byte) if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) => {
                decoded.push(char::from(byte));
            }
            Some(_) => decoded.push_str(&triplet[..3].to_ascii_uppercase()),
            None => {
                decoded.push_str("%25");
                rest = &triplet[1..];
                continue;
            }
        }
        rest = &triplet[3..];
    }
    decoded.push_str(rest);
    decoded
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(executable: &str) -> PkgRequest {
        PkgRequest {
            tool: executable.to_string(),
            args: vec![
                "install".to_string(),
                "--user".to_string(),
                "example".to_string(),
            ],
            log_level: crate::logging::LogLevel::default(),
            forced_interception: None,
        }
    }

    fn tls_proxy() -> InterceptionMode {
        InterceptionMode::TlsProxy {
            proxy_address: "127.0.0.1:8080".to_string(),
            ca_certificate_path: PathBuf::from("/tmp/cscf-contract-ca.crt"),
        }
    }

    fn assert_adapter_contract(
        adapter: &'static dyn PackageManager,
        executable: &str,
        artifact_path: &str,
        expected_purl: &str,
        expected_preferred: InterceptionKind,
        expected_supported: &[InterceptionKind],
    ) {
        assert!(adapter.matches(executable));
        assert_eq!(adapter.preferred_interception(), expected_preferred);
        assert_eq!(adapter.supported_interceptions(), expected_supported);
        assert!(
            adapter
                .supported_interceptions()
                .contains(&adapter.preferred_interception()),
            "a manager's preferred interception must be supported"
        );

        let request = request(executable);
        let mut workspace = LaunchWorkspace::new().unwrap();
        let transparent = adapter
            .prepare_launch(&request, None, &mut workspace)
            .unwrap();
        assert_eq!(transparent.program, request.tool);
        assert_eq!(transparent.arguments, request.args);
        assert!(transparent.is_transparent());

        let intercepted = adapter
            .prepare_launch(&request, Some(&tls_proxy()), &mut workspace)
            .unwrap();
        assert_eq!(intercepted.program, request.tool);
        assert_eq!(intercepted.arguments, request.args);
        assert!(!intercepted.environment.is_empty());

        assert_eq!(
            adapter.recognize_artifact(artifact_path).unwrap().as_str(),
            expected_purl
        );
        assert!(
            adapter
                .recognize_artifact("/metadata/without/a-version")
                .is_none()
        );
    }

    #[test]
    fn every_adapter_declares_strategy_preserves_raw_arguments_and_emits_a_purl() {
        assert_adapter_contract(
            find("npm").unwrap(),
            "npm",
            "/express/-/express-4.18.2.tgz",
            "pkg:npm/express@4.18.2",
            InterceptionKind::TlsProxy,
            &[InterceptionKind::TlsProxy, InterceptionKind::RegistryProxy],
        );
        assert_adapter_contract(
            find("pip3.12").unwrap(),
            "pip3.12",
            "/packages/six-1.17.0-py3-none-any.whl",
            "pkg:pypi/six@1.17.0",
            InterceptionKind::TlsProxy,
            &[InterceptionKind::TlsProxy, InterceptionKind::RegistryProxy],
        );
        assert_adapter_contract(
            find("cargo").unwrap(),
            "cargo",
            "/api/v1/crates/serde/1.0.197/download",
            "pkg:cargo/serde@1.0.197",
            InterceptionKind::TlsProxy,
            &[InterceptionKind::TlsProxy],
        );
    }

    #[test]
    fn unsupported_executables_are_rejected() {
        assert!(find("cross").is_none());
        assert!(find("pipenv").is_none());
        assert!(find("npmx").is_none());
    }

    fn found_id(executable: &str) -> Option<&'static str> {
        find(executable).map(PackageManager::id)
    }

    #[test]
    fn a_name_or_a_path_selects_the_adapter_by_its_file_name() {
        for (executable, id) in [
            ("/opt/x/bin/npm", "npm"),
            ("./mvnw", "maven"),
            ("/usr/bin/pip3.12", "pip"),
            ("npm", "npm"),
            ("pip3.12", "pip"),
            ("npm.cmd", "npm"),
            ("pip.exe", "pip"),
            ("/opt/x/bin/mvnw.cmd", "maven"),
        ] {
            assert_eq!(found_id(executable), Some(id), "{executable}");
        }
    }

    #[test]
    fn a_file_name_that_only_starts_with_a_command_is_rejected() {
        for executable in ["/x/npmx", "npmx.cmd"] {
            assert_eq!(found_id(executable), None, "{executable}");
        }
    }

    #[test]
    #[cfg(not(windows))]
    fn the_command_name_is_case_sensitive_off_windows() {
        assert_eq!(found_id("NPM"), None);
    }

    #[test]
    #[cfg(windows)]
    fn a_windows_command_matches_in_any_case() {
        for (executable, id) in [
            (r"C:\tools\npm.cmd", "npm"),
            ("NPM.CMD", "npm"),
            (r".\mvnw.cmd", "maven"),
            (r"C:\Python\Scripts\pip3.12.exe", "pip"),
        ] {
            assert_eq!(found_id(executable), Some(id), "{executable}");
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn dotnet_is_registered_on_linux() {
        let manager = find("dotnet").expect("NuGet adapter is registered on Linux");
        assert_eq!(manager.id(), "nuget");
        assert_eq!(manager.preferred_interception(), InterceptionKind::TlsProxy);
        assert_eq!(
            manager.supported_interceptions(),
            &[InterceptionKind::TlsProxy]
        );
    }

    #[test]
    #[cfg(not(target_os = "linux"))]
    fn dotnet_is_not_registered_off_linux() {
        assert!(find("dotnet").is_none());
    }

    #[test]
    fn workspace_cleans_up_after_drop() {
        let path = {
            let mut workspace = LaunchWorkspace::new().unwrap();
            let file = workspace.write_file("settings.xml", "temporary").unwrap();
            assert!(file.exists());
            workspace.directory().to_path_buf()
        };
        assert!(!path.exists());
    }

    #[test]
    fn write_file_rejects_non_plain_names_as_invalid_file_name() {
        let mut workspace = LaunchWorkspace::new().unwrap();
        // A name that is not a single path component must be rejected — and as
        // an InvalidFileName, not misclassified as an interception-backend
        // error. This is what stops an adapter writing outside the workspace.
        for bad in ["../escape", "sub/dir", "/etc/passwd", "..", ""] {
            match workspace.write_file(bad, "x") {
                Err(PreparationError::InvalidFileName(name)) => assert_eq!(name, bad),
                other => panic!("expected InvalidFileName for {bad:?}, got {other:?}"),
            }
        }
        assert!(workspace.write_file("ok.txt", "x").is_ok());
    }

    #[test]
    fn proxy_url_keeps_an_explicit_scheme() {
        let environment = standard_proxy_environment("http://proxy.example:3128");
        assert_eq!(environment[0].1, "http://proxy.example:3128");
    }

    #[test]
    fn normalized_request_path_decodes_only_unreserved_characters() {
        for (path, expected) in [
            ("/a%2Eb/%7e%5F-%41", "/a.b/~_-A"),
            ("/%40scope%2fname/%2b%25", "/%40scope%2Fname/%2B%25"),
            ("/a%zz/b%4/c%", "/a%25zz/b%254/c%25"),
            ("/a/%2E%2E/.%2e/%2E/..%2E", "/a/%2E%2E/.%2e/%2E/..."),
            ("/a.tgz?next=/%2E%2E/", "/a.tgz?next=/%2E%2E/"),
        ] {
            assert_eq!(normalized_request_path(path), expected, "{path}");
        }
    }

    #[test]
    fn normalized_request_path_is_idempotent_on_a_stray_percent() {
        let normalized = normalized_request_path("/a%%32%46");
        assert_eq!(normalized, "/a%252F");
        assert_eq!(normalized_request_path(&normalized), normalized);
    }
}
