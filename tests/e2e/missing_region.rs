// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! End-to-end tests: with no AWS Region, a command that downloads no package
//! runs, and an install blocks every package and names where to fix it.

use std::path::Path;
use std::process::Output;

use crate::common::{
    IsolatedHome, Registry, find_tool, run_cscf_with_aws_config_file, skip_or_fail_missing_tool,
    skip_or_fail_unreachable_registry,
};

fn npm_without_a_region(home: &IsolatedHome, args: &[&str]) -> Output {
    let config_file = home.path().join("aws-config");
    std::fs::write(&config_file, "[default]\n").expect("write the AWS config file");
    run_cscf_with_aws_config_file("npm", args, &config_file, home.path()).expect("spawn cscf")
}

fn utf8(path: &Path) -> &str {
    path.to_str().expect("UTF-8 path")
}

#[test]
fn a_command_that_downloads_no_package_runs_without_a_region() {
    if find_tool("npm").is_none() {
        skip_or_fail_missing_tool("npm", "no-region npm --version e2e");
        return;
    }
    let home = IsolatedHome::new("no-region-version");

    let output = npm_without_a_region(&home, &["--version"]);

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr:\n{stderr}");
    assert!(!output.stdout.is_empty(), "npm should print its version");
}

#[test]
fn an_install_without_a_region_blocks_the_package() {
    if find_tool("npm").is_none() {
        skip_or_fail_missing_tool("npm", "no-region npm install e2e");
        return;
    }
    if skip_or_fail_unreachable_registry(Registry::Npm, "no-region npm install e2e") {
        return;
    }
    let home = IsolatedHome::new("no-region-install");
    let prefix = home.path().join("project");
    let cache = home.path().join("npm-cache");
    std::fs::create_dir_all(&prefix).expect("create npm project dir");

    let output = npm_without_a_region(
        &home,
        &[
            "install",
            "--no-audit",
            "--no-fund",
            "--prefix",
            utf8(&prefix),
            "--cache",
            utf8(&cache),
            "express@4.21.2",
        ],
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "stderr:\n{stderr}");
    assert!(
        stderr.contains("blocked") && stderr.contains("Set AWS_REGION"),
        "cscf should block the package and say what to fix.\nstderr:\n{stderr}"
    );
    assert!(
        !prefix.join("node_modules/express").exists(),
        "express should not be installed.\nstderr:\n{stderr}"
    );
}
