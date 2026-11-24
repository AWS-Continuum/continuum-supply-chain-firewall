// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! End-to-end fail-open tests: an unavailable verdict (unreachable / 500 / 404)
//! still installs, reported unverified, and the run exits
//! `UNVERIFIED_EXIT_CODE`. An audit-mode denial installs and exits 0. Missing
//! AWS credentials fail closed instead: the package is blocked. With
//! `CSCF_FAIL_CLOSED` set, an unavailable verdict blocks the package too.

mod common;

use continuum_supply_chain_firewall::session::UNVERIFIED_EXIT_CODE;
use httpmock::MockServer;

use common::{
    IsolatedHome, Registry, VerdictBehavior, find_tool, mount_verdict_api, run_cscf,
    run_cscf_with_env, run_cscf_without_credentials, skip_or_fail_missing_tool,
    skip_or_fail_unreachable_registry,
};

fn pip_tool() -> Option<&'static str> {
    if find_tool("pip").is_some() {
        Some("pip")
    } else if find_tool("pip3").is_some() {
        Some("pip3")
    } else {
        None
    }
}

/// Run `cscf pip install six` against `verdict_endpoint`, assert six
/// landed on disk, and return the run's exit code and stderr.
///
/// `scenario` labels the isolated HOME so concurrent tests do not collide.
fn pip_install_six(pip: &str, verdict_endpoint: &str, scenario: &str) -> (Option<i32>, String) {
    let home = IsolatedHome::new(scenario);
    let target = home.path().join("site");
    std::fs::create_dir_all(&target).expect("create pip target dir");

    let output = run_cscf(
        pip,
        &[
            "install",
            "--no-cache-dir",
            "--target",
            target.to_str().unwrap(),
            "six",
        ],
        verdict_endpoint,
        home.path(),
    )
    .expect("spawn cscf");

    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        target.join("six.py").exists(),
        "[{scenario}] six should be installed.\nstderr:\n{stderr}"
    );
    (output.status.code(), stderr)
}

/// Assert the fail-open contract: the install still succeeded, cscf
/// reported six as installed without a verdict, and the run exited
/// `UNVERIFIED_EXIT_CODE` so a script can tell it was not fully verified.
fn assert_pip_install_fails_open(pip: &str, verdict_endpoint: &str, scenario: &str) {
    let (code, stderr) = pip_install_six(pip, verdict_endpoint, scenario);
    assert_eq!(
        code,
        Some(i32::from(UNVERIFIED_EXIT_CODE)),
        "[{scenario}] an unverified install should exit {UNVERIFIED_EXIT_CODE}.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("installed WITHOUT a verdict"),
        "[{scenario}] cscf should report the install as unverified.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("pkg:pypi/six@"),
        "[{scenario}] the unverified report should name six by pURL.\nstderr:\n{stderr}"
    );
}

#[test]
fn unreachable_verdict_api_fails_open() {
    let Some(pip) = pip_tool() else {
        skip_or_fail_missing_tool("pip", "fail-open (unreachable) e2e");
        return;
    };
    if skip_or_fail_unreachable_registry(Registry::PyPi, "fail-open (unreachable) e2e") {
        return;
    }
    // Nothing listens on reserved port 1, so the connection is refused.
    assert_pip_install_fails_open(pip, "http://127.0.0.1:1", "unreachable");
}

#[test]
fn server_error_verdict_api_fails_open() {
    let Some(pip) = pip_tool() else {
        skip_or_fail_missing_tool("pip", "fail-open (500) e2e");
        return;
    };
    if skip_or_fail_unreachable_registry(Registry::PyPi, "fail-open (500) e2e") {
        return;
    }
    let server = MockServer::start();
    let _verdict = mount_verdict_api(&server, VerdictBehavior::ServerError);
    assert_pip_install_fails_open(pip, &server.base_url(), "server-error");
}

