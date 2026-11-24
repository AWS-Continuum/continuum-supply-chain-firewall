// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

$version: "2.0"

namespace com.amazonaws.continuum.supplychain

enum PackageAction {
    ALLOW
    DENY
}

enum EnforcementMode {
    NONE
    AUDIT
    ENFORCE
}

enum DecisionReason {
    NO_DENY_MATCH
    MALICIOUS_PACKAGE
    POLICY_RULE_MATCHED
}

@length(min: 7, max: 4096)
@pattern("^pkg:[a-z][a-z0-9-\\.]+/.*\\z")
string PackageUrl

@length(min: 1, max: 64)
@pattern("^[a-z0-9]+\\z")
string DecisionId

@length(min: 1, max: 64)
@pattern("^[A-Za-z0-9_-]+\\z")
string ClientToken
