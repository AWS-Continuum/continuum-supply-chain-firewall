// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Interception proxy implementations.
//!
//! cscf runs two package-manager-neutral backends. The TLS-terminating
//! [`engine`] relays raw bytes to the real registry; the Go module-proxy
//! [`facade`] serves the GOPROXY protocol over loopback HTTP and forwards
//! upstream itself. Both take a selected adapter's request-path to pURL
//! recognition and share the policy and session-logging seams.

pub mod ca;
pub mod engine;
pub mod facade;
pub mod policy;
pub mod retry;
pub mod timeouts;
pub mod tls;
