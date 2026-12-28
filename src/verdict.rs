// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Asking the verdict service whether a package is safe to install.
//!
//! The verdict service takes a [`Purl`] and answers whether that exact
//! package+version may be installed. This module is the transport-independent
//! contract.

use crate::purl::Purl;

/// The verdict for a single package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The service denied the package. cscf blocks these.
    Deny {
        /// Human-readable reason, reported with the block. The provider
        /// writes it, so it can name whatever backs the denial (advisory ids,
        /// a decision id).
        reason: String,
    },
    /// The service allowed the package. A package the service has NO record
    /// of is not this variant: it produces a [`VerdictError`], which the
    /// enforcement policy fails open on (allowed, reported "unverified") — an
    /// unknown package is neither known-malicious nor affirmatively clean.
    Allow,
    /// The service allowed the package, but its policy would deny it once
    /// enforced (an audit-mode denial). cscf allows these and reports them.
    AuditDeny {
        /// Human-readable reason, reported in the end-of-run summary.
        reason: String,
    },
}

impl Verdict {
    /// Whether cscf should block an install carrying this verdict.
    pub fn is_blocked(&self) -> bool {
        matches!(self, Verdict::Deny { .. })
    }
}

/// Obtains a [`Verdict`] for a package. The rest of cscf depends on this
/// trait, not on any particular client, so the verdict source can change
/// without touching the enforcement path.
///
/// The lookup is asynchronous: the live implementation makes a network call to
/// the verdict service, and the inspection proxy awaits it on its own runtime
/// rather than blocking a task. The returned future is `Send` so it can be
/// driven on a multi-threaded runtime. `Send + Sync` on the provider lets it be
/// shared across the proxy's connection tasks.
pub trait VerdictProvider: Send + Sync {
    /// Look up the verdict for `purl`.
    fn verdict(
        &self,
        purl: &Purl,
    ) -> impl std::future::Future<Output = Result<Verdict, VerdictError>> + Send;
}

/// Why a verdict lookup could not be completed.
///
/// These are distinct from a [`Verdict`]: a verdict is a successful answer
/// ("clean" / "malicious"), whereas these mean cscf could **not** get an
/// answer. Enforcement treats an error very differently from a clean verdict,
/// so the two are kept separate in the type system.
#[derive(Debug)]
pub enum VerdictError {
    /// The service could not authenticate the request (missing/expired
    /// credentials, or an authorizer rejection).
    Unauthenticated(String),
    /// The request could not be turned into a verdict (transport error,
    /// unexpected service error, or a response that did not parse).
    Unverifiable(String),
    /// No AWS Region is configured, so no lookup can be signed.
    NoRegion,
}

impl std::fmt::Display for VerdictError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VerdictError::Unauthenticated(why) => {
                write!(
                    f,
                    "verdict service could not authenticate the request: {why}"
                )
            }
            VerdictError::Unverifiable(why) => {
                write!(f, "could not obtain a verdict: {why}")
            }
            VerdictError::NoRegion => write!(
                f,
                "cscf signs each package check for your AWS Region, and none is configured. \
                 Set AWS_REGION, or region in your AWS config file."
            ),
        }
    }
}

impl std::error::Error for VerdictError {}
