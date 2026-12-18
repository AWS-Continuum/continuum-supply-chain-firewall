// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! End-to-end tests: real `npm` installs through the cscf TLS interception.

use std::path::{Path, PathBuf};
use std::process::Output;

use httpmock::MockServer;

use crate::common::{
    IsolatedHome, Registry, VerdictBehavior, assert_stopped_before_the_package_manager,
    decision_api_enabled, find_tool, mount_verdict_api, mount_verdict_api_denying, run_cscf,
    run_cscf_live, run_cscf_with_env, skip_or_fail_missing_tool, skip_or_fail_unreachable_registry,
};

const EXPRESS: &str = "express@4.21.2";
const EXPRESS_PURL: &str = "pkg:npm/express@4.21.2";
const SEMVER: &str = "semver@7.6.3";
const SEMVER_PURL: &str = "pkg:npm/semver@7.6.3";
// The canary is installed straight from its tarball URL, and cscf answers
// that download with a 403 before the request reaches the registry.
const CANARY_TARBALL: &str =
    "https://registry.npmjs.org/flare-npm-canary/-/flare-npm-canary-1.0.0.tgz";
// A CodeArtifact-style base path; cscf blocks it before npmjs would 404.
const CANARY_TARBALL_UNDER_BASE_PATH: &str =
    "https://registry.npmjs.org/npm/private-npm/flare-npm-canary/-/flare-npm-canary-1.0.0.tgz";
const CANARY_PURL: &str = "pkg:npm/flare-npm-canary@1.0.0";
const CANARY_DENY_REASON: &str = "MALICIOUS_PACKAGE";
const GIT_DEPENDENCY: &str = "git+https://github.com/jonschlinkert/is-odd.git#3.0.1";
const GIT_DEPENDENCY_REGISTRY_PURL: &str = "pkg:npm/is-number@6.0.0";
// Without this, npm retries a failed HTTPS clone over SSH and a developer's key hides the failure.
const NO_SSH: (&str, &str) = ("GIT_SSH_COMMAND", "false");

/// Whether the npm e2e should run; logs the reason (or fails under `CI`) if not.
fn npm_available(test: &str) -> bool {
    if find_tool("npm").is_none() {
        skip_or_fail_missing_tool("npm", test);
        return false;
    }
    !skip_or_fail_unreachable_registry(Registry::Npm, test)
}

struct NpmProject {
    home: IsolatedHome,
    prefix: PathBuf,
    cache: PathBuf,
}

impl NpmProject {
    fn new(label: &str) -> Self {
        let home = IsolatedHome::new(label);
        let prefix = home.path().join("project");
        std::fs::create_dir_all(&prefix).expect("create npm project dir");
        // On Windows npm derives its cache from the user profile, not HOME, so
        // the isolated HOME alone would leave npm on the developer's warm cache.
        let cache = home.path().join("npm-cache");
        Self {
            home,
            prefix,
            cache,
        }
    }

    fn install_args<'a>(&'a self, package: &'a str) -> [&'a str; 10] {
        [
            "install",
            // npm 12 refuses tarball-URL and git specs by default; npm 10 ignores these.
            "--allow-remote=all",
            "--allow-git=all",
            "--no-audit",
            "--no-fund",
            "--prefix",
            utf8(&self.prefix),
            "--cache",
            utf8(&self.cache),
            package,
        ]
    }

    /// [`Self::install_args`] without lifecycle scripts, which would see real AWS credentials.
    fn live_install_args<'a>(&'a self, package: &'a str) -> Vec<&'a str> {
        let mut args = self.install_args(package).to_vec();
        args.push("--ignore-scripts");
        args
    }

    fn npx_args<'a>(&'a self, command: &[&'a str]) -> Vec<&'a str> {
        let mut args = vec!["--yes", "--cache", utf8(&self.cache)];
        args.extend_from_slice(command);
        args
    }

    fn fetched_by_npx(&self, package: &str) -> bool {
        std::fs::read_dir(self.cache.join("_npx"))
            .into_iter()
            .flatten()
            .flatten()
            .any(|run| run.path().join("node_modules").join(package).exists())
    }

    fn installed(&self, package: &str) -> bool {
        self.prefix
            .join("node_modules")
            .join(package)
            .join("package.json")
            .exists()
    }
}

