// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Client for the Supply Chain Decision API.

use aws_credential_types::provider::error::CredentialsError;
use aws_sdk_continuum::config::AppName;
use aws_sdk_continuum::config::interceptors::InterceptorContext;
use aws_sdk_continuum::config::retry::{
    ClassifyRetry, RetryAction, RetryConfig, RetryPartition, TokenBucket,
};
use aws_sdk_continuum::error::SdkError;
use aws_sdk_continuum::operation::create_package_decision::{
    CreatePackageDecisionError, CreatePackageDecisionOutput,
};
use aws_sdk_continuum::types::{EnforcementMode, PackageAction};

use crate::purl::Purl;
use crate::verdict::{Verdict, VerdictError, VerdictProvider};

/// How many times one lookup is attempted before the package goes unverified.
const MAX_ATTEMPTS: u32 = 5;

/// The application identity sent with every Decision API request.
const CSCF_APP_NAME: &str = concat!("cscf-", env!("CARGO_PKG_VERSION"));

fn cscf_app_name() -> AppName {
    AppName::new(CSCF_APP_NAME).expect("CSCF application identity must be valid")
}

/// A client for the Supply Chain Decision API.
#[derive(Clone, Debug)]
pub struct DecisionClient {
    client: aws_sdk_continuum::Client,
}

/// Fails when the AWS configuration names no Region, which every lookup is signed for.
pub fn require_region() -> Result<(), String> {
    let sdk_config = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("could not start async runtime: {error}"))?
        .block_on(aws_config::load_defaults(
            aws_config::BehaviorVersion::latest(),
        ));
    required_region(&sdk_config)
}

fn required_region(sdk_config: &aws_types::SdkConfig) -> Result<(), String> {
    match sdk_config.region() {
        Some(_) => Ok(()),
        None => Err(
            "cscf signs each package check for your AWS Region, and none is configured. \
             Set AWS_REGION, or region in your AWS config file."
                .to_string(),
        ),
    }
}

impl DecisionClient {
    /// Builds a client from the AWS configuration.
    pub async fn new() -> DecisionClient {
        let sdk_config = aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await;
        DecisionClient::with_config(&sdk_config)
    }

    fn with_config(sdk_config: &aws_types::SdkConfig) -> DecisionClient {
        let config = aws_sdk_continuum::config::Builder::from(sdk_config)
            .app_name(cscf_app_name())
            .retry_config(RetryConfig::standard().with_max_attempts(MAX_ATTEMPTS))
            // Concurrent lookups drain the SDK's shared retry quota even when their
            // retries succeed, and once it's empty a lookup isn't retried at all.
            .retry_partition(
                RetryPartition::custom("continuum")
                    .token_bucket(TokenBucket::unlimited())
                    .build(),
            )
            .retry_classifier(RetryOnTooManyRequests)
            .build();
        DecisionClient {
            client: aws_sdk_continuum::Client::from_conf(config),
        }
    }
}

/// Retries every HTTP 429 as a throttle. The SDK only does so when the response
/// also carries a modeled throttling error, which a gateway's bare 429 lacks.
#[derive(Debug)]
struct RetryOnTooManyRequests;

impl ClassifyRetry for RetryOnTooManyRequests {
    fn classify_retry(&self, ctx: &InterceptorContext) -> RetryAction {
        match ctx.response() {
            Some(response) if response.status().as_u16() == 429 => RetryAction::throttling_error(),
            _ => RetryAction::NoActionIndicated,
        }
    }

    fn name(&self) -> &'static str {
        "retry on HTTP 429"
    }
}

impl VerdictProvider for DecisionClient {
    async fn verdict(&self, purl: &Purl) -> Result<Verdict, VerdictError> {
        let response = self
            .client
            .create_package_decision()
            .purl(purl.as_str())
            .send()
            .await;
        match response {
            Ok(output) => verdict_from(&output),
            Err(error) => Err(map_create_error(error)),
        }
    }
}

/// Map a decision to a [`Verdict`]. Only `enforcementAction` decides the
/// outcome; an audit-mode denial is allowed and reported.
fn verdict_from(output: &CreatePackageDecisionOutput) -> Result<Verdict, VerdictError> {
    match output.enforcement_action() {
        PackageAction::Deny => Ok(Verdict::Deny {
            reason: format!(
                "denied by the verdict service: {} (decision {})",
                output.reason().as_str(),
                output.decision_id()
            ),
        }),
        PackageAction::Allow => Ok(match audit_denial(output) {
            Some(reason) => Verdict::AuditDeny { reason },
            None => Verdict::Allow,
        }),
        unknown => Err(VerdictError::Unverifiable(format!(
            "unrecognized enforcement action '{}' (decision {})",
            unknown.as_str(),
            output.decision_id()
        ))),
    }
}

