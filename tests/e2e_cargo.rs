// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! End-to-end tests: real `cargo fetch` downloads through the cscf TLS interception.

mod common;

use std::path::{Path, PathBuf};
use std::process::Output;

use httpmock::MockServer;

use common::{
    IsolatedHome, Registry, VerdictBehavior, assert_stopped_before_the_package_manager, find_tool,
    mount_verdict_api, mount_verdict_api_denying, run_cscf_with_env, skip_or_fail_missing_tool,
    skip_or_fail_unreachable_registry,
};

const CRATE_FILE: &str = "cfg-if-1.0.0.crate";
const CRATE_PURL: &str = "pkg:cargo/cfg-if@1.0.0";
const MANIFEST: &str = r#"[package]
name = "cscf-e2e"
version = "0.1.0"
edition = "2021"

[workspace]

[dependencies]
cfg-if = "=1.0.0"
"#;

struct CargoProject {
    home: IsolatedHome,
    manifest: PathBuf,
    cargo_home: PathBuf,
}

impl CargoProject {
    fn new(label: &str) -> Self {
        let home = IsolatedHome::new(label);
        let project = home.path().join("project");
        std::fs::create_dir_all(project.join("src")).expect("create cargo project dir");
        std::fs::write(project.join("src").join("lib.rs"), "").expect("write src/lib.rs");
        let manifest = project.join("Cargo.toml");
        std::fs::write(&manifest, MANIFEST).expect("write Cargo.toml");
        // On Windows Cargo derives its home from the user profile, not HOME, so
        // the isolated HOME alone would leave Cargo on the developer's warm cache.
        let cargo_home = home.path().join("cargo-home");
        Self {
            home,
            manifest,
            cargo_home,
        }
    }

    fn fetch(&self, server: &MockServer) -> Output {
        let path = path_with_test_toolchain_first();
        run_cscf_with_env(
            "cargo",
            &["fetch", "--manifest-path", utf8(&self.manifest)],
            &server.base_url(),
            self.home.path(),
            &[("CARGO_HOME", utf8(&self.cargo_home)), ("PATH", &path)],
        )
        .expect("spawn cscf")
    }

    fn downloaded(&self) -> bool {
        let Ok(indexes) = std::fs::read_dir(self.cargo_home.join("registry").join("cache")) else {
            return false;
        };
        indexes
            .flatten()
            .any(|index| index.path().join(CRATE_FILE).exists())
    }
}

/// `PATH` with the toolchain running these tests first. Rustup's `cargo` proxy
/// looks for its toolchains under the HOME the harness replaces.
fn path_with_test_toolchain_first() -> String {
    let toolchain = Path::new(env!("CARGO"))
        .parent()
        .expect("the test toolchain's cargo has a parent directory")
        .to_path_buf();
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let paths = std::iter::once(toolchain).chain(std::env::split_paths(&inherited));
    std::env::join_paths(paths)
        .expect("PATH entries contain no separator")
        .into_string()
        .expect("PATH is UTF-8")
}

fn utf8(path: &Path) -> &str {
    path.to_str().expect("temporary paths are UTF-8")
}

#[test]
fn cargo_fetch_with_a_clean_verdict_succeeds() {
    if skip_or_fail_unreachable_registry(Registry::CratesIo, "cargo allow e2e") {
        return;
    }

    let server = MockServer::start();
    let verdict = mount_verdict_api(&server, VerdictBehavior::Allow);
    let project = CargoProject::new("cargo-allow");

    let output = project.fetch(&server);

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "a clean verdict should let the fetch succeed.\nstderr:\n{stderr}"
    );
    assert!(
        project.downloaded(),
        "cfg-if should be in Cargo's download cache.\nstderr:\n{stderr}"
    );
    assert!(
        verdict.calls() > 0,
        "the Verdict API should have received lookups from cscf.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains(CRATE_PURL),
        "cscf should report verifying cfg-if by pURL.\nstderr:\n{stderr}"
    );
}

#[test]
fn cargo_fetch_of_a_flagged_crate_downloads_nothing() {
    if skip_or_fail_unreachable_registry(Registry::CratesIo, "cargo block e2e") {
        return;
    }

    let server = MockServer::start();
    let crate_lookup = mount_verdict_api_denying(&server, CRATE_PURL);
    let project = CargoProject::new("cargo-block");

    let output = project.fetch(&server);

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "a blocked crate must fail the fetch.\nstderr:\n{stderr}"
    );
    assert!(
        crate_lookup.calls() > 0,
        "the Verdict API should have been asked about cfg-if.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("blocked") && stderr.contains(CRATE_PURL),
        "cscf should report blocking cfg-if by pURL.\nstderr:\n{stderr}"
    );
    assert!(
        !project.downloaded(),
        "cfg-if should not be downloaded when blocked.\nstderr:\n{stderr}"
    );
}