fn utf8(path: &Path) -> &str {
    path.to_str().expect("temporary paths are UTF-8")
}

fn assert_canary_blocked(output: &Output, project: &NpmProject) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "the canary install must fail.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("blocked")
            && stderr
                .lines()
                .any(|line| line.contains(CANARY_PURL) && line.contains(CANARY_DENY_REASON)),
        "cscf should report the block with the canary's pURL and the deny reason.\nstderr:\n{stderr}"
    );
    assert!(
        !project.installed("flare-npm-canary"),
        "the canary must not be installed.\nstderr:\n{stderr}"
    );
}

#[test]
fn npm_install_with_a_clean_verdict_succeeds() {
    if !npm_available("npm allow e2e") {
        return;
    }

    let server = MockServer::start();
    let verdict = mount_verdict_api(&server, VerdictBehavior::Allow);
    let project = NpmProject::new("npm-allow");

    let output = run_cscf(
        "npm",
        &project.install_args(EXPRESS),
        &server.base_url(),
        project.home.path(),
    )
    .expect("spawn cscf");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "a clean verdict should let the install succeed.\nstderr:\n{stderr}"
    );
    assert!(
        project.installed("express"),
        "express should be installed under node_modules.\nstderr:\n{stderr}"
    );
    assert!(
        verdict.calls() > 0,
        "the Verdict API should have received lookups from cscf.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains(EXPRESS_PURL),
        "cscf should report verifying express by pURL.\nstderr:\n{stderr}"
    );
}

#[test]
fn npm_install_of_a_malicious_package_is_blocked() {
    if !npm_available("npm block e2e") {
        return;
    }

    let server = MockServer::start();
    let canary_lookup = mount_verdict_api_denying(&server, CANARY_PURL);
    let project = NpmProject::new("npm-block");

    let output = run_cscf(
        "npm",
        &project.install_args(CANARY_TARBALL),
        &server.base_url(),
        project.home.path(),
    )
    .expect("spawn cscf");

    assert!(
        canary_lookup.calls() > 0,
        "the Verdict API should have been asked about the canary.\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_canary_blocked(&output, &project);
}

#[test]
fn npm_install_through_a_registry_base_path_is_blocked() {
    if !npm_available("npm registry base path block e2e") {
        return;
    }

    let server = MockServer::start();
    let canary_lookup = mount_verdict_api_denying(&server, CANARY_PURL);
    let project = NpmProject::new("npm-base-path-block");

    let output = run_cscf(
        "npm",
        &project.install_args(CANARY_TARBALL_UNDER_BASE_PATH),
        &server.base_url(),
        project.home.path(),
    )
    .expect("spawn cscf");

    assert!(
        canary_lookup.calls() > 0,
        "the Verdict API should have been asked about the canary.\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_canary_blocked(&output, &project);
}

#[test]
fn npm_install_of_a_flagged_registry_package_installs_nothing() {
    if !npm_available("npm registry block e2e") {
        return;
    }

    let server = MockServer::start();
    let express_lookup = mount_verdict_api_denying(&server, EXPRESS_PURL);
    let project = NpmProject::new("npm-registry-block");

    let output = run_cscf(
        "npm",
        &project.install_args(EXPRESS),
        &server.base_url(),
        project.home.path(),
    )
    .expect("spawn cscf");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "a blocked package must fail the install.\nstderr:\n{stderr}"
    );
    assert!(
        express_lookup.calls() > 0,
        "the Verdict API should have been asked about express.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("blocked") && stderr.contains(EXPRESS_PURL),
        "cscf should report blocking express by pURL.\nstderr:\n{stderr}"
    );
    assert!(
        !project.installed("express"),
        "express should not be installed when blocked.\nstderr:\n{stderr}"
    );
}

#[test]
fn decision_api_blocks_the_malicious_canary() {
    let test = "npm Decision API block e2e";
    if !decision_api_enabled(test) || !npm_available(test) {
        return;
    }

    let project = NpmProject::new("npm-decision-api-block");

    let output = run_cscf_live(
        "npm",
        &project.live_install_args(CANARY_TARBALL),
        project.home.path(),
    )
    .expect("spawn cscf");

    assert_canary_blocked(&output, &project);
}

#[test]
fn decision_api_allows_express() {
    let test = "npm Decision API allow e2e";
    if !decision_api_enabled(test) || !npm_available(test) {
        return;
    }

    let project = NpmProject::new("npm-decision-api-allow");

    let output = run_cscf_live(
        "npm",
        &project.live_install_args(EXPRESS),
        project.home.path(),
    )
    .expect("spawn cscf");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "express should install.\nstderr:\n{stderr}"
    );
    assert!(
        project.installed("express"),
        "express should be installed under node_modules.\nstderr:\n{stderr}"
    );
    // A failed lookup fails open, so a successful install alone does not prove
    // the Decision API answered.
    assert!(
        !stderr.contains("WITHOUT a verdict"),
        "every package should have a Decision API verdict.\nstderr:\n{stderr}"
    );
}

