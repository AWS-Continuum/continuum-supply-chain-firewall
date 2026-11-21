// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Shared harness for cscf end-to-end integration tests: run the real
//! `cscf` binary against a real package manager, with a mock Verdict API.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use httpmock::{Method, Mock, MockServer, Then, When};
use serde_json::json;

/// How the mock Decision API should answer a `POST /supplychain/package-decisions` lookup.
///
/// Each variant models a real service outcome the enforcement path must handle.
/// New end-to-end scenarios select a behavior here rather than adding any
/// switch to the binary.
#[derive(Clone, Debug)]
pub(crate) enum VerdictBehavior {
    /// The service allowed the package (HTTP 200, enforced `ALLOW`). The happy
    /// path.
    Allow,
    /// The service denied the package as malicious (HTTP 200, enforced
    /// `DENY`). Drives the block path.
    Deny,
    /// The service allowed the package, but its policy would deny it once
    /// enforced (HTTP 200, `AUDIT` mode). Drives the audit summary.
    AuditDeny,
    /// The service has no record of the package (HTTP 404).
    NotFound,
    /// The service failed to answer (HTTP 500). Drives fail-open-on-error.
    ServerError,
    /// The service holds the lookup open far longer than a test runs. Keeps the
    /// download that asked for it in flight.
    Stall,
}

/// Register a single `POST /supplychain/package-decisions` responder on `server` that answers every
/// verdict lookup with `behavior`, returning the mock handle for assertions.
pub(crate) fn mount_verdict_api(server: &MockServer, behavior: VerdictBehavior) -> Mock<'_> {
    server.mock(|when, then| {
        verdict_lookup(when);
        answer_verdict(then, &behavior);
    })
}

/// Register verdict responders that deny `purl` and allow every other lookup,
/// returning the denying responder.
pub(crate) fn mount_verdict_api_denying<'a>(server: &'a MockServer, purl: &str) -> Mock<'a> {
    let denied_body = json!({ "purl": purl }).to_string();
    let flagged = server.mock(|when, then| {
        verdict_lookup(when).json_body_includes(&denied_body);
        answer_verdict(then, &VerdictBehavior::Deny);
    });
    server.mock(|when, then| {
        verdict_lookup(when).json_body_excludes(&denied_body);
        answer_verdict(then, &VerdictBehavior::Allow);
    });
    flagged
}

/// Mount a Verdict API that allows every package, and return the mock that
/// answers the lookups of `purl` alone, to count them.
pub(crate) fn mount_verdict_api_counting<'a>(server: &'a MockServer, purl: &str) -> Mock<'a> {
    let counted_body = json!({ "purl": purl }).to_string();
    let counted = server.mock(|when, then| {
        verdict_lookup(when).json_body_includes(&counted_body);
        answer_verdict(then, &VerdictBehavior::Allow);
    });
    server.mock(|when, then| {
        verdict_lookup(when).json_body_excludes(&counted_body);
        answer_verdict(then, &VerdictBehavior::Allow);
    });
    counted
}

fn verdict_lookup(when: When) -> When {
    when.method(Method::POST)
        .path("/supplychain/package-decisions")
}

fn answer_verdict(then: Then, behavior: &VerdictBehavior) {
    match behavior {
        VerdictBehavior::Allow => {
            then.status(200).json_body(json!({
                "decisionId": "dcn-allow",
                "canonicalPurl": "pkg:generic/any@1",
                "evaluatedAction": "ALLOW",
                "enforcementAction": "ALLOW",
                "enforcementMode": "NONE",
                "reason": "NO_DENY_MATCH"
            }));
        }
        VerdictBehavior::Deny => {
            then.status(200).json_body(json!({
                "decisionId": "dcn-deny",
                "canonicalPurl": "pkg:generic/any@1",
                "evaluatedAction": "DENY",
                "enforcementAction": "DENY",
                "enforcementMode": "ENFORCE",
                "reason": "MALICIOUS_PACKAGE"
            }));
        }
        VerdictBehavior::AuditDeny => {
            then.status(200).json_body(json!({
                "decisionId": "dcn-audit",
                "canonicalPurl": "pkg:generic/any@1",
                "evaluatedAction": "DENY",
                "enforcementAction": "ALLOW",
                "enforcementMode": "AUDIT",
                "reason": "POLICY_RULE_MATCHED"
            }));
        }
        VerdictBehavior::NotFound => {
            then.status(404)
                .header("x-amzn-errortype", "ResourceNotFoundException")
                .json_body(json!({ "message": "not found" }));
        }
        VerdictBehavior::ServerError => {
            then.status(500)
                .header("x-amzn-errortype", "InternalServerException")
                .json_body(json!({ "message": "boom" }));
        }
        VerdictBehavior::Stall => {
            answer_verdict(
                then.delay(Duration::from_secs(300)),
                &VerdictBehavior::Allow,
            );
        }
    }
}

