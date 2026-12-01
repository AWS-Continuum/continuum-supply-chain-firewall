// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! End-to-end tests, one module per package manager or behavior, built as one
//! test binary so the crate and the harness link once.

#[path = "../common/mod.rs"]
mod common;

mod cargo;
mod credential_redaction;
mod fail_open;
mod gem;
mod go;
mod happy_path;
mod interrupt;
mod maven;
mod missing_region;
mod npm;
mod npm_launcher;
mod nuget;
mod pip;
mod throttle;