#[test]
fn a_proxy_in_the_user_npmrc_stops_the_run_before_npm_starts() {
    if find_tool("npm").is_none() {
        skip_or_fail_missing_tool("npm", "npm configured proxy e2e");
        return;
    }
    let server = MockServer::start();
    let project = NpmProject::new("npm-npmrc-proxy");
    let npmrc = project.home.path().join(".npmrc");
    std::fs::write(&npmrc, "https-proxy=http://user:secret@corp.example:3128\n")
        .expect("write .npmrc");

    let output = run_cscf(
        "npm",
        &project.install_args(EXPRESS),
        &server.base_url(),
        project.home.path(),
    )
    .expect("spawn cscf");

    assert_stopped_before_the_package_manager(
        &output,
        &project.home,
        &format!("https-proxy in {}", npmrc.display()),
    );
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("secret"),
        "cscf should not print the proxy's password"
    );
}

#[test]
fn npx_runs_a_package_with_a_clean_verdict() {
    if !npm_available("npx allow e2e") {
        return;
    }

    let server = MockServer::start();
    let verdict = mount_verdict_api(&server, VerdictBehavior::Allow);
    let project = NpmProject::new("npx-allow");

    let output = run_cscf(
        "npx",
        &project.npx_args(&[SEMVER, "1.2.3"]),
        &server.base_url(),
        project.home.path(),
    )
    .expect("spawn cscf");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "a clean verdict should let npx run the package.\nstderr:\n{stderr}"
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "1.2.3");
    assert!(
        verdict.calls() > 0 && stderr.contains(SEMVER_PURL),
        "cscf should report verifying semver by pURL.\nstderr:\n{stderr}"
    );
}

#[test]
fn npx_of_a_flagged_registry_package_is_blocked() {
    if !npm_available("npx block e2e") {
        return;
    }

    let server = MockServer::start();
    let semver_lookup = mount_verdict_api_denying(&server, SEMVER_PURL);
    let project = NpmProject::new("npx-block");

    let output = run_cscf(
        "npx",
        &project.npx_args(&[SEMVER, "1.2.3"]),
        &server.base_url(),
        project.home.path(),
    )
    .expect("spawn cscf");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && semver_lookup.calls() > 0,
        "npx must fail once semver is denied.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("blocked") && stderr.contains(SEMVER_PURL),
        "cscf should report blocking semver by pURL.\nstderr:\n{stderr}"
    );
    assert!(
        output.stdout.is_empty() && !project.fetched_by_npx("semver"),
        "npx must not unpack or run semver.\nstderr:\n{stderr}"
    );
}

