// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Timeout policy for the inspection proxy.
//!
//! Environment overrides are read once at startup; zero disables an individual bound.

use std::time::Duration;

const CONNECT_READ_SECS: u64 = 30;

const TLS_HANDSHAKE_SECS: u64 = 30;

const UPSTREAM_TOTAL_SECS: u64 = 120;

const UPSTREAM_READ_SECS: u64 = 60;

const UPSTREAM_CONNECT_SECS: u64 = 30;

const KEEP_ALIVE_IDLE_SECS: u64 = 90;

const VERDICT_LOOKUP_SECS: u64 = 30;

/// Resolved timeout values for one proxy session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeouts {
    /// Reading the `CONNECT` preface.
    pub connect_read: Duration,
    /// Completing the client TLS handshake.
    pub tls_handshake: Duration,
    /// Total deadline to obtain a committed upstream response, across retries.
    pub upstream_total: Duration,
    /// Idle gap between bytes while streaming the upstream response body.
    pub upstream_read: Duration,
    /// Establishing the upstream connection.
    pub upstream_connect: Duration,
    /// Idle time between keep-alive requests.
    pub keep_alive_idle: Duration,
    /// A single verdict lookup.
    pub verdict_lookup: Duration,
}

impl Timeouts {
    /// Resolves timeout overrides from the environment.
    pub fn from_env() -> Self {
        Self {
            connect_read: resolve("CSCF_CONNECT_READ_TIMEOUT_SECS", CONNECT_READ_SECS),
            tls_handshake: resolve("CSCF_TLS_HANDSHAKE_TIMEOUT_SECS", TLS_HANDSHAKE_SECS),
            upstream_total: resolve("CSCF_UPSTREAM_TIMEOUT_SECS", UPSTREAM_TOTAL_SECS),
            upstream_read: resolve("CSCF_UPSTREAM_READ_TIMEOUT_SECS", UPSTREAM_READ_SECS),
            upstream_connect: resolve("CSCF_UPSTREAM_CONNECT_TIMEOUT_SECS", UPSTREAM_CONNECT_SECS),
            keep_alive_idle: resolve("CSCF_KEEP_ALIVE_TIMEOUT_SECS", KEEP_ALIVE_IDLE_SECS),
            verdict_lookup: resolve("CSCF_VERDICT_TIMEOUT_SECS", VERDICT_LOOKUP_SECS),
        }
    }

    /// Returns defaults without environment overrides.
    pub fn defaults() -> Self {
        Self {
            connect_read: Duration::from_secs(CONNECT_READ_SECS),
            tls_handshake: Duration::from_secs(TLS_HANDSHAKE_SECS),
            upstream_total: Duration::from_secs(UPSTREAM_TOTAL_SECS),
            upstream_read: Duration::from_secs(UPSTREAM_READ_SECS),
            upstream_connect: Duration::from_secs(UPSTREAM_CONNECT_SECS),
            keep_alive_idle: Duration::from_secs(KEEP_ALIVE_IDLE_SECS),
            verdict_lookup: Duration::from_secs(VERDICT_LOOKUP_SECS),
        }
    }
}

/// Converts zero to `None` for APIs with optional timeouts.
pub fn or_none(timeout: Duration) -> Option<Duration> {
    if timeout.is_zero() {
        None
    } else {
        Some(timeout)
    }
}

/// Resolves whole seconds from `key`, preserving the default on invalid input.
fn resolve(key: &str, default_secs: u64) -> Duration {
    match std::env::var(key) {
        Ok(value) => match value.trim().parse::<u64>() {
            Ok(secs) => Duration::from_secs(secs),
            Err(_) => Duration::from_secs(default_secs),
        },
        Err(_) => Duration::from_secs(default_secs),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_nonzero() {
        let t = Timeouts::defaults();
        for d in [
            t.connect_read,
            t.tls_handshake,
            t.upstream_total,
            t.upstream_read,
            t.upstream_connect,
            t.keep_alive_idle,
            t.verdict_lookup,
        ] {
            assert!(!d.is_zero(), "a default timeout must be enabled");
        }
    }

    #[test]
    fn zero_disables_via_or_none() {
        assert_eq!(or_none(Duration::from_secs(0)), None);
        assert_eq!(
            or_none(Duration::from_secs(5)),
            Some(Duration::from_secs(5))
        );
    }

    #[test]
    fn resolve_uses_default_when_unset() {
        assert_eq!(
            resolve("CSCF_DEFINITELY_UNSET_TIMEOUT_XYZ", 42),
            Duration::from_secs(42)
        );
    }
}
