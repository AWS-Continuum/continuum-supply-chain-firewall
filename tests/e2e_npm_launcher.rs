// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! End-to-end test of the npm package's launcher, `npm/bin/cscf.js`: a SIGTERM
//! sent to the launcher reaches the executable it runs.
#![cfg(unix)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process, test_kill_process};

use common::{IsolatedHome, find_tool, skip_or_fail_missing_tool};

/// The launcher as the npm package ships it.
const LAUNCHER: &str = include_str!("../npm/bin/cscf.js");

#[test]
fn sigterm_to_the_launcher_reaches_cscf() {
    const TEST: &str = "npm-launcher-sigterm";
    let Some(node) = find_tool("node") else {
        skip_or_fail_missing_tool("node", TEST);
        return;
    };
    let package = IsolatedHome::new(TEST);
    let pid_file = package.path().join("cscf.pid");
    install_launcher(
        &node,
        package.path(),
        &format!(
            "#!/bin/sh\necho $$ > '{pid}.tmp' && mv '{pid}.tmp' '{pid}'\nexec sleep 300\n",
            pid = pid_file.display()
        ),
    );

    let mut launcher = Command::new(&node)
        .arg(package.path().join("bin/cscf.js"))
        .stdin(Stdio::null())
        .spawn()
        .expect("start the launcher");
    let Some(cscf) = wait_until(Duration::from_secs(30), || {
        std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|pid| pid.trim().parse().ok())
            .and_then(Pid::from_raw)
    }) else {
        let _ = launcher.kill();
        panic!("the stand-in for cscf never started");
    };

    // A supervisor stops a run by signaling the process it started, as
    // Python's Popen.terminate() and Node's ChildProcess.kill() do.
    kill_process(Pid::from_child(&launcher), Signal::TERM).expect("signal the launcher");
    let cscf_stopped =
        wait_until(Duration::from_secs(5), || test_kill_process(cscf).err()).is_some();
    if !cscf_stopped {
        let _ = kill_process(cscf, Signal::KILL);
    }
    let launcher_status = launcher.wait().expect("wait for the launcher");

    assert!(
        cscf_stopped,
        "cscf kept running after the launcher that started it got SIGTERM"
    );
    assert_eq!(
        launcher_status.signal(),
        Some(Signal::TERM.as_raw()),
        "the launcher should end by cscf's signal: {launcher_status:?}"
    );
}

/// Lays out an npm package in `package`: the launcher in `bin/` and `stand_in`
/// as its platform's bundled executable.
fn install_launcher(node: &Path, package: &Path, stand_in: &str) {
    let platform = Command::new(node)
        .args(["-p", "process.platform + '-' + process.arch"])
        .output()
        .expect("run node")
        .stdout;
    let vendor = package
        .join("vendor")
        .join(String::from_utf8_lossy(&platform).trim());
    std::fs::create_dir_all(&vendor).expect("create vendor dir");
    std::fs::create_dir_all(package.join("bin")).expect("create bin dir");
    std::fs::write(package.join("bin/cscf.js"), LAUNCHER).expect("write the launcher");
    let executable = vendor.join("cscf");
    std::fs::write(&executable, stand_in).expect("write the stand-in");
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755))
        .expect("make the stand-in executable");
}

fn wait_until<T>(timeout: Duration, mut ready: impl FnMut() -> Option<T>) -> Option<T> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if let Some(value) = ready() {
            return Some(value);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}
