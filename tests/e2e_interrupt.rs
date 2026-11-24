// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! End-to-end interruption tests: SIGTERM or Ctrl-C during a real `pip install`
//! stops pip, removes the run's CA from `~/.cscf`, and exits 128 + the signal.
#![cfg(unix)]

mod common;

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use continuum_supply_chain_firewall::runner::{INTERRUPTED_EXIT_CODE, TERMINATED_EXIT_CODE};
use httpmock::MockServer;
use rustix::process::{Pid, Signal, kill_process, kill_process_group, test_kill_process_group};

use common::{
    IsolatedHome, Registry, VerdictBehavior, cscf_command, find_tool, mount_verdict_api,
    skip_or_fail_missing_tool, skip_or_fail_unreachable_registry,
};

const DEADLINE: Duration = Duration::from_secs(60);

#[test]
fn sigterm_stops_pip_and_removes_the_ca() {
    interrupt_pip_install(
        "sigterm",
        |cscf| kill_process(cscf, Signal::TERM),
        TERMINATED_EXIT_CODE,
    );
}

#[test]
fn ctrl_c_stops_pip_and_removes_the_ca() {
    // A terminal sends Ctrl-C to its whole foreground process group.
    interrupt_pip_install(
        "ctrl-c",
        |cscf| kill_process_group(cscf, Signal::INT),
        INTERRUPTED_EXIT_CODE,
    );
}

fn pip_tool() -> Option<&'static str> {
    ["pip", "pip3"]
        .into_iter()
        .find(|tool| find_tool(tool).is_some())
}

/// Starts `cscf pip install six` with its verdict lookup stalled, sends
/// `interrupt` to cscf once pip is waiting on that lookup, then checks cscf's
/// exit code, that pip is gone, and that `~/.cscf` is empty.
fn interrupt_pip_install(
    scenario: &str,
    interrupt: impl FnOnce(Pid) -> rustix::io::Result<()>,
    expected_code: i32,
) {
    let Some(pip) = pip_tool() else {
        skip_or_fail_missing_tool("pip", scenario);
        return;
    };
    if skip_or_fail_unreachable_registry(Registry::PyPi, scenario) {
        return;
    }

    let server = MockServer::start();
    let verdict = mount_verdict_api(&server, VerdictBehavior::Stall);
    let home = IsolatedHome::new(scenario);
    let target = home.path().join("site");
    std::fs::create_dir_all(&target).expect("create pip target dir");
    let stderr_path = home.path().join("cscf-stderr.log");
    let stderr = std::fs::File::create(&stderr_path).expect("create cscf stderr log");

    let mut command = cscf_command(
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
        &[],
    );
    // A process group of its own lets the test signal cscf and pip together, as
    // a terminal does, and see afterwards whether either is still running.
    command
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr);
    let mut run = ProcessGroup(command.spawn().expect("spawn cscf"));
    let cscf = Pid::from_child(&run.0);

    let waiting = wait_for(|| verdict.calls() > 0 && !ca_files(home.path()).is_empty());
    assert!(
        waiting,
        "[{scenario}] pip never waited on a verdict with the CA in ~/.cscf.\nstderr:\n{}",
        read(&stderr_path)
    );

    interrupt(cscf).expect("signal cscf");
    let status = run.wait();

    let pip_running = test_kill_process_group(cscf).is_ok();
    let left_in_cscf_home = cscf_home_entries(home.path());
    eprintln!(
        "[{scenario}] cscf exited with {status}; pip still running: {pip_running}; \
         left in ~/.cscf: {left_in_cscf_home:?}"
    );
    assert!(
        status.code() == Some(expected_code) && !pip_running && left_in_cscf_home.is_empty(),
        "[{scenario}] cscf should wait for pip, remove its CA, and exit {expected_code}; \
         it exited with {status}, pip still running: {pip_running}, left in ~/.cscf: \
         {left_in_cscf_home:?}.\nstderr:\n{}",
        read(&stderr_path)
    );
}

/// The cscf child, whose whole process group is killed if the test fails.
struct ProcessGroup(Child);

impl ProcessGroup {
    fn wait(&mut self) -> ExitStatus {
        let mut status = None;
        let exited = wait_for(|| {
            status = self.0.try_wait().expect("poll cscf");
            status.is_some()
        });
        assert!(
            exited,
            "cscf did not exit within {DEADLINE:?} of the signal"
        );
        status.unwrap()
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        let _ = kill_process_group(Pid::from_child(&self.0), Signal::KILL);
        let _ = self.0.wait();
    }
}

fn wait_for(mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < DEADLINE {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// Paths of the per-run CA files under `home`'s `.cscf`.
fn ca_files(home: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(home.join(".cscf"))
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(|run| {
            std::fs::read_dir(run.path())
                .into_iter()
                .flatten()
                .flatten()
        })
        .map(|file| file.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("cscf-ca."))
        })
        .collect()
}

/// Everything under `home`'s `.cscf`, relative to it.
fn cscf_home_entries(home: &Path) -> Vec<PathBuf> {
    let root = home.join(".cscf");
    let mut entries = Vec::new();
    let mut pending = vec![root.clone()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory)
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path.clone());
            }
            entries.push(path.strip_prefix(&root).unwrap().to_path_buf());
        }
    }
    entries.sort();
    entries
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}
