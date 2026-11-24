// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! End-to-end tests: real `gem install` runs through the cscf TLS interception.

mod common;

use std::path::{Path, PathBuf};
use std::process::Output;

use httpmock::MockServer;

use common::{
    IsolatedHome, Registry, VerdictBehavior, find_tool, mount_verdict_api,
    mount_verdict_api_denying, run_cscf, skip_or_fail_missing_tool,
    skip_or_fail_unreachable_registry,
};

const GEM_NAME: &str = "rainbow";
const GEM_VERSION: &str = "3.1.1";
const GEM_PURL: &str = "pkg:gem/rainbow@3.1.1";

/// Whether the gem e2e should run; logs the reason (or fails under `CI`) if not.
fn gem_available(test: &str) -> bool {
    if find_tool("gem").is_none() {
        skip_or_fail_missing_tool("gem", test);
        return false;
    }
    !skip_or_fail_unreachable_registry(Registry::RubyGems, test)
}

struct GemInstall {
    home: IsolatedHome,
    install_dir: PathBuf,
}

impl GemInstall {
    fn new(label: &str) -> Self {
        let home = IsolatedHome::new(label);
        let install_dir = home.path().join("gems");
        Self { home, install_dir }
    }

    fn run(&self, server: &MockServer) -> Output {
        run_cscf(
            "gem",
            &[
                "install",
                GEM_NAME,
                "--version",
                GEM_VERSION,
                "--no-document",
                "--install-dir",
                utf8(&self.install_dir),
            ],
            &server.base_url(),
            self.home.path(),
        )
        .expect("spawn cscf")
    }

    fn installed(&self) -> bool {
        self.install_dir
            .join("specifications")
            .join(format!("{GEM_NAME}-{GEM_VERSION}.gemspec"))
            .exists()
    }
}

fn utf8(path: &Path) -> &str {
    path.to_str().expect("temporary paths are UTF-8")
}

#[test]
fn gem_install_with_a_clean_verdict_succeeds() {
    if !gem_available("gem allow e2e") {
        return;
    }

    let server = MockServer::start();
    let verdict = mount_verdict_api(&server, VerdictBehavior::Allow);
    let install = GemInstall::new("gem-allow");

    let output = install.run(&server);

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "a clean verdict should let the install succeed.\nstderr:\n{stderr}"
    );
    assert!(
        install.installed(),
        "rainbow should be installed in the install directory.\nstderr:\n{stderr}"
    );
    assert!(
        verdict.calls() > 0,
        "the Verdict API should have received lookups from cscf.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains(GEM_PURL),
        "cscf should report verifying rainbow by pURL.\nstderr:\n{stderr}"
    );
}

#[test]
fn gem_install_of_a_flagged_gem_installs_nothing() {
    if !gem_available("gem block e2e") {
        return;
    }

    let server = MockServer::start();
    let gem_lookup = mount_verdict_api_denying(&server, GEM_PURL);
    let install = GemInstall::new("gem-block");

    let output = install.run(&server);

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "a blocked gem must fail the install.\nstderr:\n{stderr}"
    );
    assert!(
        gem_lookup.calls() > 0,
        "the Verdict API should have been asked about rainbow.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("blocked") && stderr.contains(GEM_PURL),
        "cscf should report blocking rainbow by pURL.\nstderr:\n{stderr}"
    );
    assert!(
        !install.installed(),
        "rainbow should not be installed when blocked.\nstderr:\n{stderr}"
    );
}

#[test]
fn gem_install_keeps_the_users_gemrc() {
    if !gem_available("gem gemrc e2e") {
        return;
    }

    let server = MockServer::start();
    let _verdict = mount_verdict_api(&server, VerdictBehavior::Allow);
    let install = GemInstall::new("gem-gemrc");
    let gemrc = install.home.path().join(".gemrc");
    let settings = format!(
        "---\ninstall: --no-document --install-dir {}\n",
        utf8(&install.install_dir)
    );
    std::fs::write(&gemrc, &settings).expect("write ~/.gemrc");

    let output = run_cscf(
        "gem",
        &["install", GEM_NAME, "--version", GEM_VERSION],
        &server.base_url(),
        install.home.path(),
    )
    .expect("spawn cscf");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "the install should succeed.\nstderr:\n{stderr}"
    );
    assert!(
        install.installed(),
        "rainbow should be installed in the directory ~/.gemrc names.\nstderr:\n{stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&gemrc).expect("read ~/.gemrc"),
        settings,
        "~/.gemrc should be left as it was.\nstderr:\n{stderr}"
    );
}
