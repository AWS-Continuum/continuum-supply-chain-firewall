// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Integration tests exercising the crate's public API — here, the CLI parser.

use continuum_supply_chain_firewall::cli::{Invocation, PkgRequest, parse};
use continuum_supply_chain_firewall::logging::LogLevel;

#[test]
fn parses_a_wrapped_install_command() {
    let inv = parse(["npm", "install", "express"].iter().map(|s| s.to_string())).unwrap();
    assert_eq!(
        inv,
        Invocation::Pkg(PkgRequest {
            tool: "npm".to_string(),
            args: vec!["install".to_string(), "express".to_string()],
            log_level: LogLevel::default(),
            forced_interception: None,
        })
    );
}

#[test]
fn help_and_version_are_recognised() {
    let help = parse(["--help"].iter().map(|s| s.to_string())).unwrap();
    assert_eq!(help, Invocation::Help);

    let version = parse(["--version"].iter().map(|s| s.to_string())).unwrap();
    assert_eq!(version, Invocation::Version);
}
