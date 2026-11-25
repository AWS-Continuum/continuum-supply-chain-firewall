// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! End-to-end tests: a real `mvn` resolve through the cscf TLS interception.
//!
//! The harness clears the child environment, so `JAVA_HOME` is unset unless a
//! test passes it. That is the stock setup on many hosts (macOS `/usr/bin/java`
//! included) and must work without it.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use httpmock::MockServer;

use common::{
    IsolatedHome, Registry, VerdictBehavior, find_tool, mount_verdict_api,
    mount_verdict_api_counting, run_cscf_with_env, skip_or_fail_missing_tool,
    skip_or_fail_unreachable_registry,
};

const ARTIFACT: &str = "org.apache.commons:commons-text:1.12.0";
const ARTIFACT_PURL: &str = "pkg:maven/org.apache.commons/commons-text@1.12.0";

/// Whether the Maven e2e should run; logs the reason (or fails under `CI`) if not.
fn maven_available(test: &str) -> bool {
    if find_tool("mvn").is_none() {
        skip_or_fail_missing_tool("mvn", test);
        return false;
    }
    !skip_or_fail_unreachable_registry(Registry::MavenCentral, test)
}

fn resolve_artifact(
    server: &MockServer,
    home: &IsolatedHome,
    extra_env: &[(&str, &str)],
) -> std::process::Output {
    let artifact = format!("-Dartifact={ARTIFACT}");
    // The JVM takes user.home from the OS account, not $HOME, so the isolated
    // HOME alone would leave Maven on the developer's warm ~/.m2 repository.
    let local_repository = format!(
        "-Dmaven.repo.local={}",
        local_repository(home.path()).display()
    );
    run_cscf_with_env(
        "mvn",
        &["-B", "-ntp", "dependency:get", &artifact, &local_repository],
        &server.base_url(),
        home.path(),
        extra_env,
    )
    .expect("spawn cscf")
}

fn local_repository(home: &Path) -> PathBuf {
    home.join("m2-repository")
}

fn resolved_jar(home: &Path) -> PathBuf {
    local_repository(home).join("org/apache/commons/commons-text/1.12.0/commons-text-1.12.0.jar")
}

fn java_home_on_path() -> Option<String> {
    let output = Command::new("java")
        .args(["-XshowSettings:properties", "-version"])
        .output()
        .ok()?;
    String::from_utf8_lossy(&output.stderr)
        .lines()
        .find_map(|line| line.trim().strip_prefix("java.home = ").map(str::to_string))
}

#[test]
fn mvn_resolve_without_java_home_is_verified_and_succeeds() {
    if !maven_available("maven happy-path e2e (no JAVA_HOME)") {
        return;
    }

    let server = MockServer::start();
    let verdict = mount_verdict_api(&server, VerdictBehavior::Allow);
    let home = IsolatedHome::new("mvn-no-java-home");

    let output = resolve_artifact(&server, &home, &[]);

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "cscf mvn should succeed on a clean verdict without JAVA_HOME.\nstderr:\n{stderr}"
    );
    assert!(
        resolved_jar(home.path()).exists(),
        "commons-text should be in the local repository.\nstderr:\n{stderr}"
    );
    assert!(
        verdict.calls() > 0,
        "the Verdict API should have received lookups from cscf.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains(ARTIFACT_PURL),
        "cscf should report verifying commons-text by pURL.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("Maven's installation settings (conf/settings.xml) don't apply"),
        "cscf should warn that the installation's settings don't apply.\nstderr:\n{stderr}"
    );
}

#[test]
fn mvn_resolve_looks_each_artifact_up_once() {
    if !maven_available("maven one lookup per artifact e2e") {
        return;
    }

    // Maven fetches commons-text's .pom and then its .jar; both name one pURL.
    let server = MockServer::start();
    let artifact_lookups = mount_verdict_api_counting(&server, ARTIFACT_PURL);
    let home = IsolatedHome::new("mvn-one-lookup");

    let output = resolve_artifact(&server, &home, &[]);

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && resolved_jar(home.path()).exists(),
        "cscf mvn should resolve commons-text on a clean verdict.\nstderr:\n{stderr}"
    );
    assert_eq!(
        artifact_lookups.calls(),
        1,
        "commons-text should be looked up once.\nstderr:\n{stderr}"
    );
}

#[test]
fn mvn_resolve_with_java_home_is_verified_and_succeeds() {
    if !maven_available("maven happy-path e2e (JAVA_HOME)") {
        return;
    }
    let java_home = java_home_on_path().expect("the java on PATH should report java.home");

    let server = MockServer::start();
    let verdict = mount_verdict_api(&server, VerdictBehavior::Allow);
    let home = IsolatedHome::new("mvn-java-home");

    let output = resolve_artifact(&server, &home, &[("JAVA_HOME", &java_home)]);

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "cscf mvn should succeed on a clean verdict with JAVA_HOME.\nstderr:\n{stderr}"
    );
    assert!(
        resolved_jar(home.path()).exists(),
        "commons-text should be in the local repository.\nstderr:\n{stderr}"
    );
    assert!(
        verdict.calls() > 0 && stderr.contains(ARTIFACT_PURL),
        "cscf should report verifying commons-text by pURL.\nstderr:\n{stderr}"
    );
}

