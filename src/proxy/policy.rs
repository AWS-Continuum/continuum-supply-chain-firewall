// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! The verdict-backed package policy.
//!
//! Bridges the proxy engine's [`ArtifactPolicy`]
//! to the verdict layer's [`VerdictProvider`]. Package-manager adapters already
//! return an exact external [`Purl`], so this policy stays independent of every
//! package-manager format and transport.

use std::time::Duration;

use crate::proxy::engine::{ArtifactPolicy, Decision};
use crate::purl::Purl;
use crate::verdict::{Verdict, VerdictError, VerdictProvider};

/// How the policy treats a package it could not get a verdict for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnknownAction {
    /// Allow the install to proceed, while reporting that it was not verified.
    FailOpen,
    /// Block the install when no definitive verdict is available.
    FailClosed,
}

impl UnknownAction {
    /// Reads `CSCF_FAIL_CLOSED`: unset, empty, `0`, `false`, `no` and `off` fail
    /// open, and any other value fails closed.
    pub fn from_env() -> Self {
        Self::from_setting(std::env::var("CSCF_FAIL_CLOSED").ok().as_deref())
    }

    fn from_setting(value: Option<&str>) -> Self {
        let off = value.is_none_or(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "" | "0" | "false" | "no" | "off"
            )
        });
        if off {
            Self::FailOpen
        } else {
            Self::FailClosed
        }
    }
}

/// An [`ArtifactPolicy`] that blocks pURLs a [`VerdictProvider`] flags as
/// malicious.
#[derive(Debug)]
pub struct VerdictPolicy<P: VerdictProvider> {
    provider: P,
    on_unknown: UnknownAction,
    /// How to treat an authentication failure (`VerdictError::Unauthenticated`).
    ///
    /// Kept separate from [`on_unknown`](Self::on_unknown): an auth failure is a
    /// systemic misconfiguration (missing/expired credentials, rejected
    /// authorizer), not a per-package "no verdict". Treating it as unknown would
    /// let `FailOpen` silently allow *every* package once credentials break —
    /// disabling protection wholesale — so this defaults to
    /// [`UnknownAction::FailClosed`].
    on_unauthenticated: UnknownAction,
    /// Maximum time to wait for one verdict lookup. On expiry the lookup is
    /// treated as unavailable and routed through [`UnknownAction`] — so a slow
    /// verdict service fails open (allow, reported unverified) by default rather
    /// than stalling the install. `None` waits indefinitely.
    lookup_timeout: Option<Duration>,
}

impl<P: VerdictProvider> VerdictPolicy<P> {
    /// Build a policy backed by `provider` with no lookup timeout.
    ///
    /// Authentication failures fail closed by default; use
    /// [`on_unauthenticated`](Self::on_unauthenticated) to override.
    pub fn new(provider: P, on_unknown: UnknownAction) -> Self {
        Self {
            provider,
            on_unknown,
            on_unauthenticated: UnknownAction::FailClosed,
            lookup_timeout: None,
        }
    }

    /// Build a policy that treats a verdict lookup exceeding `timeout` as
    /// unavailable (routed through `on_unknown`). A zero `timeout` disables the
    /// bound, matching the proxy's "0 = disabled" convention.
    ///
    /// Authentication failures fail closed by default; use
    /// [`on_unauthenticated`](Self::on_unauthenticated) to override.
    pub fn with_timeout(provider: P, on_unknown: UnknownAction, timeout: Duration) -> Self {
        Self {
            provider,
            on_unknown,
            on_unauthenticated: UnknownAction::FailClosed,
            lookup_timeout: if timeout.is_zero() {
                None
            } else {
                Some(timeout)
            },
        }
    }

    /// Set how authentication failures are treated, overriding the fail-closed
    /// default. Exists so a policy source (including a future downloaded policy)
    /// can configure auth handling independently of `on_unknown`.
    pub fn on_unauthenticated(mut self, action: UnknownAction) -> Self {
        self.on_unauthenticated = action;
        self
    }