/// Locate a package-manager executable on `PATH`, returning `None` when it is
/// not installed so a test can decide via [`skip_or_fail_missing_tool`].
pub(crate) fn find_tool(tool: &str) -> Option<PathBuf> {
    which::which_global(tool).ok()
}

/// A missing package manager skips the test locally but fails it under `CI`.
/// Returns `true` when the caller should skip (return early).
pub(crate) fn skip_or_fail_missing_tool(tool: &str, test: &str) -> bool {
    if std::env::var_os("CI").is_some() {
        panic!(
            "[{test}] required tool '{tool}' is not installed, but this is a CI \
             environment (CI is set); the E2E must run here. Provision '{tool}' \
             in the workflow before running the integration tests."
        );
    }
    eprintln!(
        "SKIPPED [{test}]: required tool '{tool}' not found on PATH; skipping \
         this end-to-end test (set CI=1 to turn a missing tool into a failure)."
    );
    true
}

/// A package registry an install test must be able to reach for the real
/// package manager to resolve and download a package.
#[derive(Clone, Copy)]
pub(crate) enum Registry {
    /// npm's public registry.
    Npm,
    /// PyPI: the simple index plus the file host pip downloads from.
    PyPi,
    /// The Go module proxy the facade forwards to.
    Go,
    /// Maven Central, the default repository `mvn` resolves from.
    MavenCentral,
    /// crates.io: the sparse index plus the host Cargo downloads crates from.
    CratesIo,
    /// RubyGems.org, the default source `gem` installs from.
    RubyGems,
    /// nuget.org's V3 feed, the default source `dotnet restore` uses.
    NuGet,
    /// GitHub, where the git-dependency tests clone from.
    GitHub,
}

impl Registry {
    fn endpoints(self) -> &'static [(&'static str, u16)] {
        match self {
            Registry::Npm => &[("registry.npmjs.org", 443)],
            Registry::PyPi => &[("pypi.org", 443), ("files.pythonhosted.org", 443)],
            // Includes the checksum database: the sumdb-enabled e2e relays
            // `/sumdb/sum.golang.org/...`, so that host must be reachable too.
            Registry::Go => &[("proxy.golang.org", 443), ("sum.golang.org", 443)],
            Registry::MavenCentral => &[("repo.maven.apache.org", 443)],
            Registry::CratesIo => &[("index.crates.io", 443), ("static.crates.io", 443)],
            Registry::RubyGems => &[("rubygems.org", 443)],
            Registry::NuGet => &[("api.nuget.org", 443)],
            Registry::GitHub => &[("github.com", 443)],
        }
    }

    fn label(self) -> &'static str {
        match self {
            Registry::Npm => "npm (registry.npmjs.org)",
            Registry::PyPi => "PyPI (pypi.org)",
            Registry::Go => "Go module proxy (proxy.golang.org)",
            Registry::MavenCentral => "Maven Central (repo.maven.apache.org)",
            Registry::CratesIo => "crates.io (index.crates.io)",
            Registry::RubyGems => "RubyGems (rubygems.org)",
            Registry::NuGet => "NuGet (api.nuget.org)",
            Registry::GitHub => "GitHub (github.com)",
        }
    }
}

