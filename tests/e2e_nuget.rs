// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! End-to-end tests: real `dotnet restore` runs through the cscf TLS
//! interception, on Linux, the only platform the NuGet adapter is registered on.
#![cfg(target_os = "linux")]

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use httpmock::MockServer;

use common::{
    IsolatedHome, Registry, VerdictBehavior, find_tool, mount_verdict_api,
    mount_verdict_api_denying, run_cscf_with_env, skip_or_fail_missing_tool,
    skip_or_fail_unreachable_registry,
};

const PACKAGE_ID: &str = "Newtonsoft.Json";
const PACKAGE_VERSION: &str = "13.0.3";
const PACKAGE_PURL: &str = "pkg:nuget/newtonsoft.json@13.0.3";
const SYSTEM_CA_BUNDLES: &[&str] = &[
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    "/etc/ssl/ca-bundle.pem",
];

/// Whether the dotnet e2e should run; logs the reason (or fails under `CI`) if not.
fn dotnet_available(test: &str) -> bool {
    if find_tool("dotnet").is_none() {
        skip_or_fail_missing_tool("dotnet", test);
        return false;
    }
    !skip_or_fail_unreachable_registry(Registry::NuGet, test)
}

struct DotnetProject {
    home: IsolatedHome,
    project_file: PathBuf,
    packages: PathBuf,
}

impl DotnetProject {
    fn new(label: &str) -> Self {
        let home = IsolatedHome::new(label);
        let project_dir = home.path().join("project");
        std::fs::create_dir_all(&project_dir).expect("create dotnet project dir");
        let project_file = project_dir.join("CscfE2e.csproj");
        std::fs::write(&project_file, project_xml()).expect("write the project file");
        let packages = home.path().join("nuget-packages");
        Self {
            home,
            project_file,
            packages,
        }
    }

    fn restore(&self, server: &MockServer, extra_env: &[(&str, &str)]) -> Output {
        let mut environment = vec![("DOTNET_CLI_TELEMETRY_OPTOUT", "1"), ("DOTNET_NOLOGO", "1")];
        environment.extend_from_slice(extra_env);
        run_cscf_with_env(
            "dotnet",
            &[
                "restore",
                utf8(&self.project_file),
                "--packages",
                utf8(&self.packages),
            ],
            &server.base_url(),
            self.home.path(),
            &environment,
        )
        .expect("spawn cscf")
    }

    fn downloaded(&self) -> bool {
        self.packages
            .join("newtonsoft.json")
            .join(PACKAGE_VERSION)
            .join(format!("newtonsoft.json.{PACKAGE_VERSION}.nupkg"))
            .exists()
    }
}

/// A class library on the installed SDK's own framework, so restore needs no
/// targeting pack beyond the one the SDK ships.
fn project_xml() -> String {
    format!(
        r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <TargetFramework>{}</TargetFramework>
  </PropertyGroup>
  <ItemGroup>
    <PackageReference Include="{PACKAGE_ID}" Version="{PACKAGE_VERSION}" />
  </ItemGroup>
</Project>
"#,
        sdk_target_framework()
    )
}

fn sdk_target_framework() -> String {
    let output = Command::new("dotnet")
        .arg("--version")
        .output()
        .expect("run dotnet --version");
    let version = String::from_utf8_lossy(&output.stdout);
    let major = version.trim().split('.').next().unwrap_or_default();
    format!("net{major}.0")
}

fn copy_of_the_system_ca_bundle(home: &Path) -> PathBuf {
    let system_bundle = SYSTEM_CA_BUNDLES
        .iter()
        .map(Path::new)
        .find(|path| path.is_file())
        .expect("the host has a system CA bundle");
    let copy = home.join("ca-bundle.pem");
    std::fs::copy(system_bundle, &copy).expect("copy the system CA bundle");
    copy
}

fn utf8(path: &Path) -> &str {
    path.to_str().expect("temporary paths are UTF-8")
}

fn assert_restored_and_verified(output: &Output, project: &DotnetProject, verdict_calls: usize) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "a clean verdict should let the restore succeed.\nstderr:\n{stderr}"
    );
    assert!(
        project.downloaded(),
        "Newtonsoft.Json should be in the packages folder.\nstderr:\n{stderr}"
    );
    assert!(
        verdict_calls > 0,
        "the Verdict API should have received lookups from cscf.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains(PACKAGE_PURL),
        "cscf should report verifying Newtonsoft.Json by pURL.\nstderr:\n{stderr}"
    );
}

#[test]
fn dotnet_restore_with_a_clean_verdict_succeeds() {
    if !dotnet_available("dotnet allow e2e") {
        return;
    }

    let server = MockServer::start();
    let verdict = mount_verdict_api(&server, VerdictBehavior::Allow);
    let project = DotnetProject::new("dotnet-allow");

    let output = project.restore(&server, &[]);

    assert_restored_and_verified(&output, &project, verdict.calls());
}

#[test]
fn dotnet_restore_with_ssl_cert_file_set_succeeds() {
    if !dotnet_available("dotnet allow e2e (SSL_CERT_FILE)") {
        return;
    }

    let server = MockServer::start();
    let verdict = mount_verdict_api(&server, VerdictBehavior::Allow);
    let project = DotnetProject::new("dotnet-ssl-cert-file");
    let ca_bundle = copy_of_the_system_ca_bundle(project.home.path());

    let output = project.restore(&server, &[("SSL_CERT_FILE", utf8(&ca_bundle))]);

    assert_restored_and_verified(&output, &project, verdict.calls());
}

#[test]
fn dotnet_restore_of_a_flagged_package_downloads_nothing() {
    if !dotnet_available("dotnet block e2e") {
        return;
    }

    let server = MockServer::start();
    let package_lookup = mount_verdict_api_denying(&server, PACKAGE_PURL);
    let project = DotnetProject::new("dotnet-block");

    let output = project.restore(&server, &[]);

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "a blocked package must fail the restore.\nstderr:\n{stderr}"
    );
    assert!(
        package_lookup.calls() > 0,
        "the Verdict API should have been asked about Newtonsoft.Json.\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("blocked") && stderr.contains(PACKAGE_PURL),
        "cscf should report blocking Newtonsoft.Json by pURL.\nstderr:\n{stderr}"
    );
    assert!(
        !project.downloaded(),
        "Newtonsoft.Json should not be downloaded when blocked.\nstderr:\n{stderr}"
    );
}