#[test]
fn a_proxy_in_the_user_npmrc_stops_npx_before_it_starts() {
    if find_tool("npx").is_none() {
        skip_or_fail_missing_tool("npx", "npx configured proxy e2e");
        return;
    }
    let server = MockServer::start();
    let project = NpmProject::new("npx-npmrc-proxy");
    let npmrc = project.home.path().join(".npmrc");
    std::fs::write(&npmrc, "https-proxy=http://corp.example:3128\n").expect("write .npmrc");

    let output = run_cscf(
        "npx",
        &project.npx_args(&[SEMVER, "1.2.3"]),
        &server.base_url(),
        project.home.path(),
    )
    .expect("spawn cscf");

    assert_stopped_before_the_package_manager(
        &output,
        &project.home,
        &format!("https-proxy in {}", npmrc.display()),
    );
}

/// Install npm's git dependency over HTTPS with `extra_env` and check it lands.
fn assert_git_dependency_installs(label: &str, extra_env: &[(&str, &str)]) {
    if !npm_available(label)
        || find_tool("git").is_none() && skip_or_fail_missing_tool("git", label)
        || skip_or_fail_unreachable_registry(Registry::GitHub, label)
    {
        return;
    }

    let server = MockServer::start();
    mount_verdict_api(&server, VerdictBehavior::Allow);
    let project = NpmProject::new(label);

    let output = run_cscf_with_env(
        "npm",
        &project.install_args(GIT_DEPENDENCY),
        &server.base_url(),
        project.home.path(),
        extra_env,
    )
    .expect("spawn cscf");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "a git dependency should install over HTTPS through cscf.\nstderr:\n{stderr}"
    );
    assert!(
        project.installed("is-odd"),
        "is-odd should be installed under node_modules.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains(GIT_DEPENDENCY_REGISTRY_PURL),
        "cscf should report verifying the git dependency's registry dependency.\nstderr:\n{stderr}"
    );
}

#[test]
fn npm_installs_a_git_dependency_over_https() {
    assert_git_dependency_installs("npm-git-dependency", &[NO_SSH]);
}

#[test]
fn npm_installs_a_git_dependency_with_inherited_git_config_entries() {
    assert_git_dependency_installs(
        "npm-git-dependency-inherited-config",
        &[
            NO_SSH,
            ("GIT_CONFIG_COUNT", "1"),
            ("GIT_CONFIG_KEY_0", "advice.detachedHead"),
            ("GIT_CONFIG_VALUE_0", "false"),
        ],
    );
}

/// A self-signed certificate in PEM, standing in for a corporate CA.
fn corporate_ca_pem() -> String {
    rcgen::generate_simple_self_signed(vec!["corporate-ca.example".to_string()])
        .expect("generate a test CA")
        .cert
        .pem()
}

/// Installs the canary with `npmrc` as the user's npmrc, and checks that npm
/// still trusted cscf's proxy, so cscf saw and blocked the download.
fn assert_canary_blocked_with_user_npmrc(label: &str, npmrc: &str) {
    assert_canary_blocked_with_user_npmrc_and_env(label, npmrc, &[]);
}

