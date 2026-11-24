// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! End-to-end tests: real `pip install` runs through the cscf TLS interception.

mod common;

use httpmock::MockServer;

use common::{
    IsolatedHome, Registry, VerdictBehavior, assert_stopped_before_the_package_manager, find_tool,
    mount_verdict_api, mount_verdict_api_denying, run_cscf, run_cscf_with_env,
    skip_or_fail_missing_tool, skip_or_fail_unreachable_registry,
};

const PACKAGE_SPEC: &str = "six==1.17.0";
const PACKAGE_PURL: &str = "pkg:pypi/six@1.17.0";
const GIT_REQUIREMENT: &str = "git+https://github.com/benjaminp/six.git@1.17.0";
const NO_SSH: (&str, &str) = ("GIT_SSH_COMMAND", "false");

#[test]
fn pip_install_of_a_flagged_package_installs_nothing() {
    let pip = if find_tool("pip").is_some() {
        "pip"
    } else if find_tool("pip3").is_some() {
        "pip3"
    } else {
        skip_or_fail_missing_tool("pip", "pip block e2e");
        return;
    };
    if skip_or_fail_unreachable_registry(Registry::PyPi, "pip block e2e") {
        return;
    }

    let server = MockServer::start();
    let package_lookup = mount_verdict_api_denying(&server, PACKAGE_PURL);
    let home = IsolatedHome::new("pip-block");
    let target = home.path().join("site");
    std::fs::create_dir_all(&target).expect("create pip target dir");

    let output = run_cscf(
        pip,
        &[
            "install",
            "--no-cache-dir",
            "--target",
            target.to_str().unwrap(),
            PACKAGE_SPEC,
        ],
        &server.base_url(),
        home.path(),
    )
    .expect("spawn cscf");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "a blocked package must fail the install.\nstderr:\n{stderr}"
    );
    assert!(
        package_lookup.calls() > 0,
        "the Verdict API should have been asked about six.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("blocked") && stderr.contains(PACKAGE_PURL),
        "cscf should report blocking six by pURL.\nstderr:\n{stderr}"
    );
    assert!(
        !target.join("six.py").exists(),
        "six should not be installed when blocked.\nstderr:\n{stderr}"
    );
}

/// The pip on PATH, or `None` after skipping (or failing under `CI`).
fn pip_tool(test: &str) -> Option<&'static str> {
    ["pip", "pip3"]
        .into_iter()
        .find(|pip| find_tool(pip).is_some())
        .or_else(|| {
            skip_or_fail_missing_tool("pip", test);
            None
        })
}

#[test]
fn a_proxy_in_pips_configuration_stops_the_run_before_pip_starts() {
    let Some(pip) = pip_tool("pip configured proxy e2e") else {
        return;
    };
    let server = MockServer::start();
    let home = IsolatedHome::new("pip-config-proxy");
    let config = home.path().join("pip.conf");
    std::fs::write(
        &config,
        "[global]\nproxy = http://user:secret@corp.example:3128\n",
    )
    .expect("write pip.conf");

    let output = run_cscf_with_env(
        pip,
        &["install", PACKAGE_SPEC],
        &server.base_url(),
        home.path(),
        &[("PIP_CONFIG_FILE", config.to_str().expect("UTF-8 path"))],
    )
    .expect("spawn cscf");

    assert_stopped_before_the_package_manager(
        &output,
        &home,
        "proxy in the [global] section of pip's configuration",
    );
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("secret"),
        "cscf should not print the proxy's password"
    );
}

/// Install pip's git requirement over HTTPS with `extra_env` and check it lands.
fn assert_git_requirement_installs(label: &str, extra_env: &[(&str, &str)]) {
    let Some(pip) = pip_tool(label) else {
        return;
    };
    if find_tool("git").is_none() && skip_or_fail_missing_tool("git", label)
        || skip_or_fail_unreachable_registry(Registry::GitHub, label)
        || skip_or_fail_unreachable_registry(Registry::PyPi, label)
    {
        return;
    }

    let server = MockServer::start();
    mount_verdict_api(&server, VerdictBehavior::Allow);
    let home = IsolatedHome::new(label);
    let target = home.path().join("site");
    std::fs::create_dir_all(&target).expect("create pip target dir");

    let output = run_cscf_with_env(
        pip,
        &[
            "install",
            "--no-cache-dir",
            "--target",
            target.to_str().unwrap(),
            GIT_REQUIREMENT,
        ],
        &server.base_url(),
        home.path(),
        extra_env,
    )
    .expect("spawn cscf");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "a git requirement should install over HTTPS through cscf.\nstderr:\n{stderr}"
    );
    assert!(
        target.join("six.py").exists(),
        "six should be installed from its git repository.\nstderr:\n{stderr}"
    );
}

#[test]
fn pip_installs_a_git_requirement_over_https() {
    assert_git_requirement_installs("pip-git-requirement", &[NO_SSH]);
}

#[test]
fn pip_installs_a_git_requirement_with_inherited_git_config_entries() {
    assert_git_requirement_installs(
        "pip-git-requirement-inherited-config",
        &[
            NO_SSH,
            ("GIT_CONFIG_COUNT", "1"),
            ("GIT_CONFIG_KEY_0", "advice.detachedHead"),
            ("GIT_CONFIG_VALUE_0", "false"),
        ],
    );
}