/// The reason for an audit-mode denial: a decision the policy evaluated as
/// `DENY` in `AUDIT` mode. `None` for any other decision.
fn audit_denial(output: &CreatePackageDecisionOutput) -> Option<String> {
    let audited_denial = *output.enforcement_mode() == EnforcementMode::Audit
        && *output.evaluated_action() == PackageAction::Deny;
    audited_denial.then(|| {
        format!(
            "would be denied by policy: {} (decision {})",
            output.reason().as_str(),
            output.decision_id()
        )
    })
}

fn map_create_error(error: SdkError<CreatePackageDecisionError>) -> VerdictError {
    match error.as_service_error() {
        Some(CreatePackageDecisionError::AccessDeniedException(e)) => {
            VerdictError::Unauthenticated(format!("{e:?}"))
        }
        _ if is_authentication_failure(&error) => {
            VerdictError::Unauthenticated(format!("{error:?}"))
        }
        _ => VerdictError::Unverifiable(format!("{error:?}")),
    }
}

/// Whether the SDK couldn't load credentials to sign the request, or the
/// service answered 401 or 403. Missing credentials surface as a dispatch
/// failure before anything is sent, with the credentials error among the
/// error's sources.
fn is_authentication_failure(error: &SdkError<CreatePackageDecisionError>) -> bool {
    let rejected = error
        .raw_response()
        .is_some_and(|response| matches!(response.status().as_u16(), 401 | 403));
    let first: &(dyn std::error::Error + 'static) = error;
    rejected
        || std::iter::successors(Some(first), |current| current.source())
            .any(|current| current.is::<CredentialsError>())
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_credential_types::provider::future;
    use aws_sdk_continuum::config::{Credentials, ProvideCredentials, SharedCredentialsProvider};
    use aws_sdk_continuum::types::DecisionReason;
    use aws_smithy_runtime_api::client::dns::{DnsFuture, ResolveDns};

    #[test]
    fn user_agent_app_name_tracks_cscf_version() {
        assert_eq!(
            cscf_app_name().as_ref(),
            concat!("cscf-", env!("CARGO_PKG_VERSION"))
        );
    }

    fn decision(
        evaluated: PackageAction,
        enforced: PackageAction,
        mode: EnforcementMode,
        reason: DecisionReason,
    ) -> CreatePackageDecisionOutput {
        CreatePackageDecisionOutput::builder()
            .decision_id("dcn123")
            .canonical_purl("pkg:npm/left-pad@1.3.0")
            .evaluated_action(evaluated)
            .enforcement_action(enforced)
            .enforcement_mode(mode)
            .reason(reason)
            .build()
            .expect("all required fields are set")
    }

    #[test]
    fn enforced_deny_is_a_deny_naming_reason_and_decision() {
        let output = decision(
            PackageAction::Deny,
            PackageAction::Deny,
            EnforcementMode::Enforce,
            DecisionReason::MaliciousPackage,
        );
        assert_eq!(
            verdict_from(&output).unwrap(),
            Verdict::Deny {
                reason: "denied by the verdict service: MALICIOUS_PACKAGE (decision dcn123)"
                    .to_string(),
            }
        );
    }

    #[test]
    fn no_deny_match_is_allowed() {
        let output = decision(
            PackageAction::Allow,
            PackageAction::Allow,
            EnforcementMode::None,
            DecisionReason::NoDenyMatch,
        );
        assert_eq!(verdict_from(&output).unwrap(), Verdict::Allow);
        assert_eq!(audit_denial(&output), None);
    }

    #[test]
    fn audit_mode_denial_is_allowed_and_reported() {
        let output = decision(
            PackageAction::Deny,
            PackageAction::Allow,
            EnforcementMode::Audit,
            DecisionReason::PolicyRuleMatched,
        );
        assert_eq!(
            verdict_from(&output).unwrap(),
            Verdict::AuditDeny {
                reason: "would be denied by policy: POLICY_RULE_MATCHED (decision dcn123)"
                    .to_string(),
            }
        );
    }

    #[test]
    fn audit_mode_without_a_denial_is_not_reported() {
        let output = decision(
            PackageAction::Allow,
            PackageAction::Allow,
            EnforcementMode::Audit,
            DecisionReason::NoDenyMatch,
        );
        assert_eq!(audit_denial(&output), None);
    }

    /// A client pointed at `server`, with static credentials so signing needs
    /// no network call.
    fn mock_client(server: &httpmock::MockServer) -> DecisionClient {
        mock_client_in(server, "us-east-1")
    }

    fn mock_client_in(server: &httpmock::MockServer, region: &'static str) -> DecisionClient {
        mock_client_with(
            server,
            region,
            SharedCredentialsProvider::new(Credentials::for_tests()),
        )
    }

    fn mock_client_with(
        server: &httpmock::MockServer,
        region: &'static str,
        credentials: SharedCredentialsProvider,
    ) -> DecisionClient {
        use aws_sdk_continuum::config::{BehaviorVersion, Region};
        use aws_smithy_http_client::tls;
        // The SDK prefixes the host with `data-`, which an IP address can't
        // take, so the mock is reached by a name that resolves to loopback.
        let http_client = aws_smithy_http_client::Builder::new()
            .tls_provider(tls::Provider::Rustls(
                tls::rustls_provider::CryptoMode::AwsLc,
            ))
            .build_with_resolver(Loopback);
        let sdk_config = aws_types::SdkConfig::builder()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new(region))
            .credentials_provider(credentials)
            .http_client(http_client)
            .endpoint_url(format!("http://cscf.invalid:{}", server.port()))
            .build();
        DecisionClient::with_config(&sdk_config)
    }

    /// Resolves every host name to the loopback address the mock listens on.
    #[derive(Clone, Debug)]
    struct Loopback;

    impl ResolveDns for Loopback {
        fn resolve_dns<'a>(&'a self, _name: &'a str) -> DnsFuture<'a> {
            DnsFuture::ready(Ok(vec![std::net::Ipv4Addr::LOCALHOST.into()]))
        }
    }

    fn lookup(server: &httpmock::MockServer) -> Result<Verdict, VerdictError> {
        lookup_with(&mock_client(server))
    }

    fn lookup_with(client: &DecisionClient) -> Result<Verdict, VerdictError> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(client.verdict(&Purl::from_raw("pkg:npm/left-pad@1.3.0")))
    }

    /// Finds no credentials, like the SDK's default chain on a machine that
    /// has none configured.
    #[derive(Debug)]
    struct NoCredentials;

    impl ProvideCredentials for NoCredentials {
        fn provide_credentials<'a>(&'a self) -> future::ProvideCredentials<'a>
        where
            Self: 'a,
        {
            future::ProvideCredentials::ready(Err(CredentialsError::not_loaded(
                "no credentials configured",
            )))
        }
    }

    #[test]
    fn a_deny_response_is_requested_and_parsed() {
        let server = httpmock::MockServer::start();
        let create = server.mock(|when, then| {
            when.method(httpmock::Method::POST)
                .path("/supplychain/package-decisions")
                .json_body_includes(r#"{"purl":"pkg:npm/left-pad@1.3.0"}"#);
            then.status(200).json_body(serde_json::json!({
                "decisionId": "dcn123",
                "canonicalPurl": "pkg:npm/left-pad@1.3.0",
                "evaluatedAction": "DENY",
                "enforcementAction": "DENY",
                "enforcementMode": "ENFORCE",
                "reason": "MALICIOUS_PACKAGE"
            }));
        });
        assert_eq!(
            lookup(&server).unwrap(),
            Verdict::Deny {
                reason: "denied by the verdict service: MALICIOUS_PACKAGE (decision dcn123)"
                    .to_string(),
            }
        );
        create.assert();
    }

    #[test]
    fn access_denied_is_unauthenticated() {
        let server = httpmock::MockServer::start();
        server.mock(|when, then| {
            when.method(httpmock::Method::POST);
            then.status(403)
                .header("x-amzn-errortype", "AccessDeniedException")
                .json_body(serde_json::json!({ "message": "no" }));
        });
        assert!(matches!(
            lookup(&server),
            Err(VerdictError::Unauthenticated(_))
        ));
    }

    #[test]
    fn missing_credentials_are_unauthenticated_and_nothing_is_sent() {
        let server = httpmock::MockServer::start();
        let create = server.mock(|when, then| {
            when.method(httpmock::Method::POST);
            then.status(200);
        });
        let client = mock_client_with(
            &server,
            "us-east-1",
            SharedCredentialsProvider::new(NoCredentials),
        );
        let result = lookup_with(&client);
        assert!(
            matches!(result, Err(VerdictError::Unauthenticated(_))),
            "{result:?}"
        );
        assert_eq!(create.calls(), 0);
    }

    #[test]
    fn a_401_or_403_of_any_type_is_unauthenticated() {
        for (status, error_type) in [
            (401, "UnauthorizedException"),
            (403, "ExpiredTokenException"),
        ] {
            let server = httpmock::MockServer::start();
            server.mock(|when, then| {
                when.method(httpmock::Method::POST);
                then.status(status)
                    .header("x-amzn-errortype", error_type)
                    .json_body(serde_json::json!({ "message": "no" }));
            });
            let result = lookup(&server);
            assert!(
                matches!(result, Err(VerdictError::Unauthenticated(_))),
                "{status} {error_type}: {result:?}"
            );
        }
    }

    #[test]
    fn a_server_error_is_unverifiable() {
        let server = httpmock::MockServer::start();
        server.mock(|when, then| {
            when.method(httpmock::Method::POST);
            then.status(500)
                .header("x-amzn-errortype", "InternalServerException")
                .json_body(serde_json::json!({ "message": "boom" }));
        });
        assert!(matches!(
            lookup(&server),
            Err(VerdictError::Unverifiable(_))
        ));
    }

    #[test]
    fn concurrent_lookups_each_retry_a_503() {
        const LOOKUPS: usize = 100;
        let server = httpmock::MockServer::start();
        let first_attempts = server.mock(|when, then| {
            when.method(httpmock::Method::POST)
                .header_prefix("amz-sdk-request", "attempt=1;");
            then.status(503)
                .json_body(serde_json::json!({ "message": "overloaded" }));
        });
        let retries = server.mock(|when, then| {
            when.method(httpmock::Method::POST)
                .header_prefix_not("amz-sdk-request", "attempt=1;");
            then.status(200).json_body(serde_json::json!({
                "decisionId": "dcn123",
                "canonicalPurl": "pkg:npm/left-pad@1.3.0",
                "evaluatedAction": "ALLOW",
                "enforcementAction": "ALLOW",
                "enforcementMode": "NONE",
                "reason": "NO_DENY_MATCH"
            }));
        });
        let client = mock_client(&server);
        let failed = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let mut lookups = tokio::task::JoinSet::new();
                for i in 0..LOOKUPS {
                    let client = client.clone();
                    lookups.spawn(async move {
                        client
                            .verdict(&Purl::from_raw(format!("pkg:npm/package-{i}@1.0.0")))
                            .await
                    });
                }
                let mut failed = 0;
                while let Some(result) = lookups.join_next().await {
                    if !matches!(result.unwrap(), Ok(Verdict::Allow)) {
                        failed += 1;
                    }
                }
                failed
            });
        assert_eq!(failed, 0, "{failed} of {LOOKUPS} lookups gave up on a 503");
        assert_eq!(first_attempts.calls(), LOOKUPS);
        assert_eq!(retries.calls(), LOOKUPS);
    }

    #[test]
    fn unrecognized_enforcement_action_is_unverifiable() {
        let output = decision(
            PackageAction::Deny,
            PackageAction::from("QUARANTINE"),
            EnforcementMode::Enforce,
            DecisionReason::PolicyRuleMatched,
        );
        assert!(matches!(
            verdict_from(&output),
            Err(VerdictError::Unverifiable(_))
        ));
    }

    #[test]
    fn requests_are_signed_for_the_configured_region() {
        let server = httpmock::MockServer::start();
        let create = server.mock(|when, then| {
            when.method(httpmock::Method::POST)
                .header_matches("authorization", "/us-west-2/continuum/aws4_request");
            then.status(200).json_body(serde_json::json!({
                "decisionId": "dcn123",
                "canonicalPurl": "pkg:npm/left-pad@1.3.0",
                "evaluatedAction": "ALLOW",
                "enforcementAction": "ALLOW",
                "enforcementMode": "NONE",
                "reason": "NO_DENY_MATCH"
            }));
        });
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(
                mock_client_in(&server, "us-west-2")
                    .verdict(&Purl::from_raw("pkg:npm/left-pad@1.3.0")),
            );
        assert_eq!(result.unwrap(), Verdict::Allow);
        create.assert();
    }

    #[test]
    fn a_lookup_without_a_region_fails_before_it_is_sent() {
        use aws_sdk_continuum::config::BehaviorVersion;
        let server = httpmock::MockServer::start();
        let create = server.mock(|when, then| {
            when.method(httpmock::Method::POST);
            then.status(200);
        });
        let sdk_config = aws_types::SdkConfig::builder()
            .behavior_version(BehaviorVersion::latest())
            .credentials_provider(SharedCredentialsProvider::new(Credentials::for_tests()))
            .endpoint_url(format!("http://cscf.invalid:{}", server.port()))
            .build();
        let result = lookup_with(&DecisionClient::with_config(&sdk_config));
        assert!(
            matches!(result, Err(VerdictError::Unverifiable(_))),
            "{result:?}"
        );
        assert_eq!(create.calls(), 0);
    }

    #[test]
    fn a_missing_region_stops_the_run() {
        let error = required_region(&aws_types::SdkConfig::builder().build())
            .expect_err("no Region is configured");
        assert!(error.contains("AWS_REGION"), "{error}");

        let configured = aws_types::SdkConfig::builder()
            .region(aws_types::region::Region::new("us-west-2"))
            .build();
        assert_eq!(required_region(&configured), Ok(()));
    }
}
