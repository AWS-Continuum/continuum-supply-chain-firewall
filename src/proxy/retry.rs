// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Retry policy for transient upstream failures.
//!
//! Only GET/HEAD failures before a downstream response may retry; registry responses remain visible to package managers.

use std::time::Duration;

use hyper::{Method, StatusCode};

/// Default number of retries (attempts beyond the first).
const DEFAULT_MAX_RETRIES: u32 = 2;

/// Base backoff delay; attempt `n` waits `base * 4^n` before jitter.
const BASE_DELAY_MS: u64 = 100;

const MAX_DELAY: Duration = Duration::from_secs(5);

/// How to bound and pace upstream retries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Attempts beyond the first. `0` disables retries entirely.
    pub max_retries: u32,
    /// Base backoff delay for the exponential schedule.
    pub base_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: DEFAULT_MAX_RETRIES,
            base_delay: Duration::from_millis(BASE_DELAY_MS),
        }
    }
}

impl RetryPolicy {
    /// Resolves the retry count from the environment.
    pub fn from_env() -> Self {
        let max_retries = match std::env::var("CSCF_UPSTREAM_RETRIES") {
            Ok(value) => value.trim().parse::<u32>().unwrap_or(DEFAULT_MAX_RETRIES),
            Err(_) => DEFAULT_MAX_RETRIES,
        };
        Self {
            max_retries,
            ..Self::default()
        }
    }

    /// Returns whether a request method may be retried.
    pub fn method_is_retryable(&self, method: &Method) -> bool {
        self.max_retries > 0 && matches!(*method, Method::GET | Method::HEAD)
    }

    /// Returns capped exponential backoff with caller-provided full jitter.
    pub fn backoff(&self, attempt: u32, jitter_fraction: f64) -> Duration {
        let exponent = attempt.min(16); // guard against absurd shifts
        let scaled = self
            .base_delay
            .saturating_mul(4u32.saturating_pow(exponent));
        let capped = scaled.min(MAX_DELAY);
        let fraction = jitter_fraction.clamp(0.0, 1.0);
        capped.mul_f64(fraction)
    }
}

/// Returns whether a status is a transient proxy-upstream failure.
///
/// Deliberate registry responses, including throttling, are relayed unchanged.
pub fn status_is_retryable(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::REQUEST_TIMEOUT | StatusCode::BAD_GATEWAY | StatusCode::GATEWAY_TIMEOUT
    )
}

/// Returns a non-cryptographic jitter fraction in `[0, 1)`.
pub fn jitter_fraction() -> f64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    f64::from(nanos) / 1_000_000_000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_idempotent_methods_retry() {
        let policy = RetryPolicy::default();
        assert!(policy.method_is_retryable(&Method::GET));
        assert!(policy.method_is_retryable(&Method::HEAD));
        assert!(!policy.method_is_retryable(&Method::POST));
        assert!(!policy.method_is_retryable(&Method::PUT));
    }

    #[test]
    fn zero_retries_disables_all_retrying() {
        let policy = RetryPolicy {
            max_retries: 0,
            ..RetryPolicy::default()
        };
        assert!(!policy.method_is_retryable(&Method::GET));
    }

    #[test]
    fn backoff_grows_exponentially_and_caps() {
        let policy = RetryPolicy::default();
        assert_eq!(policy.backoff(0, 1.0), Duration::from_millis(100));
        assert_eq!(policy.backoff(1, 1.0), Duration::from_millis(400));
        assert_eq!(policy.backoff(2, 1.0), Duration::from_millis(1600));
        assert_eq!(policy.backoff(3, 1.0), MAX_DELAY);
        assert_eq!(policy.backoff(100, 1.0), MAX_DELAY);
    }

    #[test]
    fn full_jitter_scales_the_delay_down() {
        let policy = RetryPolicy::default();
        assert_eq!(policy.backoff(1, 0.0), Duration::ZERO);
        assert_eq!(policy.backoff(1, 0.5), Duration::from_millis(200));
        assert_eq!(policy.backoff(1, 2.0), Duration::from_millis(400));
        assert_eq!(policy.backoff(1, -1.0), Duration::ZERO);
    }

    #[test]
    fn only_allowlisted_statuses_retry() {
        assert!(status_is_retryable(StatusCode::REQUEST_TIMEOUT)); // 408
        assert!(status_is_retryable(StatusCode::BAD_GATEWAY)); // 502
        assert!(status_is_retryable(StatusCode::GATEWAY_TIMEOUT)); // 504
        assert!(!status_is_retryable(StatusCode::TOO_MANY_REQUESTS)); // 429
        assert!(!status_is_retryable(StatusCode::SERVICE_UNAVAILABLE)); // 503
        assert!(!status_is_retryable(StatusCode::INTERNAL_SERVER_ERROR));
        assert!(!status_is_retryable(StatusCode::NOT_IMPLEMENTED));
        assert!(!status_is_retryable(StatusCode::HTTP_VERSION_NOT_SUPPORTED));
        assert!(!status_is_retryable(StatusCode::OK));
        assert!(!status_is_retryable(StatusCode::NOT_FOUND));
        assert!(!status_is_retryable(StatusCode::UNAUTHORIZED));
    }

    #[test]
    fn jitter_fraction_is_in_range() {
        for _ in 0..100 {
            let f = jitter_fraction();
            assert!((0.0..1.0).contains(&f), "jitter out of range: {f}");
        }
    }
}
