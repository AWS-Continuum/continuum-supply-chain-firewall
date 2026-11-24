// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Registry-facade inspection backend: a loopback HTTP server a package manager
//! is pointed at so it fetches through cscf.

use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::StreamExt;
use http_body_util::{BodyExt, Full, StreamBody, combinators::BoxBody};
use hyper::body::{Bytes, Frame};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::{TcpListener, TcpStream};
use tracing::{debug, warn};

use crate::pm::PackageManager;
use crate::proxy::engine::{
    ArtifactPolicy, AuditRecord, BlockRecord, Decision, SharedLog, UnverifiedRecord,
};
use crate::proxy::timeouts::{self, Timeouts};

type FacadeBody = BoxBody<Bytes, Box<dyn std::error::Error + Send + Sync>>;

/// Bound loopback registry facade for one package-manager child.
///
/// The facade engine is ecosystem-neutral: the manager that owns the registry
/// protocol supplies `upstream_url` (request path → real upstream) and
/// `block_status` (the HTTP status its protocol reads as "not available").
pub struct Facade {
    listener: std::net::TcpListener,
    upstream: reqwest::Client,
    upstream_url: UpstreamMapper,
    block_status: u16,
    keep_alive_idle: Option<Duration>,
}

/// Maps a facade request path to the real upstream URL it relays to.
pub type UpstreamMapper = Box<dyn Fn(&str) -> String + Send + Sync>;

impl std::fmt::Debug for Facade {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Facade")
            .field("block_status", &self.block_status)
            .finish_non_exhaustive()
    }
}

impl Facade {
    /// Binds the facade, building the TLS upstream client the facade owns.
    pub fn bind(
        bind_addr: &str,
        timeouts: Timeouts,
        upstream_url: UpstreamMapper,
        block_status: u16,
    ) -> std::io::Result<Facade> {
        let listener = std::net::TcpListener::bind(bind_addr)?;
        listener.set_nonblocking(true)?;
        let mut builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
        if let Some(connect) = timeouts::or_none(timeouts.upstream_connect) {
            builder = builder.connect_timeout(connect);
        }
        if let Some(read) = timeouts::or_none(timeouts.upstream_read) {
            builder = builder.read_timeout(read);
        }
        let upstream = builder.build().map_err(|e| {
            std::io::Error::other(format!("could not build upstream HTTP client: {e}"))
        })?;
        Ok(Facade {
            listener,
            upstream,
            upstream_url,
            block_status,
            keep_alive_idle: timeouts::or_none(timeouts.keep_alive_idle),
        })
    }

    /// The address the facade is listening on, for the child's registry URL.
    pub fn local_addr(&self) -> std::io::Result<std::net::SocketAddr> {
        self.listener.local_addr()
    }

    /// Serves registry-protocol requests until shutdown is requested.
    pub async fn serve_until<P: ArtifactPolicy + 'static>(
        self,
        manager: &'static dyn PackageManager,
        policy: P,
        log: SharedLog,
        shutdown: Arc<AtomicBool>,
    ) -> std::io::Result<()> {
        let listener = TcpListener::from_std(self.listener)?;
        let context = Arc::new(FacadeContext {
            manager,
            policy,
            upstream: self.upstream,
            upstream_url: self.upstream_url,
            block_status: self.block_status,
            keep_alive_idle: self.keep_alive_idle,
        });
        while !shutdown.load(Ordering::Acquire) {
            // A bounded accept so the loop rechecks `shutdown` even when idle,
            // rather than blocking in `accept()` forever and never stopping.
            let (stream, _peer) =
                match tokio::time::timeout(Duration::from_millis(100), listener.accept()).await {
                    Err(_elapsed) => continue,
                    Ok(Ok(accepted)) => accepted,
                    Ok(Err(error)) => {
                        // An accept error is per-connection, not fatal to the
                        // listener; back off briefly so a persistent condition
                        // (e.g. fd exhaustion) doesn't spin the loop at 100% CPU.
                        warn!("facade accept failed, continuing: {error}");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
            let context = Arc::clone(&context);
            let log = Arc::clone(&log);
            tokio::spawn(async move {
                if let Err(error) = serve_connection(stream, context, log).await {
                    debug!("facade connection ended: {error}");
                }
            });
        }
        Ok(())
    }
}

/// Per-session state shared across facade connections.
struct FacadeContext<P: ArtifactPolicy> {
    manager: &'static dyn PackageManager,
    policy: P,
    upstream: reqwest::Client,
    upstream_url: UpstreamMapper,
    block_status: u16,
    keep_alive_idle: Option<Duration>,
}

/// Serve the registry request loop on one plaintext loopback connection.
async fn serve_connection<P: ArtifactPolicy + 'static>(
    stream: TcpStream,
    context: Arc<FacadeContext<P>>,
    log: SharedLog,
) -> std::io::Result<()> {
    let keep_alive_idle = context.keep_alive_idle;
    let service = service_fn(move |request: Request<hyper::body::Incoming>| {
        let context = Arc::clone(&context);
        let log = Arc::clone(&log);
        async move { handle_request(request, &context, &log).await }
    });
    let mut builder = http1::Builder::new();
    builder.timer(TokioTimer::new());
    // Bound the wait for the next request's headers on an idle keep-alive
    // connection, so a client that stops sending without closing does not hold
    // the task open until session shutdown (matches the TLS engine).
    if let Some(idle) = keep_alive_idle {
        builder.header_read_timeout(idle);
    }
    builder
        .serve_connection(TokioIo::new(stream), service)
        .await
        .map_err(|e| std::io::Error::other(format!("http/1.1 connection: {e}")))
}

