// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! End-to-end happy-path tests: a clean verdict lets a real install proceed.

mod common;

use httpmock::MockServer;

use common::{
    IsolatedHome, Registry, VerdictBehavior, find_tool, mount_verdict_api, run_cscf,
    run_cscf_with_env, skip_or_fail_missing_tool, skip_or_fail_unreachable_registry,
};

#[test]
fn ambient_no_proxy_does_not_bypass_inspection() {
    let pip = if find_tool("pip").is_some() {
        "pip"
    } else if find_tool("pip3").is_some() {
        "pip3"
    } else {
        skip_or_fail_missing_tool("pip", "no-proxy bypass regression");
        return;
    };
    if skip_or_fail_unreachable_registry(Registry::PyPi, "no-proxy bypass regression") {
        return;
    }

    let server = MockServer::start();
    let verdict = mount_verdict_api(&server, VerdictBehavior::Allow);
    let home = IsolatedHome::new("no-proxy");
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
        &server.base_url(),
        home.path(),
        // Hostile ambient exclusions in both spellings. If cscf passed them
        // through, they would send pip straight to PyPI, bypassing the proxy.
        &[("NO_PROXY", "*"), ("no_proxy", "*")],
    )
    .expect("spawn cscf");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        verdict.calls() > 0,
        "inspection must still occur despite NO_PROXY=*; the Verdict API received \
         no lookups, so the install bypassed cscf.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("pkg:pypi/six@"),
        "cscf should still verify six by pURL despite NO_PROXY=*.\nstderr:\n{stderr}"
    );
}

#[test]
fn pip_install_six_is_verified_and_succeeds() {
    let pip = if find_tool("pip").is_some() {
        "pip"
    } else if find_tool("pip3").is_some() {
        "pip3"
    } else {
        skip_or_fail_missing_tool("pip", "pip happy-path e2e");
        return;
    };
    if skip_or_fail_unreachable_registry(Registry::PyPi, "pip happy-path e2e") {
        return;
    }

    let server = MockServer::start();
    let verdict = mount_verdict_api(&server, VerdictBehavior::Allow);
    let home = IsolatedHome::new("pip");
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
        &server.base_url(),
        home.path(),
    )
    .expect("spawn cscf");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "cscf pip install should succeed on a clean verdict.\nstderr:\n{stderr}"
    );
    // six is pure-python and zero-dependency; its module lands directly in the
    // target directory.
    assert!(
        target.join("six.py").exists(),
        "six should be installed into the target dir.\nstderr:\n{stderr}"
    );
    assert!(
        verdict.calls() > 0,
        "the Verdict API should have received lookups from cscf.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("pkg:pypi/six@"),
        "cscf should report verifying six by pURL.\nstderr:\n{stderr}"
    );
}
