// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! End-to-end test: with no AWS Region, cscf stops before the package manager
//! starts and names where to fix it.

mod common;

use common::{
    IsolatedHome, assert_stopped_before_the_package_manager, run_cscf_with_aws_config_file,
};

#[test]
fn a_missing_region_stops_the_run_before_the_package_manager_starts() {
    let home = IsolatedHome::new("no-region");
    let config_file = home.path().join("aws-config");
    std::fs::write(&config_file, "[default]\n").expect("write the AWS config file");

    let output =
        run_cscf_with_aws_config_file("npm", &["install", "express"], &config_file, home.path())
            .expect("spawn cscf");

    assert_stopped_before_the_package_manager(&output, &home, "Set AWS_REGION");
}
