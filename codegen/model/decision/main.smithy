// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

$version: "2.0"

// The public AWS Continuum service, trimmed to the one operation cscf calls
// (CreatePackageDecision). The service traits and the endpoint rule set match
// what Trebuchet publishes for `continuum` (botocore
// data/continuum/2022-07-26/endpoint-rule-set-1.json), so the generated client
// resolves the region, endpoint and signing exactly like the public AWS SDKs.
// scripts/generate-decision-client.sh generates the vendored client from it.
namespace com.amazonaws.continuum

use aws.api#service
use aws.auth#sigv4
use aws.protocols#restJson1
use com.amazonaws.continuum.common#AccessDeniedException
use com.amazonaws.continuum.common#InternalServerException
use com.amazonaws.continuum.common#ThrottlingException
use com.amazonaws.continuum.supplychain#CreatePackageDecision
use smithy.rules#endpointRuleSet

/// AWS Continuum.
@title("AWS Continuum")
@service(
    sdkId: "Continuum"
    arnNamespace: "continuum"
    cloudTrailEventSource: "continuum.amazonaws.com"
    endpointPrefix: "continuum"
)
@sigv4(name: "continuum")
@restJson1
@endpointRuleSet({
    "version": "1.0",
    "parameters": {
        "UseFIPS": {
            "builtIn": "AWS::UseFIPS",
            "required": true,
            "default": false,
            "documentation": "When true, send this request to the FIPS-compliant regional endpoint. If the configured endpoint does not have a FIPS compliant endpoint, dispatching the request will return an error.",
            "type": "boolean"
        },
        "Endpoint": {
            "builtIn": "SDK::Endpoint",
            "required": false,
            "documentation": "Override the endpoint used to send this request",
            "type": "string"
        },
        "Region": {
            "builtIn": "AWS::Region",
            "required": false,
            "documentation": "The AWS region used to dispatch the request.",
            "type": "string"
        }
    },
    "rules": [
        {
            "conditions": [
                {
                    "fn": "isSet",
                    "argv": [
                        {
                            "ref": "Endpoint"
                        }
                    ]
                }
            ],
            "rules": [
                {
                    "conditions": [
                        {
                            "fn": "booleanEquals",
                            "argv": [
                                {
                                    "ref": "UseFIPS"
                                },
                                true
                            ]
                        }
                    ],
                    "error": "Invalid Configuration: FIPS and custom endpoint are not supported",
                    "type": "error"
                },
                {
                    "conditions": [],
                    "endpoint": {
                        "url": {
                            "ref": "Endpoint"
                        },
                        "properties": {},
                        "headers": {}
                    },
                    "type": "endpoint"
                }
            ],
            "type": "tree"
        },
        {
            "conditions": [],
            "rules": [
                {
                    "conditions": [
                        {
                            "fn": "isSet",
                            "argv": [
                                {
                                    "ref": "Region"
                                }
                            ]
                        }
                    ],
                    "rules": [
                        {
                            "conditions": [
                                {
                                    "fn": "aws.partition",
                                    "argv": [
                                        {
                                            "ref": "Region"
                                        }
                                    ],
                                    "assign": "PartitionResult"
                                }
                            ],
                            "rules": [
                                {
                                    "conditions": [
                                        {
                                            "fn": "booleanEquals",
                                            "argv": [
                                                {
                                                    "ref": "UseFIPS"
                                                },
                                                true
                                            ]
                                        }
                                    ],
                                    "endpoint": {
                                        "url": "https://continuum-fips.{Region}.{PartitionResult#dualStackDnsSuffix}",
                                        "properties": {},
                                        "headers": {}
                                    },
                                    "type": "endpoint"
                                },
                                {
                                    "conditions": [],
                                    "endpoint": {
                                        "url": "https://continuum.{Region}.{PartitionResult#dualStackDnsSuffix}",
                                        "properties": {},
                                        "headers": {}
                                    },
                                    "type": "endpoint"
                                }
                            ],
                            "type": "tree"
                        }
                    ],
                    "type": "tree"
                },
                {
                    "conditions": [],
                    "error": "Invalid Configuration: Missing Region",
                    "type": "error"
                }
            ],
            "type": "tree"
        }
    ]
})
service Continuum {
    version: "2022-07-26"
    operations: [
        CreatePackageDecision
    ]
    errors: [
        AccessDeniedException
        InternalServerException
        ThrottlingException
    ]
}
