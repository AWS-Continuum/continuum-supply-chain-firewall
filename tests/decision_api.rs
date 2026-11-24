// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Tests against the Decision API: a clean package is allowed and the npm
//! canary package is denied as malicious.
//!
//! Gated on `CSCF_RUN_DECISION_API_TESTS=1`. Run under credentials the API
//! accepts, e.g. a named profile, and set `AWS_ENDPOINT_URL_CONTINUUM` to test
//! an endpoint other than production:
//!
//! ```text
//! CSCF_RUN_DECISION_API_TESTS=1 AWS_PROFILE=<profile> cargo test --test decision_api
//! ```

mod common;

use continuum_supply_chain_firewall::decision::DecisionClient;
use continuum_supply_chain_firewall::purl::Purl;
use continuum_supply_chain_firewall::verdict::{Verdict, VerdictProvider};

use common::decision_api_enabled;

#[tokio::test]
async fn clean_package_is_allowed() {
    if !decision_api_enabled("decision API allow") {
        return;
    }
    let verdict = DecisionClient::new()
        .await
        .verdict(&Purl::from_raw("pkg:npm/express@4.18.2"))
        .await
        .expect("verdict lookup should succeed");
    assert_eq!(verdict, Verdict::Allow);
}

#[tokio::test]
async fn malicious_canary_is_denied() {
    if !decision_api_enabled("decision API deny") {
        return;
    }
    let verdict = DecisionClient::new()
        .await
        .verdict(&Purl::from_raw("pkg:npm/flare-npm-canary@1.0.0"))
        .await
        .expect("verdict lookup should succeed");
    match verdict {
        Verdict::Deny { reason } => assert!(
            reason.contains("MALICIOUS_PACKAGE"),
            "the canary should be denied as malicious: {reason}"
        ),
        other => panic!("the malicious canary was allowed: {other:?}"),
    }
}