fn registry_reachable(registry: Registry) -> bool {
    use std::net::ToSocketAddrs;
    registry.endpoints().iter().all(|(host, port)| {
        let Ok(mut addrs) = (*host, *port).to_socket_addrs() else {
            return false;
        };
        addrs
            .any(|addr| std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(3)).is_ok())
    })
}

/// An unreachable registry skips the install test locally but fails it under
/// `CI`. Returns `true` when the caller should skip (return early).
pub(crate) fn skip_or_fail_unreachable_registry(registry: Registry, test: &str) -> bool {
    if registry_reachable(registry) {
        return false;
    }
    if std::env::var_os("CI").is_some() {
        panic!(
            "[{test}] {} is not reachable, but this is a CI environment (CI is \
             set); the E2E must run here. Provision outbound network to the \
             registry before running the integration tests.",
            registry.label()
        );
    }
    eprintln!(
        "SKIPPED [{test}]: {} is not reachable; skipping this end-to-end test \
         (set CI=1 to turn an unreachable registry into a failure).",
        registry.label()
    );
    true
}

const RUN_DECISION_API_TESTS_ENV: &str = "CSCF_RUN_DECISION_API_TESTS";

/// Whether the Decision API tests should run. An unset flag skips even under
/// `CI`, until CI has credentials for the API.
pub(crate) fn decision_api_enabled(test: &str) -> bool {
    if std::env::var(RUN_DECISION_API_TESTS_ENV).ok().as_deref() == Some("1") {
        return true;
    }
    eprintln!("skipping {test}: {RUN_DECISION_API_TESTS_ENV} is not set to 1");
    false
}

/// Run the real `cscf` binary wrapping `tool args...`, with the verdict
/// client pointed at `verdict_endpoint` and installs isolated under `home`.
pub(crate) fn run_cscf(
    tool: &str,
    args: &[&str],
    verdict_endpoint: &str,
    home: &Path,
) -> std::io::Result<Output> {
    run_cscf_with_env(tool, args, verdict_endpoint, home, &[])
}

/// Like [`run_cscf`], but sets each `(name, value)` in `extra_env` on the
/// child before running. Used to inject hostile ambient environment (e.g.
/// `NO_PROXY=*`) and prove cscf neutralizes it.
pub(crate) fn run_cscf_with_env(
    tool: &str,
    args: &[&str],
    verdict_endpoint: &str,
    home: &Path,
    extra_env: &[(&str, &str)],
) -> std::io::Result<Output> {
    cscf_command(tool, args, verdict_endpoint, home, extra_env).output()
}

/// The command [`run_cscf_with_env`] runs, for a test that has to act on cscf
/// while it is running.
pub(crate) fn cscf_command(
    tool: &str,
    args: &[&str],
    verdict_endpoint: &str,
    home: &Path,
    extra_env: &[(&str, &str)],
) -> Command {
    let mut command = isolated_cscf_command(tool, args, home);

    command.env("AWS_ENDPOINT_URL_CONTINUUM", by_host_name(verdict_endpoint));
    command.env("AWS_REGION", "us-east-1");
    // Static dummy credentials so the SigV4 signer resolves an identity without
    // any network call; the mock ignores the resulting signature.
    command.env("AWS_ACCESS_KEY_ID", "AKIAEXAMPLE0000000000");
    command.env(
        "AWS_SECRET_ACCESS_KEY",
        "wJalrXUtnFEMIexampleKEYexampleKEYexample",
    );
    command.env("AWS_EC2_METADATA_DISABLED", "true");

    // Applied last so a scenario can set hostile values like NO_PROXY=*.
    for (name, value) in extra_env {
        command.env(name, value);
    }

    command
}

/// Like [`run_cscf`], but with no AWS credentials for the SDK to find: none in
/// the child environment, no profile in the throwaway HOME, and no instance
/// metadata lookup.
pub(crate) fn run_cscf_without_credentials(
    tool: &str,
    args: &[&str],
    verdict_endpoint: &str,
    home: &Path,
) -> std::io::Result<Output> {
    let mut command = isolated_cscf_command(tool, args, home);
    command.env("AWS_ENDPOINT_URL_CONTINUUM", by_host_name(verdict_endpoint));
    command.env("AWS_REGION", "us-east-1");
    command.env("AWS_EC2_METADATA_DISABLED", "true");
    command.output()
}