/// Like [`assert_canary_blocked_with_user_npmrc`], with `extra_env` set for cscf.
fn assert_canary_blocked_with_user_npmrc_and_env(
    label: &str,
    npmrc: &str,
    extra_env: &[(&str, &str)],
) {
    let server = MockServer::start();
    let canary_lookup = mount_verdict_api_denying(&server, CANARY_PURL);
    let project = NpmProject::new(label);
    std::fs::write(project.home.path().join(".npmrc"), npmrc).expect("write .npmrc");

    let output = run_cscf_with_env(
        "npm",
        &project.install_args(CANARY_TARBALL),
        &server.base_url(),
        project.home.path(),
        extra_env,
    )
    .expect("spawn cscf");

    assert!(
        canary_lookup.calls() > 0,
        "the Verdict API should have been asked about the canary.\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_canary_blocked(&output, &project);
}

#[test]
fn a_cafile_in_the_user_npmrc_keeps_npm_trusting_cscf() {
    if !npm_available("npm npmrc cafile e2e") {
        return;
    }
    let ca = IsolatedHome::new("npm-npmrc-cafile-ca");
    let cafile = ca.path().join("corporate-ca.pem");
    std::fs::write(&cafile, corporate_ca_pem()).expect("write the CA file");
    assert_canary_blocked_with_user_npmrc(
        "npm-npmrc-cafile",
        &format!("cafile={}\n", utf8(&cafile)),
    );
}

#[test]
fn an_inline_ca_in_the_user_npmrc_keeps_npm_trusting_cscf() {
    if !npm_available("npm npmrc ca e2e") {
        return;
    }
    let pem = corporate_ca_pem().lines().collect::<Vec<_>>().join("\\n");
    assert_canary_blocked_with_user_npmrc("npm-npmrc-ca", &format!("ca=\"{pem}\"\n"));
}

/// Installs the canary with `npmrc` as the user's npmrc, and checks that cscf
/// named its `noproxy` and stopped before npm started.
fn assert_noproxy_in_the_user_npmrc_stops_npm(label: &str, npmrc_contents: &str) {
    let server = MockServer::start();
    let project = NpmProject::new(label);
    let npmrc = project.home.path().join(".npmrc");
    std::fs::write(&npmrc, npmrc_contents).expect("write .npmrc");

    let output = run_cscf(
        "npm",
        &project.install_args(CANARY_TARBALL),
        &server.base_url(),
        project.home.path(),
    )
    .expect("spawn cscf");

    assert_stopped_before_the_package_manager(
        &output,
        &project.home,
        &format!("noproxy in {}", npmrc.display()),
    );
}

#[test]
fn noproxy_with_strict_ssl_off_in_the_user_npmrc_stops_the_run_before_npm_starts() {
    if find_tool("npm").is_none() {
        skip_or_fail_missing_tool("npm", "npm npmrc noproxy e2e");
        return;
    }
    assert_noproxy_in_the_user_npmrc_stops_npm(
        "npm-npmrc-noproxy",
        "noproxy=registry.npmjs.org\nstrict-ssl=false\n",
    );
}

#[test]
fn noproxy_with_an_empty_strict_ssl_in_the_user_npmrc_stops_the_run_before_npm_starts() {
    // npm turns certificate checks off for an empty strict-ssl, yet lists it as true.
    if find_tool("npm").is_none() {
        skip_or_fail_missing_tool("npm", "npm npmrc noproxy empty strict-ssl e2e");
        return;
    }
    assert_noproxy_in_the_user_npmrc_stops_npm(
        "npm-npmrc-noproxy-empty-strict-ssl",
        "noproxy=registry.npmjs.org\nstrict-ssl=\n",
    );
}

#[test]
fn noproxy_with_strict_ssl_off_in_the_environment_stops_the_run_before_npm_starts() {
    if find_tool("npm").is_none() {
        skip_or_fail_missing_tool("npm", "npm environment noproxy e2e");
        return;
    }
    let server = MockServer::start();
    let project = NpmProject::new("npm-env-noproxy");

    let output = run_cscf_with_env(
        "npm",
        &project.install_args(CANARY_TARBALL),
        &server.base_url(),
        project.home.path(),
        &[
            ("npm_config_noproxy", "registry.npmjs.org"),
            ("npm_config_strict_ssl", "false"),
        ],
    )
    .expect("spawn cscf");

    assert_stopped_before_the_package_manager(
        &output,
        &project.home,
        "noproxy from an npm_config_ environment variable",
    );
}

#[test]
fn no_proxy_with_strict_ssl_off_still_sends_npm_through_cscf() {
    if !npm_available("npm NO_PROXY with strict-ssl off e2e") {
        return;
    }
    assert_canary_blocked_with_user_npmrc_and_env(
        "npm-no-proxy-strict-ssl-off",
        "strict-ssl=false\n",
        &[("NO_PROXY", "registry.npmjs.org")],
    );
}
