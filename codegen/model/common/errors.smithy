// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

$version: "2"

namespace com.amazonaws.continuum.common

@documentation("You don't have permission to perform this action. Verify that your IAM policy includes the required permissions.")
@error("client")
@httpError(403)
structure AccessDeniedException {
    @documentation("Error description.")
    @required
    message: String
}

@documentation("The request was denied due to request throttling.")
@error("client")
@httpError(429)
@retryable(throttling: true)
structure ThrottlingException {
    @documentation("Description of the throttling error.")
    @required
    message: String

    @documentation("The number of seconds to wait before retrying the request.")
    retryAfterSeconds: Integer
}

@documentation("The request isn't valid. Check the request parameters and try again.")
@error("client")
@httpError(400)
structure ValidationException {
    @documentation("Error description.")
    @required
    message: String

    @documentation("The fields that failed validation, if the failure is about specific fields.")
    fieldList: ValidationExceptionFieldList
}

list ValidationExceptionFieldList {
    member: ValidationExceptionField
}

@documentation("A field that failed validation.")
structure ValidationExceptionField {
    @documentation("The name of the field.")
    @required
    name: String

    @documentation("Why the field failed validation.")
    @required
    message: String
}

@documentation("An unexpected error occurred on the server. Try the request again.")
@error("server")
@httpError(500)
@retryable
structure InternalServerException {
    @documentation("Error description.")
    @required
    message: String

    @documentation("The number of seconds to wait before retrying the request.")
    retryAfterSeconds: Integer
}
