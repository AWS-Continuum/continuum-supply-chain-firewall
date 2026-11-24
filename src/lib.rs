// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Continuum Supply Chain Firewall (`cscf`).
//!
//! It wraps a package-manager command (npm, pip, …) so it can inspect
//! resolved package artifacts and block the ones a verdict service flags as
//! malicious. You prefix your normal command:
//!
//! ```text
//! cscf npm install express
//! ```
//!
//! The crate parses the command line ([`cli`]), selects package-manager
//! adapters and prepares child launches ([`pm`]), owns each inspection run's
//! lifecycle ([`session`]), spawns the wrapped tool ([`runner`]), represents
//! external package URLs ([`purl`]), obtains install verdicts from the Decision
//! API ([`verdict`], [`decision`]), runs the TLS interception proxy
//! ([`proxy`]), and configures process-wide logging ([`logging`]).

pub mod cli;
pub mod decision;
pub mod logging;
pub mod pm;
pub mod proxy;
pub mod purl;
pub mod runner;
pub mod session;
pub mod verdict;