async fn handle_request<P: ArtifactPolicy>(
    request: Request<hyper::body::Incoming>,
    context: &FacadeContext<P>,
    log: &SharedLog,
) -> Result<Response<FacadeBody>, Infallible> {
    let path = request
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/")
        .to_string();
    Ok(enforce(&path, context, log).await)
}

/// Enforce policy on one request path: recognize an artifact, consult the policy,
/// and relay or block.
async fn enforce<P: ArtifactPolicy>(
    path: &str,
    context: &FacadeContext<P>,
    log: &SharedLog,
) -> Response<FacadeBody> {
    if let Some(purl) = context.manager.recognize_artifact(path) {
        let package = purl.to_string();
        match context.policy.decide(&purl).await {
            Decision::Allow => debug!("allow {package}"),
            Decision::AllowUnverified { reason } => {
                warn!("allowed {package} WITHOUT a verdict ({reason})");
                if let Ok(mut guard) = log.lock() {
                    guard.unverified.push(UnverifiedRecord { package, reason });
                }
            }
            Decision::AllowAudited { reason } => {
                warn!("allowed {package} in audit mode ({reason})");
                if let Ok(mut guard) = log.lock() {
                    guard.audit_denials.push(AuditRecord { package, reason });
                }
            }
            Decision::Block { reason } => {
                warn!("BLOCK {package} — {reason}");
                if let Ok(mut guard) = log.lock() {
                    guard.blocks.push(BlockRecord {
                        package: package.clone(),
                        reason: reason.clone(),
                    });
                }
                // The manager's protocol reads this status as "not available",
                // so the block fails resolution.
                let status =
                    StatusCode::from_u16(context.block_status).unwrap_or(StatusCode::NOT_FOUND);
                return text_response(status, format!("cscf blocked {package}: {reason}\n"));
            }
        }
    }

    let url = (context.upstream_url)(path);
    relay(&context.upstream, &url).await
}

/// Relay a GET to the resolved upstream and stream the response back.
async fn relay(upstream: &reqwest::Client, url: &str) -> Response<FacadeBody> {
    match upstream.get(url).send().await {
        Ok(response) => {
            let mut builder = Response::builder().status(response.status());
            if let Some(headers) = builder.headers_mut() {
                *headers = response.headers().clone();
                // Strip framing/hop-by-hop headers so the relayed body is not
                // double-framed (RFC 9110 §7.6.1).
                use hyper::header::{
                    CONNECTION, CONTENT_LENGTH, TE, TRAILER, TRANSFER_ENCODING, UPGRADE,
                };
                for header in [
                    CONNECTION,
                    CONTENT_LENGTH,
                    TE,
                    TRAILER,
                    TRANSFER_ENCODING,
                    UPGRADE,
                ] {
                    headers.remove(header);
                }
                headers.remove("keep-alive");
                headers.remove("proxy-connection");
            }
            let body = response
                .bytes_stream()
                .map(|chunk| chunk.map(Frame::data).map_err(|e| Box::new(e) as _));
            let body = BodyExt::boxed(StreamBody::new(body));
            builder.body(body).unwrap_or_else(|_| {
                text_response(
                    StatusCode::BAD_GATEWAY,
                    "cscf: could not build upstream response\n".to_string(),
                )
            })
        }
        Err(error) => text_response(
            StatusCode::BAD_GATEWAY,
            format!("cscf: upstream error: {error}\n"),
        ),
    }
}