impl CargoProject {
    /// Run `cargo fetch` with `CARGO_HOME` set to the project's Cargo home, plus `extra_env`.
    fn fetch_with(&self, server: &MockServer, extra_env: &[(&str, &str)]) -> Output {
        let mut env = vec![("CARGO_HOME", utf8(&self.cargo_home))];
        env.extend_from_slice(extra_env);
        run_cscf_with_env(
            "cargo",
            &["fetch", "--manifest-path", utf8(&self.manifest)],
            &server.base_url(),
            self.home.path(),
            &env,
        )
        .expect("spawn cscf")
    }
}

#[test]
fn a_proxy_in_cargo_home_config_stops_the_run_before_cargo_starts() {
    let server = MockServer::start();
    let project = CargoProject::new("cargo-config-proxy");
    std::fs::create_dir_all(&project.cargo_home).expect("create CARGO_HOME");
    let config = project.cargo_home.join("config.toml");
    std::fs::write(
        &config,
        "[http]\nproxy = \"http://user:secret@corp.example:3128\"\n",
    )
    .expect("write config.toml");

    let output = project.fetch_with(&server, &[]);

    assert_stopped_before_the_package_manager(
        &output,
        &project.home,
        &format!("http.proxy in {}", config.display()),
    );
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("secret"),
        "cscf should not print the proxy's password"
    );
}

#[test]
fn cargo_http_proxy_in_the_environment_stops_the_run_before_cargo_starts() {
    let server = MockServer::start();
    let project = CargoProject::new("cargo-env-proxy");

    let output = project.fetch_with(&server, &[("CARGO_HTTP_PROXY", "http://corp.example:3128")]);

    assert_stopped_before_the_package_manager(&output, &project.home, "(CARGO_HTTP_PROXY)");
}

#[test]
fn a_proxy_in_gits_global_configuration_stops_the_run_before_cargo_starts() {
    if find_tool("git").is_none() {
        skip_or_fail_missing_tool("git", "cargo git proxy e2e");
        return;
    }
    let server = MockServer::start();
    let project = CargoProject::new("cargo-git-proxy");
    std::fs::write(
        project.home.path().join(".gitconfig"),
        "[http]\n\tproxy = http://corp.example:3128\n",
    )
    .expect("write .gitconfig");

    let output = project.fetch_with(&server, &[]);

    assert_stopped_before_the_package_manager(
        &output,
        &project.home,
        "http.proxy in git's global configuration",
    );
}

/// A git dependency over HTTPS, pinned to cfg-if's 1.0.0 tag, which needs no
/// crates.io dependency. With `net.git-fetch-with-cli`, as users with SSH keys
/// or Git credential helpers set, Cargo clones it with the git CLI.
const GIT_DEPENDENCY_MANIFEST: &str = r#"[package]
name = "cscf-e2e"
version = "0.1.0"
edition = "2021"

[workspace]

[dependencies]
cfg-if = { git = "https://github.com/rust-lang/cfg-if", tag = "1.0.0" }
"#;

/// Fetch the git dependency with the git CLI and `extra_env`, and check that it lands.
fn assert_git_dependency_fetches(label: &str, project_label: &str, extra_env: &[(&str, &str)]) {
    if find_tool("git").is_none() && skip_or_fail_missing_tool("git", label)
        || skip_or_fail_unreachable_registry(Registry::GitHub, label)
    {
        return;
    }

    let server = MockServer::start();
    mount_verdict_api(&server, VerdictBehavior::Allow);
    let project = CargoProject::new(project_label);
    std::fs::write(&project.manifest, GIT_DEPENDENCY_MANIFEST).expect("write Cargo.toml");
    let path = path_with_test_toolchain_first();
    let mut env = vec![
        ("PATH", path.as_str()),
        ("CARGO_NET_GIT_FETCH_WITH_CLI", "true"),
        ("GIT_SSH_COMMAND", "false"),
        ("GIT_TERMINAL_PROMPT", "0"),
    ];
    env.extend_from_slice(extra_env);

    let output = project.fetch_with(&server, &env);

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "git should clone the dependency through cscf over HTTPS.\nstderr:\n{stderr}"
    );
    let cloned = std::fs::read_dir(project.cargo_home.join("git").join("db"))
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| entry.file_name().to_string_lossy().starts_with("cfg-if-"));
    assert!(
        cloned,
        "cfg-if should be in Cargo's git database.\nstderr:\n{stderr}"
    );
}

#[test]
fn cargo_fetch_of_a_git_dependency_with_the_git_cli_succeeds() {
    assert_git_dependency_fetches("cargo git cli e2e", "cargo-git-cli", &[]);
}

#[test]
fn cargo_fetch_of_a_git_dependency_keeps_inherited_git_config_entries() {
    assert_git_dependency_fetches(
        "cargo git cli inherited config e2e",
        "cargo-git-cli-config",
        &[
            ("GIT_CONFIG_COUNT", "1"),
            ("GIT_CONFIG_KEY_0", "advice.detachedHead"),
            ("GIT_CONFIG_VALUE_0", "false"),
        ],
    );
}
