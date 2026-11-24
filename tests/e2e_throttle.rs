// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! A 429 from the decision service is always retried; only after the last
//! attempt does the package install unverified. A small HTTP server stands in
//! for the service so each attempt is recorded.

mod common;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Output;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use common::{
    IsolatedHome, Registry, find_tool, run_cscf_with_env, skip_or_fail_missing_tool,
    skip_or_fail_unreachable_registry,
};

#[derive(Clone, Copy, Debug)]
enum Throttle {
    /// Every lookup gets a bare 429.
    Bare429,
    /// Every lookup gets a 429 carrying `x-amzn-errortype: ThrottlingException`.
    Modeled429,
    /// The first `n` attempts for each pURL get a bare 429, then ALLOW.
    ThenAllow(usize),
}

type Attempts = Arc<Mutex<Vec<(String, f64)>>>;

fn serve(scenario: Throttle) -> (String, Attempts) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let attempts: Attempts = Arc::new(Mutex::new(Vec::new()));
    let seen: Arc<Mutex<BTreeMap<String, usize>>> = Arc::default();
    let started = Instant::now();
    let log = Arc::clone(&attempts);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (log, seen) = (Arc::clone(&log), Arc::clone(&seen));
            std::thread::spawn(move || handle(stream, scenario, started, log, seen));
        }
    });
    (endpoint, attempts)
}

fn handle(
    mut stream: std::net::TcpStream,
    scenario: Throttle,
    started: Instant,
    log: Attempts,
    seen: Arc<Mutex<BTreeMap<String, usize>>>,
) {
    loop {
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        while !buf.ends_with(b"\r\n\r\n") {
            match stream.read(&mut byte) {
                Ok(1) => buf.push(byte[0]),
                _ => return,
            }
        }
        let head = String::from_utf8_lossy(&buf).to_string();
        let length = head
            .lines()
            .find_map(|l| {
                l.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
            })
            .unwrap_or(0);
        let mut body = vec![0u8; length];
        if stream.read_exact(&mut body).is_err() {
            return;
        }
        let body = String::from_utf8_lossy(&body).to_string();
        let purl = body
            .split("\"purl\":\"")
            .nth(1)
            .and_then(|r| r.split('"').next())
            .unwrap_or("?")
            .to_string();
        log.lock()
            .unwrap()
            .push((purl.clone(), started.elapsed().as_secs_f64()));
        let n = {
            let mut seen = seen.lock().unwrap();
            let n = seen.entry(purl).or_default();
            *n += 1;
            *n
        };
        let allow = matches!(scenario, Throttle::ThenAllow(k) if n > k);
        let response = if allow {
            let json = r#"{"decisionId":"dcn-ok","canonicalPurl":"pkg:generic/any@1","evaluatedAction":"ALLOW","enforcementAction":"ALLOW","enforcementMode":"NONE","reason":"NO_DENY_MATCH"}"#;
            format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{json}",
                json.len()
            )
        } else {
            let json = r#"{"message":"Too Many Requests"}"#;
            let extra = match scenario {
                Throttle::Modeled429 => "x-amzn-errortype: ThrottlingException\r\n",
                _ => "",
            };
            format!(
                "HTTP/1.1 429 Too Many Requests\r\ncontent-type: application/json\r\n{extra}content-length: {}\r\n\r\n{json}",
                json.len()
            )
        };
        if stream.write_all(response.as_bytes()).is_err() {
            return;
        }
    }
}

/// Attempts the stand-in service saw per pURL, and the finished run.
struct Run {
    output: Output,
    attempts: BTreeMap<String, usize>,
    installed: bool,
}

fn run(label: &str, scenario: Throttle) -> Option<Run> {
    if find_tool("npm").is_none() {
        skip_or_fail_missing_tool("npm", label);
        return None;
    }
    if skip_or_fail_unreachable_registry(Registry::Npm, label) {
        return None;
    }
    let (endpoint, attempts) = serve(scenario);
    let home = IsolatedHome::new(label);
    let prefix = home.path().join("project");
    std::fs::create_dir_all(&prefix).expect("create project dir");
    let cache = home.path().join("npm-cache");
    let output = run_cscf_with_env(
        "npm",
        &[
            "install",
            "--no-audit",
            "--no-fund",
            "--prefix",
            prefix.to_str().expect("UTF-8 path"),
            "--cache",
            cache.to_str().expect("UTF-8 path"),
            "is-odd",
        ],
        &endpoint,
        home.path(),
        &[],
    )
    .expect("spawn cscf");
    let mut per_purl: BTreeMap<String, usize> = BTreeMap::new();
    for (purl, _) in attempts.lock().unwrap().iter() {
        *per_purl.entry(purl.clone()).or_default() += 1;
    }
    Some(Run {
        output,
        attempts: per_purl,
        installed: prefix.join("node_modules/is-odd/package.json").exists(),
    })
}

fn assert_every_package_attempted(run: &Run, expected: usize) {
    assert_eq!(
        run.attempts.len(),
        2,
        "is-odd and is-number are looked up: {:?}",
        run.attempts
    );
    for (purl, count) in &run.attempts {
        assert_eq!(*count, expected, "{purl} attempts");
    }
}

fn assert_installed_unverified(run: &Run) {
    let stderr = String::from_utf8_lossy(&run.output.stderr);
    assert_eq!(run.output.status.code(), Some(3), "stderr:\n{stderr}");
    assert!(run.installed, "the package installs once retries are spent");
    assert!(stderr.contains("WITHOUT a verdict"), "stderr:\n{stderr}");
}

#[test]
fn a_bare_429_is_retried_before_the_package_installs_unverified() {
    let Some(run) = run("throttle-bare-429", Throttle::Bare429) else {
        return;
    };
    assert_every_package_attempted(&run, 5);
    assert_installed_unverified(&run);
}

#[test]
fn a_modeled_throttling_429_is_retried_before_the_package_installs_unverified() {
    let Some(run) = run("throttle-modeled-429", Throttle::Modeled429) else {
        return;
    };
    assert_every_package_attempted(&run, 5);
    assert_installed_unverified(&run);
}

#[test]
fn a_429_that_clears_within_the_retries_is_verified_normally() {
    let Some(run) = run("throttle-then-allow", Throttle::ThenAllow(2)) else {
        return;
    };
    assert_every_package_attempted(&run, 3);
    let stderr = String::from_utf8_lossy(&run.output.stderr);
    assert_eq!(run.output.status.code(), Some(0), "stderr:\n{stderr}");
    assert!(run.installed);
    assert!(!stderr.contains("WITHOUT a verdict"), "stderr:\n{stderr}");
}