/// Build a small `text/plain` control response (block notice, error).
fn text_response(status: StatusCode, body: String) -> Response<FacadeBody> {
    let body = Full::new(Bytes::from(body))
        .map_err(|never| match never {})
        .boxed();
    Response::builder()
        .status(status)
        .header(hyper::header::CONTENT_TYPE, "text/plain")
        .body(body)
        .expect("a text/plain response with a valid status always builds")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use http_body_util::BodyExt;
    use httpmock::{Method, MockServer};

    use crate::purl::Purl;

    /// A manager that recognizes exactly one artifact path and maps everything to
    /// a fixed upstream base, so the enforcement layer can be driven in isolation.
    #[derive(Debug)]
    struct StubManager;

    impl crate::pm::PackageManager for StubManager {
        fn id(&self) -> &'static str {
            "stub"
        }
        fn matches(&self, _executable: &str) -> bool {
            false
        }
        fn preferred_interception(&self) -> crate::pm::InterceptionKind {
            crate::pm::InterceptionKind::RegistryProxy
        }
        fn supported_interceptions(&self) -> &'static [crate::pm::InterceptionKind] {
            &[crate::pm::InterceptionKind::RegistryProxy]
        }
        fn prepare_launch(
            &self,
            request: &crate::cli::PkgRequest,
            _interception: Option<&crate::pm::InterceptionMode>,
            _workspace: &mut crate::pm::LaunchWorkspace,
        ) -> Result<crate::pm::PreparedLaunch, crate::pm::PreparationError> {
            Ok(crate::pm::PreparedLaunch::from_request(request))
        }
        fn recognize_artifact(&self, request_path: &str) -> Option<Purl> {
            // Only `/pkg.zip` is an artifact; metadata-shaped paths are relayed.
            (request_path == "/pkg.zip").then(|| Purl::from_raw("pkg:stub/pkg@1.0.0"))
        }
    }

    static STUB: StubManager = StubManager;

    /// A policy returning one preset decision, recording the pURL it saw.
    struct StubPolicy {
        decision: Decision,
        seen: Mutex<Option<String>>,
    }

    impl ArtifactPolicy for StubPolicy {
        async fn decide(&self, purl: &Purl) -> Decision {
            *self.seen.lock().unwrap() = Some(purl.as_str().to_string());
            self.decision.clone()
        }
    }

    /// A context whose upstream relays to `upstream_base` (the mock server).
    fn context(decision: Decision, upstream_base: &str) -> FacadeContext<StubPolicy> {
        let base = upstream_base.to_string();
        FacadeContext {
            manager: &STUB,
            policy: StubPolicy {
                decision,
                seen: Mutex::new(None),
            },
            upstream: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            upstream_url: Box::new(move |path| format!("{base}{path}")),
            block_status: 410,
            keep_alive_idle: None,
        }
    }

    fn log() -> SharedLog {
        Arc::new(Mutex::new(crate::proxy::engine::SessionLog::default()))
    }

    async fn body_string(response: Response<FacadeBody>) -> (StatusCode, String) {
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    #[tokio::test]
    async fn block_returns_the_managers_status_and_logs() {
        let server = MockServer::start_async().await;
        // Upstream must never be hit on a block.
        let mock = server
            .mock_async(|when, then| {
                when.method(Method::GET).path("/pkg.zip");
                then.status(200);
            })
            .await;
        let log = log();
        let ctx = context(
            Decision::Block {
                reason: "flagged".to_string(),
            },
            &server.base_url(),
        );
        let (status, body) = body_string(enforce("/pkg.zip", &ctx, &log).await).await;
        assert_eq!(status, StatusCode::GONE);
        assert!(body.contains("blocked"), "{body}");
        assert_eq!(log.lock().unwrap().blocks.len(), 1);
        mock.assert_calls_async(0).await;
    }

    #[tokio::test]
    async fn allow_relays_to_upstream() {
        let server = MockServer::start_async().await;
        let mock = server
            .mock_async(|when, then| {
                when.method(Method::GET).path("/pkg.zip");
                then.status(200).body("ARCHIVE");
            })
            .await;
        let log = log();
        let ctx = context(Decision::Allow, &server.base_url());
        let (status, body) = body_string(enforce("/pkg.zip", &ctx, &log).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "ARCHIVE");
        assert!(log.lock().unwrap().blocks.is_empty());
        mock.assert_calls_async(1).await;
    }

    #[tokio::test]
    async fn unverified_relays_and_records() {
        let server = MockServer::start_async().await;
        server
            .mock_async(|when, then| {
                when.method(Method::GET).path("/pkg.zip");
                then.status(200).body("ARCHIVE");
            })
            .await;
        let log = log();
        let ctx = context(
            Decision::AllowUnverified {
                reason: "no verdict".to_string(),
            },
            &server.base_url(),
        );
        let (status, _) = body_string(enforce("/pkg.zip", &ctx, &log).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(log.lock().unwrap().unverified.len(), 1);
    }

    #[tokio::test]
    async fn metadata_path_is_relayed_without_a_verdict() {
        let server = MockServer::start_async().await;
        let mock = server
            .mock_async(|when, then| {
                when.method(Method::GET).path("/pkg/@v/list");
                then.status(200).body("v1.0.0");
            })
            .await;
        let log = log();
        // Even a Block decision must not fire: a metadata path is not recognized.
        let ctx = context(
            Decision::Block {
                reason: "should not apply".to_string(),
            },
            &server.base_url(),
        );
        let (status, body) = body_string(enforce("/pkg/@v/list", &ctx, &log).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "v1.0.0");
        assert!(log.lock().unwrap().blocks.is_empty());
        mock.assert_calls_async(1).await;
    }

    #[tokio::test]
    async fn upstream_failure_maps_to_502() {
        // Point at an unused loopback port so the connection is refused.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let log = log();
        let ctx = context(Decision::Allow, &format!("http://{addr}"));
        let (status, _) = body_string(enforce("/pkg.zip", &ctx, &log).await).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
    }
}
