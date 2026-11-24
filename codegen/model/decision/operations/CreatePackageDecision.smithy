// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

$version: "2.0"

namespace com.amazonaws.continuum.supplychain

use com.amazonaws.continuum.common#AccessDeniedException
use com.amazonaws.continuum.common#InternalServerException
use com.amazonaws.continuum.common#ThrottlingException
use com.amazonaws.continuum.common#ValidationException

/// Evaluates one canonical PURL and creates one immutable package decision.
@http(method: "POST", uri: "/supplychain/package-decisions", code: 200)
@endpoint(hostPrefix: "data-")
operation CreatePackageDecision {
    input: CreatePackageDecisionRequest
    output: CreatePackageDecisionResponse
    errors: [
        ValidationException
        AccessDeniedException
        ThrottlingException
        InternalServerException
    ]
}

@input
structure CreatePackageDecisionRequest {
    @required
    purl: PackageUrl

    /// Idempotency token. Generated SDKs fill it automatically. Within one hour,
    /// the same token with the same parameters returns the original decision, and
    /// the same token with different parameters returns ValidationException.
    /// Requests without a token are rejected with ValidationException.
    @idempotencyToken
    clientToken: ClientToken
}

@output
structure CreatePackageDecisionResponse {
    @required
    decisionId: DecisionId

    @required
    canonicalPurl: PackageUrl

    @required
    evaluatedAction: PackageAction

    @required
    enforcementAction: PackageAction

    @required
    enforcementMode: EnforcementMode

    @required
    reason: DecisionReason
}
