// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! End-to-end test for the Go adapter: a real module download through the GOPROXY
//! facade is recognized as a `pkg:golang/...` pURL. Confirms the emitted version
//! keeps the module-proxy `v` prefix (`@v1.8.0`), the behavior the adapter chose
//! since the purl-spec golang definition gives no `v`-prefix guidance.

mod common;

use httpmock::MockServer;

use common::{
    IsolatedHome, Registry, VerdictBehavior, find_tool, mount_verdict_api, run_cscf_with_env,
    skip_or_fail_missing_tool, skip_or_fail_unreachable_registry,
};

#[test]
fn go_module_download_is_verified_and_keeps_the_v_prefix() {
    if find_tool("go").is_none() {
        skip_or_fail_missing_tool("go", "go happy-path e2e");
        return;
    }
    if skip_or_fail_unreachable_registry(Registry::Go, "go happy-path e2e") {
        return;
    }

    let server = MockServer::start();
    let verdict = mount_verdict_api(&server, VerdictBehavior::Allow);
    let home = IsolatedHome::new("go");

    // `go mod download <module>@<version>` fetches the resolved source archive
    // through the facade with no surrounding module context, so it exercises the
    // exact `/<module>/@v/<version>.zip` path the adapter recognizes. GOSUMDB=off
    // and GOFLAGS=-mod=mod are set via extra_env so the fetch is not gated on the
    // checksum database or a go.mod.
    let output = run_cscf_with_env(
        "go",
        &["mod", "download", "github.com/gorilla/mux@v1.8.0"],
        &server.base_url(),
        home.path(),
        &[("GOSUMDB", "off"), ("GOFLAGS", "-mod=mod")],
    )
    .expect("spawn cscf");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "cscf go mod download should succeed on a clean verdict.\nstderr:\n{stderr}"
    );
    assert!(
        verdict.calls() > 0,
        "the Verdict API should have received lookups from cscf.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("pkg:golang/github.com/gorilla/mux@v1.8.0"),
        "cscf should verify the module by pURL with the v-prefixed version.\nstderr:\n{stderr}"
    );
}

#[test]
fn go_malicious_module_is_blocked() {
    if find_tool("go").is_none() {
        skip_or_fail_missing_tool("go", "go block e2e");
        return;
    }
    if skip_or_fail_unreachable_registry(Registry::Go, "go block e2e") {
        return;
    }

    let server = MockServer::start();
    let verdict = mount_verdict_api(&server, VerdictBehavior::Deny);
    let home = IsolatedHome::new("go-block");

    let output = run_cscf_with_env(
        "go",
        &["mod", "download", "github.com/gorilla/mux@v1.8.0"],
        &server.base_url(),
        home.path(),
        &[("GOSUMDB", "off"), ("GOFLAGS", "-mod=mod")],
    )
    .expect("spawn cscf");

    let stderr = String::from_utf8_lossy(&output.stderr);
    // A malicious verdict → facade returns 410 → `go` fails to resolve → cscf
    // exits non-zero and reports the block.
    assert!(
        !output.status.success(),
        "a malicious module must fail the download.\nstderr:\n{stderr}"
    );
    assert!(
        verdict.calls() > 0,
        "the Verdict API should have been consulted.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("BLOCK") && stderr.contains("pkg:golang/github.com/gorilla/mux@v1.8.0"),
        "cscf should report blocking the module by pURL.\nstderr:\n{stderr}"
    );
}

#[test]
fn go_hostile_goproxy_env_cannot_bypass_the_facade() {
    if find_tool("go").is_none() {
        skip_or_fail_missing_tool("go", "go no-bypass e2e");
        return;
    }
    if skip_or_fail_unreachable_registry(Registry::Go, "go no-bypass e2e") {
        return;
    }

    let server = MockServer::start();
    let verdict = mount_verdict_api(&server, VerdictBehavior::Allow);
    let home = IsolatedHome::new("go-no-bypass");

    // Hostile ambient config that, without the adapter's overrides, would route
    // `go` around the facade: a `direct` fallback plus private/no-proxy globs.
    let output = run_cscf_with_env(
        "go",
        &["mod", "download", "github.com/gorilla/mux@v1.8.0"],
        &server.base_url(),
        home.path(),
        &[
            ("GOSUMDB", "off"),
            ("GOFLAGS", "-mod=mod"),
            ("GOPROXY", "https://proxy.golang.org,direct"),
            ("GONOPROXY", "*"),
            ("GOPRIVATE", "*"),
        ],
    )
    .expect("spawn cscf");

    let stderr = String::from_utf8_lossy(&output.stderr);
    // Inspection must still occur: the adapter's single-entry GOPROXY and cleared
    // GONOPROXY/GOPRIVATE win over the hostile ambient values.
    assert!(
        verdict.calls() > 0,
        "inspection must still occur despite hostile GOPROXY/GONOPROXY/GOPRIVATE; \
         the Verdict API received no lookups, so the install bypassed cscf.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("pkg:golang/github.com/gorilla/mux@v1.8.0"),
        "cscf should still verify the module despite hostile env.\nstderr:\n{stderr}"
    );
}

#[test]
fn go_download_completes_with_the_checksum_database_enabled() {
    if find_tool("go").is_none() {
        skip_or_fail_missing_tool("go", "go sumdb e2e");
        return;
    }
    if skip_or_fail_unreachable_registry(Registry::Go, "go sumdb e2e") {
        return;
    }

    let server = MockServer::start();
    let verdict = mount_verdict_api(&server, VerdictBehavior::Allow);
    let home = IsolatedHome::new("go-sumdb");

    // No GOSUMDB=off: the checksum database stays enabled, so `go` performs its
    // sumdb lookup through the facade's `/sumdb/...` relay.
    let output = run_cscf_with_env(
        "go",
        &["mod", "download", "github.com/gorilla/mux@v1.8.0"],
        &server.base_url(),
        home.path(),
        &[("GOFLAGS", "-mod=mod")],
    )
    .expect("spawn cscf");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "download with the checksum database enabled should succeed.\nstderr:\n{stderr}"
    );
    assert!(
        verdict.calls() > 0,
        "the Verdict API should have been consulted.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("pkg:golang/github.com/gorilla/mux@v1.8.0"),
        "cscf should verify the module by pURL.\nstderr:\n{stderr}"
    );
}