#[test]
fn mvn_resolve_of_a_malicious_artifact_is_blocked() {
    if !maven_available("maven block e2e") {
        return;
    }

    let server = MockServer::start();
    let verdict = mount_verdict_api(&server, VerdictBehavior::Deny);
    let home = IsolatedHome::new("mvn-block");

    let output = resolve_artifact(&server, &home, &[]);

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        verdict.calls() > 0,
        "the Verdict API should have received lookups from cscf.\nstderr:\n{stderr}"
    );
    assert!(
        !output.status.success(),
        "cscf should exit non-zero when an artifact is blocked.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("blocked")
            && stderr.contains("MALICIOUS_PACKAGE")
            && stderr.contains("pkg:maven/"),
        "cscf should report a malicious Maven block by pURL.\nstderr:\n{stderr}"
    );
    assert!(
        !resolved_jar(home.path()).exists(),
        "commons-text should not be resolved when blocked.\nstderr:\n{stderr}"
    );
}

/// JDKs to cover beyond the ambient one: `label=JAVA_HOME` entries separated by
/// `;`. Lets one run span both `cacerts` formats, since a single host usually
/// ships only one JDK.
const E2E_JDKS_ENV: &str = "CSCF_E2E_JDKS";

/// The JDKs to resolve under, as `(label, java_home)`. Falls back to the JDK the
/// ambient `java` reports, so the test is meaningful with no configuration.
fn jdks_under_test() -> Vec<(String, String)> {
    if let Ok(list) = std::env::var(E2E_JDKS_ENV) {
        return list
            .split(';')
            .filter_map(|entry| {
                let (label, java_home) = entry.trim().split_once('=')?;
                Some((label.trim().to_string(), java_home.trim().to_string()))
            })
            .collect();
    }
    java_home_on_path()
        .map(|java_home| vec![("ambient".to_string(), java_home)])
        .unwrap_or_default()
}

/// The format of a JDK's `cacerts`, by signature: JKS starts with `FEEDFEED`,
/// and anything else here is the PKCS12 that JDK 18+ ships.
fn cacerts_format(java_home: &str) -> &'static str {
    let cacerts = Path::new(java_home).join("lib/security/cacerts");
    match std::fs::read(&cacerts) {
        Ok(bytes) if bytes.starts_with(&[0xFE, 0xED, 0xFE, 0xED]) => "JKS",
        Ok(_) => "PKCS12",
        Err(_) => "unreadable",
    }
}

#[test]
fn mvn_resolve_succeeds_on_every_jdk_trust_store_format() {
    let test = "maven trust-store-format e2e";
    if !maven_available(test) {
        return;
    }
    let jdks = jdks_under_test();
    if jdks.is_empty() {
        skip_or_fail_missing_tool(
            &format!("a JDK (JAVA_HOME, `java`, or {E2E_JDKS_ENV})"),
            test,
        );
        return;
    }

    let mut failures = Vec::new();
    let mut formats_covered = Vec::new();
    for (label, java_home) in &jdks {
        let format = cacerts_format(java_home);
        let home = IsolatedHome::new(&format!("mvn-{label}"));
        let server = MockServer::start();
        let verdict = mount_verdict_api(&server, VerdictBehavior::Allow);

        let output = resolve_artifact(&server, &home, &[("JAVA_HOME", java_home)]);
        let stderr = String::from_utf8_lossy(&output.stderr);

        // One line per JDK so a failure names the JDK and its store format.
        if !output.status.success() {
            failures.push(format!(
                "{label} ({format}): mvn exited with {}",
                output.status
            ));
        } else if !resolved_jar(home.path()).exists() {
            failures.push(format!("{label} ({format}): the artifact was not resolved"));
        } else if verdict.calls() == 0 {
            failures.push(format!(
                "{label} ({format}): the Verdict API received no lookups"
            ));
        } else if !stderr.contains(ARTIFACT_PURL) {
            failures.push(format!(
                "{label} ({format}): cscf did not report {ARTIFACT_PURL}"
            ));
        } else {
            eprintln!("JDK {label} ({format}) resolved through cscf");
            formats_covered.push(format);
        }
    }

    assert!(
        failures.is_empty(),
        "mvn failed on {} of {} JDKs:\n{}",
        failures.len(),
        jdks.len(),
        failures.join("\n")
    );
    eprintln!("cacerts formats covered: {formats_covered:?}");
}
