// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! End-to-end test: a secret in a command-line argument is never disclosed in
//! the cscf output or artifacts.

mod common;

use common::{
    IsolatedHome, Registry, VerdictBehavior, find_tool, mount_verdict_api, run_cscf,
    skip_or_fail_missing_tool, skip_or_fail_unreachable_registry,
};
use httpmock::MockServer;
use std::path::Path;

/// A fake, clearly-labelled secret. Not a real credential.
const FAKE_TOKEN: &str = "test-registry-token-do-not-log";

fn token_in_tree(dir: &Path, token: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if token_in_tree(&path, token) {
                return true;
            }
        } else if let Ok(contents) = std::fs::read(&path)
            && String::from_utf8_lossy(&contents).contains(token)
        {
            return true;
        }
    }
    false
}

#[test]
fn command_line_secrets_are_not_disclosed() {
    let pip = if find_tool("pip").is_some() {
        "pip"
    } else if find_tool("pip3").is_some() {
        "pip3"
    } else {
        skip_or_fail_missing_tool("pip", "credential-redaction e2e");
        return;
    };
    if skip_or_fail_unreachable_registry(Registry::PyPi, "credential-redaction e2e") {
        return;
    }

    let server = MockServer::start();
    let _verdict = mount_verdict_api(&server, VerdictBehavior::Allow);
    let home = IsolatedHome::new("cred-redaction");

    // Run with --debug (the verbose path that prints the run plan) and a
    // synthetic private-registry token embedded in an argument, exactly as a
    // user might pass `--extra-index-url https://user:TOKEN@host`.
    let token_arg = format!("https://user:{FAKE_TOKEN}@example.invalid/simple");
    let output = run_cscf(
        pip,
        &[
            "install",
            "--no-cache-dir",
            "--extra-index-url",
            &token_arg,
            "six",
        ],
        &server.base_url(),
        home.path(),
    )
    .expect("spawn cscf");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    // Confirm cscf ran (reached the --debug run plan) so a leak-free result
    // cannot be a vacuous pass from an early crash.
    assert!(
        stderr.contains("selected adapter") && stderr.contains(r#"manager="pip""#),
        "cscf did not reach the run plan.\nstderr:\n{stderr}"
    );

    assert!(
        !stdout.contains(FAKE_TOKEN),
        "the token leaked into stdout:\n{stdout}"
    );
    assert!(
        !stderr.contains(FAKE_TOKEN),
        "the token leaked into stderr (normal + --debug + summary + errors):\n{stderr}"
    );

    // HOME covers the per-session workspace.
    assert!(
        !token_in_tree(home.path(), FAKE_TOKEN),
        "the token leaked into a workspace/home artifact under {}",
        home.path().display()
    );
}