/// Run the real `cscf` binary wrapping `tool args...` with `config_file` as
/// its only AWS configuration, and installs isolated under `home`.
pub(crate) fn run_cscf_with_aws_config_file(
    tool: &str,
    args: &[&str],
    config_file: &Path,
    home: &Path,
) -> std::io::Result<Output> {
    let mut command = isolated_cscf_command(tool, args, home);
    command.env("AWS_CONFIG_FILE", config_file);
    command.env("AWS_EC2_METADATA_DISABLED", "true");
    command.output()
}

/// Like [`run_cscf`], but against the real Decision API. The child gets
/// the test's `AWS_*` variables, so `AWS_ENDPOINT_URL_CONTINUUM` and the
/// credentials must be among them: the throwaway HOME hides any saved profile.
pub(crate) fn run_cscf_live(tool: &str, args: &[&str], home: &Path) -> std::io::Result<Output> {
    let mut command = isolated_cscf_command(tool, args, home);
    command.envs(
        std::env::vars_os()
            .filter(|(name, _)| name.to_str().is_some_and(|name| name.starts_with("AWS_"))),
    );
    command.output()
}

/// `endpoint` with a `127.0.0.1` host replaced by `cscf.localhost`. The SDK
/// prefixes the decision service host with `data-`, which only a host name can
/// take; `data-cscf.localhost` still resolves to the loopback address.
fn by_host_name(endpoint: &str) -> String {
    endpoint.replacen("://127.0.0.1", "://cscf.localhost", 1)
}

fn cscf_with_minimal_env() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cscf"));

    // Clear the environment and re-add only what the run needs, so an inherited
    // AWS_*/CSCF_* variable cannot change behavior mid-test. PATH is kept so
    // the child can locate the package manager.
    command.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    // On Windows, re-add the system variables env_clear() drops that the child
    // and its tooling need: SystemRoot/SystemDrive for Winsock + DLL loading (a
    // socket bind otherwise fails with WSAEPROVIDERFAILEDINIT, os error 10106),
    // and PATHEXT so executable resolution maps a bare `go` to `go.exe`.
    #[cfg(windows)]
    for key in ["SystemRoot", "SystemDrive", "PATHEXT"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }

    command
}

fn isolated_cscf_command(tool: &str, args: &[&str], home: &Path) -> Command {
    let mut command = cscf_with_minimal_env();

    command.arg("--debug").arg(tool).args(args);

    // Isolate package-manager state to a throwaway HOME so installs do not touch
    // the developer/CI environment and no warm cache suppresses the fetch.
    command.env("HOME", home);
    command.env("GOPATH", home.join("go"));

    command
}

/// A throwaway HOME directory for one test run, isolating package-manager state
/// and removed on drop (so a panicking test still cleans up).
pub(crate) struct IsolatedHome(PathBuf);

impl IsolatedHome {
    /// Create a uniquely-named throwaway HOME under the system temp dir.
    pub(crate) fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "cscf-e2e-{}-{}-{label}",
            std::process::id(),
            // A monotonic-ish suffix so repeated runs in one process don't clash.
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("create isolated HOME");
        Self(dir)
    }

    /// The directory path, for passing as the child's `HOME`.
    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for IsolatedHome {
    fn drop(&mut self) {
        // Best-effort: a failed cleanup must not mask a test result.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Assert the run failed with `message`, before cscf created its
/// workspace under `home` or started the package manager.
pub(crate) fn assert_stopped_before_the_package_manager(
    output: &Output,
    home: &IsolatedHome,
    message: &str,
) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "the run should fail.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains(message),
        "cscf should say what to fix: {message}\nstderr:\n{stderr}"
    );
    assert!(
        !home.path().join(".cscf").exists(),
        "cscf should stop before it creates its workspace.\nstderr:\n{stderr}"
    );
    // cscf logs this at debug level just before it spawns the package manager.
    assert!(
        !stderr.contains("spawning child"),
        "the package manager should not start.\nstderr:\n{stderr}"
    );
}