#[test]
fn not_found_verdict_api_fails_open() {
    let Some(pip) = pip_tool() else {
        skip_or_fail_missing_tool("pip", "fail-open (404) e2e");
        return;
    };
    if skip_or_fail_unreachable_registry(Registry::PyPi, "fail-open (404) e2e") {
        return;
    }
    let server = MockServer::start();
    let _verdict = mount_verdict_api(&server, VerdictBehavior::NotFound);
    assert_pip_install_fails_open(pip, &server.base_url(), "not-found");
}

#[test]
fn unreachable_verdict_api_fails_closed_with_cscf_fail_closed() {
    let Some(pip) = pip_tool() else {
        skip_or_fail_missing_tool("pip", "fail-closed (CSCF_FAIL_CLOSED) e2e");
        return;
    };
    if skip_or_fail_unreachable_registry(Registry::PyPi, "fail-closed (CSCF_FAIL_CLOSED) e2e") {
        return;
    }
    let home = IsolatedHome::new("fail-closed");
    let target = home.path().join("site");
    std::fs::create_dir_all(&target).expect("create pip target dir");

    let output = run_cscf_with_env(
        pip,
        &[
            "install",
            "--no-cache-dir",
            "--target",
            target.to_str().unwrap(),
            "six",
        ],
        "http://127.0.0.1:1",
        home.path(),
        &[("CSCF_FAIL_CLOSED", "1")],
    )
    .expect("spawn cscf");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "a package without a verdict should fail the run.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("blocked") && stderr.contains("pkg:pypi/six@"),
        "cscf should report blocking six by pURL.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("no verdict available"),
        "the block should say there was no verdict.\nstderr:\n{stderr}"
    );
    assert!(
        !target.join("six.py").exists(),
        "six should not be installed.\nstderr:\n{stderr}"
    );
}

#[test]
fn missing_credentials_fail_closed() {
    let Some(pip) = pip_tool() else {
        skip_or_fail_missing_tool("pip", "fail-closed (no credentials) e2e");
        return;
    };
    if skip_or_fail_unreachable_registry(Registry::PyPi, "fail-closed (no credentials) e2e") {
        return;
    }
    let server = MockServer::start();
    let verdict = mount_verdict_api(&server, VerdictBehavior::Allow);
    let home = IsolatedHome::new("no-credentials");
    let target = home.path().join("site");
    std::fs::create_dir_all(&target).expect("create pip target dir");

    let output = run_cscf_without_credentials(
        pip,
        &[
            "install",
            "--no-cache-dir",
            "--target",
            target.to_str().unwrap(),
            "six",
        ],
        &server.base_url(),
        home.path(),
    )
    .expect("spawn cscf");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "a run without credentials should fail.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("blocked") && stderr.contains("pkg:pypi/six@"),
        "cscf should report blocking six by pURL.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("could not authenticate the request"),
        "the block should say the lookup couldn't be authenticated.\nstderr:\n{stderr}"
    );
    assert!(
        !target.join("six.py").exists(),
        "six should not be installed.\nstderr:\n{stderr}"
    );
    assert_eq!(
        verdict.calls(),
        0,
        "an unsigned lookup should never reach the service.\nstderr:\n{stderr}"
    );
}

#[test]
fn audit_mode_denial_installs_and_exits_zero() {
    let Some(pip) = pip_tool() else {
        skip_or_fail_missing_tool("pip", "audit-mode e2e");
        return;
    };
    if skip_or_fail_unreachable_registry(Registry::PyPi, "audit-mode e2e") {
        return;
    }
    // Nothing is denied in audit mode, so the run is clean, but every package
    // the policy would deny is reported.
    let server = MockServer::start();
    let _verdict = mount_verdict_api(&server, VerdictBehavior::AuditDeny);
    let (code, stderr) = pip_install_six(pip, &server.base_url(), "audit-deny");
    assert_eq!(
        code,
        Some(0),
        "an audit-mode denial should exit 0.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("would be blocked once policy is enforced"),
        "cscf should report the audit-mode denial.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("pkg:pypi/six@") && stderr.contains("POLICY_RULE_MATCHED"),
        "the audit report should name six by pURL and the policy reason.\nstderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("WITHOUT a verdict"),
        "an audit-mode decision is a verdict, not an unverified install.\nstderr:\n{stderr}"
    );
}