    fn decide_from_verdict(&self, result: Result<Verdict, VerdictError>) -> Decision {
        match result {
            Ok(Verdict::Deny { reason }) => Decision::Block { reason },
            Ok(Verdict::Allow) => Decision::Allow,
            Ok(Verdict::AuditDeny { reason }) => Decision::AllowAudited { reason },
            Err(error @ VerdictError::Unauthenticated(_)) => {
                self.act(self.on_unauthenticated, &error.to_string())
            }
            Err(error) => self.act(self.on_unknown, &error.to_string()),
        }
    }

    /// Apply an [`UnknownAction`] to a package with no definitive verdict.
    fn act(&self, action: UnknownAction, reason: &str) -> Decision {
        match action {
            UnknownAction::FailOpen => Decision::AllowUnverified {
                reason: reason.to_string(),
            },
            UnknownAction::FailClosed => Decision::Block {
                reason: format!("no verdict available ({reason})"),
            },
        }
    }
}

impl<P: VerdictProvider> ArtifactPolicy for VerdictPolicy<P> {
    async fn decide(&self, purl: &Purl) -> Decision {
        let lookup = self.provider.verdict(purl);
        match self.lookup_timeout {
            None => self.decide_from_verdict(lookup.await),
            Some(limit) => match tokio::time::timeout(limit, lookup).await {
                Ok(result) => self.decide_from_verdict(result),
                // A lookup that overran is a transient unknown, not an auth failure.
                Err(_elapsed) => self.act(
                    self.on_unknown,
                    &format!("verdict lookup timed out after {}s", limit.as_secs()),
                ),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A scripted provider that records the pURL it receives.
    struct StubProvider {
        result: Mutex<Option<Result<Verdict, VerdictError>>>,
        seen: Mutex<Option<String>>,
    }

    impl StubProvider {
        fn new(result: Result<Verdict, VerdictError>) -> Self {
            Self {
                result: Mutex::new(Some(result)),
                seen: Mutex::new(None),
            }
        }
    }

    impl VerdictProvider for StubProvider {
        async fn verdict(&self, purl: &Purl) -> Result<Verdict, VerdictError> {
            *self.seen.lock().unwrap() = Some(purl.as_str().to_string());
            self.result
                .lock()
                .unwrap()
                .take()
                .expect("verdict called once")
        }
    }

    fn purl() -> Purl {
        Purl::from_raw("pkg:npm/evil@1.0.0")
    }

    #[tokio::test]
    async fn deny_blocks_with_the_provider_reason() {
        let policy = VerdictPolicy::new(
            StubProvider::new(Ok(Verdict::Deny {
                reason: "flagged malicious by the verdict service: GHSA-x".to_string(),
            })),
            UnknownAction::FailOpen,
        );
        assert_eq!(
            policy.decide(&purl()).await,
            Decision::Block {
                reason: "flagged malicious by the verdict service: GHSA-x".to_string()
            }
        );
    }

    #[tokio::test]
    async fn allow_allows_the_adapter_supplied_purl() {
        let policy = VerdictPolicy::new(
            StubProvider::new(Ok(Verdict::Allow)),
            UnknownAction::FailClosed,
        );
        assert_eq!(policy.decide(&purl()).await, Decision::Allow);
        assert_eq!(
            policy.provider.seen.lock().unwrap().as_deref(),
            Some("pkg:npm/evil@1.0.0")
        );
    }

    #[tokio::test]
    async fn audit_denial_allows_with_the_provider_reason() {
        let policy = VerdictPolicy::new(
            StubProvider::new(Ok(Verdict::AuditDeny {
                reason: "would be denied by policy: POLICY_RULE_MATCHED".to_string(),
            })),
            UnknownAction::FailClosed,
        );
        assert_eq!(
            policy.decide(&purl()).await,
            Decision::AllowAudited {
                reason: "would be denied by policy: POLICY_RULE_MATCHED".to_string()
            }
        );
    }

    #[tokio::test]
    async fn unknown_outcomes_follow_the_configured_policy() {
        let open = VerdictPolicy::new(
            StubProvider::new(Err(VerdictError::Unverifiable("boom".to_string()))),
            UnknownAction::FailOpen,
        );
        assert!(matches!(
            open.decide(&purl()).await,
            Decision::AllowUnverified { .. }
        ));

        let closed = VerdictPolicy::new(
            StubProvider::new(Err(VerdictError::Unverifiable("boom".to_string()))),
            UnknownAction::FailClosed,
        );
        assert!(matches!(
            closed.decide(&purl()).await,
            Decision::Block { .. }
        ));
    }

    #[tokio::test]
    async fn auth_failure_fails_closed_even_under_fail_open() {
        let policy = VerdictPolicy::new(
            StubProvider::new(Err(VerdictError::Unauthenticated(
                "expired token".to_string(),
            ))),
            UnknownAction::FailOpen,
        );
        match policy.decide(&purl()).await {
            Decision::Block { reason } => assert_eq!(
                reason,
                "no verdict available (verdict service could not authenticate the request: \
                 expired token)"
            ),
            other => panic!("expected a block, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn auth_handling_is_independently_configurable() {
        // Fail open on auth while unknowns stay closed (the inverse of the
        // default), proving they do not share a knob.
        let policy = VerdictPolicy::new(
            StubProvider::new(Err(VerdictError::Unauthenticated("no creds".to_string()))),
            UnknownAction::FailClosed,
        )
        .on_unauthenticated(UnknownAction::FailOpen);
        assert!(matches!(
            policy.decide(&purl()).await,
            Decision::AllowUnverified { .. }
        ));
    }

    struct StallingProvider;

    impl VerdictProvider for StallingProvider {
        async fn verdict(&self, _purl: &Purl) -> Result<Verdict, VerdictError> {
            // Far longer than any timeout under test; the timeout must fire first.
            tokio::time::sleep(Duration::from_secs(3600)).await;
            Ok(Verdict::Allow)
        }
    }

    #[tokio::test]
    async fn a_lookup_that_overruns_the_timeout_fails_open() {
        let policy = VerdictPolicy::with_timeout(
            StallingProvider,
            UnknownAction::FailOpen,
            Duration::from_millis(20),
        );
        match policy.decide(&purl()).await {
            Decision::AllowUnverified { reason } => {
                assert!(reason.contains("timed out"), "reason was: {reason}");
            }
            other => panic!("expected a fail-open AllowUnverified on timeout, got: {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_lookup_that_overruns_the_timeout_can_fail_closed() {
        let policy = VerdictPolicy::with_timeout(
            StallingProvider,
            UnknownAction::FailClosed,
            Duration::from_millis(20),
        );
        assert!(matches!(
            policy.decide(&purl()).await,
            Decision::Block { .. }
        ));
    }

    #[tokio::test]
    async fn a_fast_lookup_within_the_timeout_returns_its_verdict() {
        let policy = VerdictPolicy::with_timeout(
            StubProvider::new(Ok(Verdict::Allow)),
            UnknownAction::FailClosed,
            Duration::from_secs(30),
        );
        assert_eq!(policy.decide(&purl()).await, Decision::Allow);
    }

    #[test]
    fn fail_closed_setting_is_off_only_when_unset_or_an_off_word() {
        for value in [
            None,
            Some(""),
            Some("0"),
            Some("false"),
            Some(" FALSE "),
            Some("no"),
            Some("off"),
        ] {
            assert_eq!(
                UnknownAction::from_setting(value),
                UnknownAction::FailOpen,
                "{value:?}"
            );
        }
        for value in [
            Some("1"),
            Some("true"),
            Some("yes"),
            Some("on"),
            Some("strict"),
        ] {
            assert_eq!(
                UnknownAction::from_setting(value),
                UnknownAction::FailClosed,
                "{value:?}"
            );
        }
    }
}
