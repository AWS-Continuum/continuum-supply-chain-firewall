// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! TLS interception proxy that applies package-artifact policy decisions.

use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use http_body_util::{BodyExt, BodyStream, Full, StreamBody, combinators::BoxBody};
use hyper::body::{Bytes, Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Instant;
use tokio_rustls::TlsAcceptor;
use tracing::{debug, warn};

use crate::pm::{PackageManager, normalized_request_path};
use crate::proxy::ca::CertificateAuthority;
use crate::proxy::retry::{self, RetryPolicy};
use crate::proxy::timeouts::{self, Timeouts};
use crate::proxy::tls;
use crate::purl::Purl;

type ProxyBody = BoxBody<Bytes, Box<dyn std::error::Error + Send + Sync>>;

/// What the engine should do with an artifact request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Relays a request with a clean verdict.
    Allow,
    /// Relays a request without a definitive verdict and records why.
    AllowUnverified {
        /// Why no verdict was available.
        reason: String,
    },
    /// Relays a request the policy would deny once enforced, and records why.
    AllowAudited {
        /// Why the policy would deny it.
        reason: String,
    },
    /// Blocks a request with a 403 response.
    Block {
        /// Human-readable reason, surfaced to the client in the 403 body.
        reason: String,
    },
}

/// A package cscf blocked, recorded for the end-of-run summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockRecord {
    /// `name@version` of the blocked package.
    pub package: String,
    /// Why it was blocked.
    pub reason: String,
}

/// A package allowed without a definitive verdict (fail-open), recorded for the
/// end-of-run summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnverifiedRecord {
    /// `name@version` of the package.
    pub package: String,
    /// Why no verdict was available.
    pub reason: String,
}

/// A package allowed in audit mode that the policy would deny once enforced,
/// recorded for the end-of-run summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditRecord {
    /// `name@version` of the package.
    pub package: String,
    /// Why the policy would deny it.
    pub reason: String,
}

/// An artifact download no adapter recognized, relayed without a verdict and
/// recorded for the end-of-run summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UninspectedRecord {
    /// `https://host/path` of the download, without its query.
    pub url: String,
}

/// Package observations shared between proxy tasks and the CLI.
#[derive(Debug, Default)]
pub struct SessionLog {
    /// Packages blocked as malicious.
    pub blocks: Vec<BlockRecord>,
    /// Packages allowed without a definitive verdict.
    pub unverified: Vec<UnverifiedRecord>,
    /// Packages allowed in audit mode that the policy would deny once enforced.
    pub audit_denials: Vec<AuditRecord>,
    /// Artifact downloads relayed without a verdict because no adapter recognized them.
    pub uninspected: Vec<UninspectedRecord>,
}

/// A [`SessionLog`] shared across the proxy tasks and the CLI.
pub type SharedLog = Arc<Mutex<SessionLog>>;

/// Decides how the proxy handles a recognized package artifact.
pub trait ArtifactPolicy: Send + Sync {
    /// Decide whether to allow or block `purl`.
    fn decide(&self, purl: &Purl) -> impl std::future::Future<Output = Decision> + Send;
}

/// Policy that allows every artifact.
#[derive(Clone, Copy, Debug, Default)]
pub struct AllowAll;

impl ArtifactPolicy for AllowAll {
    async fn decide(&self, _purl: &Purl) -> Decision {
        Decision::Allow
    }
}

/// Bound loopback proxy for one package-manager child.
///
/// It has no connection cap because only the launched child can connect and a cap can deadlock its keep-alive tunnels.
#[derive(Debug)]
pub struct Proxy {
    listener: std::net::TcpListener,
    ca: Arc<CertificateAuthority>,
    upstream: reqwest::Client,
    timeouts: Timeouts,
    retry: RetryPolicy,
}

impl Proxy {
    /// Binds the listener and builds the upstream HTTP client.
    pub fn bind(
        bind_addr: &str,
        ca: Arc<CertificateAuthority>,
        timeouts: Timeouts,
        retry: RetryPolicy,
    ) -> std::io::Result<Proxy> {
        let listener = std::net::TcpListener::bind(bind_addr)?;
        // Required before handing the socket to tokio's reactor.
        listener.set_nonblocking(true)?;
        // Redirects are disabled: a package manager decides for itself whether
        // to follow a redirect, so the proxy relays the upstream 3xx (with its
        // Location) verbatim rather than silently chasing it to another origin.
        //
        // Timeouts here are deliberately NOT reqwest's whole-request `.timeout()`:
        // that applies per attempt, so with retries it stops being a total
        // budget. The total deadline across attempts is enforced in the relay
        // loop instead (see `relay_upstream`). `read_timeout` bounds the idle gap
        // between response-body bytes, so a stalled stream is cut off without
        // killing a slow-but-progressing large download.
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
        Ok(Proxy {
            listener,
            ca,
            upstream,
            timeouts,
            retry,
        })
    }

    /// The address the proxy is listening on (with the resolved ephemeral port).
    pub fn local_addr(&self) -> std::io::Result<std::net::SocketAddr> {
        self.listener.local_addr()
    }

    /// Serves CONNECT tunnels until shutdown is requested.
    pub async fn serve_until<P: ArtifactPolicy + 'static>(
        self,
        manager: &'static dyn PackageManager,
        policy: P,
        log: SharedLog,
        shutdown: Arc<AtomicBool>,
    ) -> std::io::Result<()> {
        let listener = TcpListener::from_std(self.listener)?;
        let context = Arc::new(ConnectionContext {
            ca: self.ca,
            manager,
            policy,
            upstream: self.upstream,
            timeouts: self.timeouts,
            retry: self.retry,
        });
        while !shutdown.load(Ordering::Acquire) {
            // A bounded accept so the loop rechecks `shutdown` even when idle.
            let (stream, _peer) =
                match tokio::time::timeout(Duration::from_millis(100), listener.accept()).await {
                    Err(_elapsed) => continue,
                    Ok(Ok(accepted)) => accepted,
                    Ok(Err(error)) if is_fatal_accept_error(&error) => return Err(error),
                    Ok(Err(error)) => {
                        warn!("accept failed, continuing: {error}");
                        // A transient failure like fd exhaustion does not consume
                        // the pending connection, so `accept()` would fail again
                        // immediately — pause briefly so a persistent condition
                        // backs off instead of spinning the loop at 100% CPU.
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };

            let context = Arc::clone(&context);
            let log = Arc::clone(&log);
            tokio::spawn(async move {
                // Connection errors are per-tunnel and non-fatal.
                if let Err(error) = handle_connection(stream, &context, log).await {
                    debug!("connection ended: {error}");
                }
            });
        }
        Ok(())
    }
}

/// Shared, per-session state every connection task needs.
struct ConnectionContext<P: ArtifactPolicy> {
    ca: Arc<CertificateAuthority>,
    manager: &'static dyn PackageManager,
    policy: P,
    upstream: reqwest::Client,
    timeouts: Timeouts,
    retry: RetryPolicy,
}

/// Whether an accept error should stop the whole proxy rather than be skipped.
///
/// Per-connection resource errors (fd exhaustion, a client that aborted the
/// connection before we accepted it) are transient — the listener is still
/// healthy, so we log and keep serving. Only errors that indicate the listener
/// itself is unusable are treated as fatal. When in doubt we keep serving: a
/// spurious teardown aborts the child's installs, whereas a genuinely dead
/// listener will keep erroring and remains visible in the logs.
fn is_fatal_accept_error(error: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    !matches!(
        error.kind(),
        ErrorKind::ConnectionAborted
            | ErrorKind::ConnectionReset
            | ErrorKind::Interrupted
            | ErrorKind::WouldBlock
            // fd-exhaustion (EMFILE/ENFILE) surfaces as OutOfMemory or Other
            // depending on platform/std version; both are transient here.
            | ErrorKind::OutOfMemory
            | ErrorKind::Other
    )
}

/// Handle one client connection: read the `CONNECT`, terminate TLS, then let
/// hyper serve the decrypted HTTP/1.1 requests.
async fn handle_connection<P: ArtifactPolicy + 'static>(
    mut stream: TcpStream,
    context: &Arc<ConnectionContext<P>>,
    log: SharedLog,
) -> std::io::Result<()> {
    let ca = &context.ca;
    let timeouts = context.timeouts;
    // Bound the CONNECT preface read: a client that opens the socket and sends
    // nothing must not pin this task.
    let connect = with_optional_timeout(
        timeouts.connect_read,
        read_connect_target(&mut stream),
        || std::io::Error::new(std::io::ErrorKind::TimedOut, "timed out reading CONNECT"),
    )
    .await?;
    let Some((host, port)) = connect else {
        write_plaintext_response(
            &mut stream,
            405,
            "Method Not Allowed",
            "cscf: only HTTPS (CONNECT) is supported\n",
        )
        .await?;
        return Ok(());
    };

    stream
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await?;
    stream.flush().await?;

    // Terminate TLS with a leaf minted for `host`. A handshake failure (e.g. the
    // client does not trust our CA) ends the tunnel cleanly here rather than
    // surfacing later as a mysterious stall; a handshake that stalls hits the
    // handshake timeout instead of pinning the task.
    let server_config = tls::server_config_for_host(ca, &host)
        .map_err(|e| std::io::Error::other(format!("tls config for {host}: {e}")))?;
    let acceptor = TlsAcceptor::from(tls::shared(server_config));
    let tls_stream = with_optional_timeout(timeouts.tls_handshake, acceptor.accept(stream), || {
        std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("timed out in TLS handshake with {host}"),
        )
    })
    .await
    .map_err(|e| std::io::Error::other(format!("tls handshake with {host}: {e}")))?;

    let authority = Arc::new(upstream_authority(&host, port));

    // Hand the decrypted stream to hyper, which owns HTTP/1.1 framing and the
    // keep-alive request loop npm/pip/cargo rely on (packument, then each
    // tarball, over one tunnel).
    let service_context = Arc::clone(context);
    let service = service_fn(move |request: Request<Incoming>| {
        let authority = Arc::clone(&authority);
        let context = Arc::clone(&service_context);
        let log = Arc::clone(&log);
        async move { handle_request(request, &authority, &context, &log).await }
    });

    let mut builder = http1::Builder::new();
    // A timer must be installed before any hyper timeout is set, or hyper panics
    // when the timeout fires ("timeout set, but no timer set").
    builder.timer(TokioTimer::new());
    // Bound the wait for the next request's headers on an idle keep-alive tunnel,
    // so a client that stops sending (but never closes) does not hold the tunnel
    // open forever. This is hyper's closest knob to a keep-alive idle timeout.
    if let Some(idle) = timeouts::or_none(timeouts.keep_alive_idle) {
        builder.header_read_timeout(idle);
    }
    builder
        .serve_connection(TokioIo::new(tls_stream), service)
        .await
        .map_err(|e| std::io::Error::other(format!("http/1.1 connection: {e}")))
}

/// Handle one decrypted request: recognize an artifact, consult the policy, and
/// either block it or relay it — request and response bodies streamed — upstream.
async fn handle_request<P: ArtifactPolicy>(
    request: Request<Incoming>,
    authority: &str,
    context: &ConnectionContext<P>,
    log: &SharedLog,
) -> Result<Response<ProxyBody>, Infallible> {
    let path = request
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/")
        .to_string();

    if let Some(blocked) = inspect(authority, &path, context.manager, &context.policy, log).await {
        return Ok(blocked);
    }

    let url = format!("https://{authority}{path}");
    Ok(relay_upstream(
        &context.upstream,
        request,
        url,
        context.retry,
        context.timeouts.upstream_total,
    )
    .await)
}

/// Apply the policy to one request path, returning a 403 if it must be blocked.
async fn inspect<P: ArtifactPolicy>(
    authority: &str,
    path_and_query: &str,
    manager: &dyn PackageManager,
    policy: &P,
    log: &SharedLog,
) -> Option<Response<ProxyBody>> {
    let path = without_query(path_and_query);
    // The adapter owns ecosystem-specific recognition and returns the exact
    // external identity the verdict service understands. Metadata/index requests
    // have no resolved version and are relayed untouched.
    let Some(purl) = manager.recognize_artifact(path) else {
        if is_artifact_download(path) {
            let url = format!("https://{authority}{path}");
            warn!("relayed {url} WITHOUT a verdict (not a recognized package download)");
            record_uninspected(log, UninspectedRecord { url });
        }
        return None;
    };
    let package = purl.to_string();
    match policy.decide(&purl).await {
        Decision::Allow => debug!("allow {package}"),
        Decision::AllowUnverified { reason } => {
            warn!("allowed {package} WITHOUT a verdict ({reason})");
            record_unverified(log, UnverifiedRecord { package, reason });
        }
        Decision::AllowAudited { reason } => {
            warn!("allowed {package} in audit mode ({reason})");
            record_audit_denial(log, AuditRecord { package, reason });
        }
        Decision::Block { reason } => {
            warn!("BLOCK {package} — {reason}");
            record_block(
                log,
                BlockRecord {
                    package: package.clone(),
                    reason: reason.clone(),
                },
            );
            // 403 to this request; the tunnel stays open (keep-alive) so the
            // client can resolve other packages.
            return Some(text_response(
                StatusCode::FORBIDDEN,
                format!("cscf blocked {package}: {reason}\n"),
            ));
        }
    }
    None
}

/// File suffixes of the package archives the supported managers download.
const ARTIFACT_SUFFIXES: [&str; 8] = [
    ".tgz", ".tar.gz", ".whl", ".zip", ".crate", ".gem", ".nupkg", ".jar",
];

/// The request path without its query string or fragment.
fn without_query(path_and_query: &str) -> &str {
    path_and_query
        .split(['?', '#'])
        .next()
        .unwrap_or(path_and_query)
}

fn is_artifact_download(path: &str) -> bool {
    let lowercase = normalized_request_path(path).to_ascii_lowercase();
    ARTIFACT_SUFFIXES
        .iter()
        .any(|suffix| lowercase.ends_with(suffix))
        || crate::pm::supported().any(|manager| manager.recognize_artifact(path).is_some())
}

/// Relay one request to the real upstream over real TLS and stream the response
/// back down the tunnel.
///
/// Both directions stream: the client's request body is forwarded as a stream
/// (so a `POST` — npm audit/publish — is not buffered), and the upstream
/// response body is streamed straight back. The response is relayed *opaquely* —
/// its status and headers are copied verbatim and its body bytes are passed
/// through untouched — so a compressed (`Content-Encoding`) or chunked upstream
/// reaches the client exactly as the origin sent it.
async fn relay_upstream(
    upstream: &reqwest::Client,
    request: Request<Incoming>,
    url: String,
    retry: RetryPolicy,
    total_deadline: Duration,
) -> Response<ProxyBody> {
    let (parts, body) = request.into_parts();

    // Retries are confined to bodyless idempotent methods (see retry module), so
    // only that path needs no request body to replay. A method that is not
    // retryable (POST/PUT — npm audit/publish) is sent exactly once with its
    // body streamed through.
    //
    // TODO: bound this path by `total_deadline` too. It is currently limited only
    // by the client's connect/read timeouts, so a stalled upstream on a POST can
    // pin the task past the intended budget. The bound must cover only until the
    // response head arrives — NOT the full body stream — or it would cut off a
    // legitimately slow-but-progressing upload (e.g. `npm publish`). Deferred.
    if !retry.method_is_retryable(&parts.method) {
        return relay_streamed_body(upstream, parts, body, url).await;
    }

    relay_with_retries(
        upstream,
        parts.method,
        parts.headers,
        url,
        retry,
        total_deadline,
    )
    .await
}

/// The retry loop for a bodyless idempotent request, separate from
/// [`relay_upstream`] so tests can drive it without a hyper request body.
///
/// One monotonic deadline governs the whole logical request: every attempt AND
/// its backoff must fit inside it (a zero total means "no deadline"), which is
/// what keeps N retries from turning a nominal budget into N times it. Each
/// attempt is a fresh request (no body), so re-sending is safe. A retry only
/// ever happens BEFORE a response is committed downstream — once `into_response`
/// streams the body, there is nothing to take back.
async fn relay_with_retries(
    upstream: &reqwest::Client,
    method: hyper::Method,
    headers: hyper::HeaderMap,
    url: String,
    retry: RetryPolicy,
    total_deadline: Duration,
) -> Response<ProxyBody> {
    let deadline = timeouts::or_none(total_deadline).map(|d| Instant::now() + d);

    let mut attempt: u32 = 0;
    loop {
        // TODO: strip hop-by-hop/framing headers (Connection, Keep-Alive, TE,
        // Transfer-Encoding, Content-Length, …) before relaying and let the
        // transport frame the request; forwarding a client Content-Length on
        // this bodyless request can stall a strict upstream. Deferred: an
        // RFC 9110 §7.6.1 correctness fix, not a cscf bypass.
        let outbound = upstream
            .request(method.clone(), &url)
            .headers(headers.clone());

        let send = outbound.send();
        let response = match deadline {
            Some(at) => {
                let remaining = at.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return gateway_timeout(attempt);
                }
                match tokio::time::timeout(remaining, send).await {
                    Ok(result) => result,
                    Err(_elapsed) => return gateway_timeout(attempt),
                }
            }
            None => send.await,
        };

        match response {
            Ok(response) => {
                let status = response.status();
                if retry::status_is_retryable(status) && attempt < retry.max_retries {
                    // A retryable status is a transient failure in our own upstream
                    // leg (408/502/504); back off and retry. Throttles and other
                    // deliberate server statuses are not retryable and fall through
                    // to be relayed to the package manager.
                    let delay = retry.backoff(attempt, retry::jitter_fraction());
                    // Only sleep if the backoff fits the remaining budget;
                    // otherwise relay this response rather than burn the deadline
                    // sleeping to no purpose.
                    if let Some(at) = deadline
                        && Instant::now() + delay >= at
                    {
                        return into_response(response);
                    }
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                    continue;
                }
                return into_response(response);
            }
            Err(error) => {
                if attempt < retry.max_retries {
                    let delay = retry.backoff(attempt, retry::jitter_fraction());
                    if let Some(at) = deadline
                        && Instant::now() + delay >= at
                    {
                        return upstream_error_response(&error, attempt);
                    }
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                    continue;
                }
                return upstream_error_response(&error, attempt);
            }
        }
    }
}

/// A 504 for an elapsed upstream deadline: cscf did not receive a timely
/// response from upstream (RFC 9110 §15.6.5).
fn gateway_timeout(attempt: u32) -> Response<ProxyBody> {
    text_response(
        StatusCode::GATEWAY_TIMEOUT,
        format!(
            "upstream did not respond within the deadline (after {} attempt(s))\n",
            attempt + 1
        ),
    )
}

/// Map a final reqwest error to the correct gateway status: a timeout (connect
/// or read) is 504 (no timely response); any other transport failure — connect
/// refused, reset, DNS, TLS — is 502 (bad gateway).
fn upstream_error_response(error: &reqwest::Error, attempt: u32) -> Response<ProxyBody> {
    let (status, label) = if error.is_timeout() {
        (StatusCode::GATEWAY_TIMEOUT, "upstream timed out")
    } else {
        (StatusCode::BAD_GATEWAY, "upstream error")
    };
    text_response(
        status,
        format!("{label} after {} attempt(s): {error}\n", attempt + 1),
    )
}

/// Relay a request whose body must be streamed upstream (non-retryable methods).
/// Sent exactly once.
async fn relay_streamed_body(
    upstream: &reqwest::Client,
    parts: hyper::http::request::Parts,
    body: Incoming,
    url: String,
) -> Response<ProxyBody> {
    let request_stream = BodyStream::new(body).filter_map(|frame| async move {
        match frame {
            Ok(frame) => frame.into_data().ok().map(Ok::<Bytes, std::io::Error>),
            // A client that drops mid-body ends the upstream stream with an
            // error, which aborts the upstream request — the correct outcome.
            Err(error) => Some(Err(std::io::Error::other(error))),
        }
    });

    // TODO: strip hop-by-hop/framing headers before relaying (same follow-up as
    // the retry path). Forwarding the client's Content-Length alongside the
    // streamed body lets the transport set its own framing — an RFC 9110 §7.6.1
    // correctness fix, not a cscf bypass.
    let outbound = upstream
        .request(parts.method, &url)
        .headers(parts.headers)
        .body(reqwest::Body::wrap_stream(request_stream));

    match outbound.send().await {
        Ok(response) => into_response(response),
        Err(error) => upstream_error_response(&error, 0),
    }
}

/// Turn a committed upstream response into the client-facing response: status
/// and headers copied verbatim, body streamed through unmodified (opaque relay).
///
/// Framing note (keep-alive correctness): we forward the upstream headers as-is
/// and let hyper frame the streamed body downstream. This is safe because the
/// only body transform on the path is chunked-decoding by reqwest, and a chunked
/// response carries no `Content-Length` — so a forwarded `Content-Length` always
/// still matches the bytes we stream, and hyper re-frames a length-less body as
/// chunked to match a forwarded `Transfer-Encoding`. (Gzip is disabled on the
/// client, so no decompression changes the body length underneath a stale
/// `Content-Length`.) If the body truncates mid-stream, the `StreamBody` ends
/// early; hyper closes the connection rather than silently completing a short
/// body, keeping the truncation visible to the package manager.
fn into_response(upstream_response: reqwest::Response) -> Response<ProxyBody> {
    let mut builder = Response::builder().status(upstream_response.status());
    if let Some(headers) = builder.headers_mut() {
        // TODO: strip hop-by-hop headers (RFC 9110 §7.6.1) plus any named by the
        // upstream `Connection` header before forwarding — the response half of
        // the same header-hygiene follow-up the request paths carry. In
        // particular an upstream `Connection: close` forwarded downstream would
        // tear down the keep-alive tunnel the proxy relies on. Deferred; a
        // correctness fix, not a bypass.
        *headers = upstream_response.headers().clone();
    }

    let body_stream = upstream_response
        .bytes_stream()
        .map(|chunk| chunk.map(Frame::data).map_err(|e| Box::new(e) as _));
    // Disambiguate: StreamBody is both a Body and (via the imported StreamExt) a
    // Stream, so name BodyExt::boxed explicitly to box it as a Body.
    let body = BodyExt::boxed(StreamBody::new(body_stream));

    builder.body(body).unwrap_or_else(|_| {
        text_response(
            StatusCode::BAD_GATEWAY,
            "cscf: could not build upstream response\n".to_string(),
        )
    })
}

/// Await `future`, but fail with `on_timeout()` if it does not finish within
/// `limit`. A zero `limit` disables the bound.
async fn with_optional_timeout<T, F, E>(
    limit: Duration,
    future: F,
    on_timeout: E,
) -> std::io::Result<T>
where
    F: std::future::Future<Output = std::io::Result<T>>,
    E: FnOnce() -> std::io::Error,
{
    match timeouts::or_none(limit) {
        None => future.await,
        Some(limit) => match tokio::time::timeout(limit, future).await {
            Ok(result) => result,
            Err(_elapsed) => Err(on_timeout()),
        },
    }
}

/// Build a small `text/plain` control response (block notice, error) with a
/// buffered body, boxed into the shared [`ProxyBody`] type. `Full` never errors
/// (`Infallible`), so its error is mapped into the boxed error type to match.
fn text_response(status: StatusCode, body: String) -> Response<ProxyBody> {
    let body = Full::new(Bytes::from(body))
        .map_err(|never| match never {})
        .boxed();
    Response::builder()
        .status(status)
        .header(hyper::header::CONTENT_TYPE, "text/plain")
        .body(body)
        .expect("a text/plain response with a valid status always builds")
}

/// Record a block into the shared log (ignoring a poisoned lock — a summary is
/// best-effort and must never take down a proxy task).
fn record_block(log: &SharedLog, record: BlockRecord) {
    if let Ok(mut guard) = log.lock() {
        guard.blocks.push(record);
    }
}

fn record_unverified(log: &SharedLog, record: UnverifiedRecord) {
    if let Ok(mut guard) = log.lock() {
        guard.unverified.push(record);
    }
}

fn record_audit_denial(log: &SharedLog, record: AuditRecord) {
    if let Ok(mut guard) = log.lock() {
        guard.audit_denials.push(record);
    }
}

fn record_uninspected(log: &SharedLog, record: UninspectedRecord) {
    if let Ok(mut guard) = log.lock() {
        guard.uninspected.push(record);
    }
}

/// Read the `CONNECT host:port` target from the first request line, draining the
/// rest of the header block. Returns `None` if the request is not a CONNECT.
///
/// The client waits for our `200 Connection Established` before starting TLS, so
/// no ClientHello bytes arrive until after this returns — the buffered reader
/// cannot swallow post-header bytes, and the stream is safe to reuse for the
/// handshake once this completes.
async fn read_connect_target(stream: &mut TcpStream) -> std::io::Result<Option<(String, u16)>> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    reader.read_line(&mut request_line).await?;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
    }

    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    if method != "CONNECT" {
        return Ok(None);
    }
    match split_connect_authority(target) {
        Some((host, port)) => Ok(Some((host, port))),
        None => Ok(None),
    }
}

/// Split a CONNECT authority (`host:port`) into host and port, defaulting the
/// port to 443.
///
/// Handles a bracketed IPv6 literal (`[2606:50c0::153]:443`): the brackets are
/// stripped and the inner colons are not mistaken for the port separator. For a
/// hostname or IPv4 literal the port is split from the RIGHT, so an authority
/// with no port yields the whole string as the host. A malformed port (present
/// but unparseable) rejects the target rather than silently defaulting.
fn split_connect_authority(target: &str) -> Option<(String, u16)> {
    if target.is_empty() {
        return None;
    }
    if let Some(rest) = target.strip_prefix('[') {
        let (addr, after) = rest.split_once(']')?;
        if addr.is_empty() {
            return None;
        }
        let port = match after {
            "" => 443,
            p => p.strip_prefix(':')?.parse().ok()?,
        };
        return Some((addr.to_string(), port));
    }
    // gem sends IPv6 targets without brackets (RFC 9110 requires them), but
    // always with a port, which makes the last colon the port separator.
    match target.rsplit_once(':') {
        Some((host, port))
            if !host.is_empty()
                && (!host.contains(':') || host.parse::<std::net::Ipv6Addr>().is_ok()) =>
        {
            Some((host.to_string(), port.parse().ok()?))
        }
        Some(_) => None,
        None => Some((target.to_string(), 443)),
    }
}

fn upstream_authority(host: &str, port: u16) -> String {
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    if port == 443 {
        host
    } else {
        format!("{host}:{port}")
    }
}

/// Write a small HTTP response over the plaintext (pre-TLS) stream and close.
async fn write_plaintext_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    body: &str,
) -> std::io::Result<()> {
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_accept_errors_are_not_fatal() {
        use std::io::{Error, ErrorKind};
        for kind in [
            ErrorKind::ConnectionAborted,
            ErrorKind::ConnectionReset,
            ErrorKind::Interrupted,
            ErrorKind::WouldBlock,
            ErrorKind::OutOfMemory,
            ErrorKind::Other,
        ] {
            assert!(
                !is_fatal_accept_error(&Error::from(kind)),
                "{kind:?} should be treated as transient"
            );
        }
        // A listener-level error stops the loop.
        assert!(is_fatal_accept_error(&Error::from(
            ErrorKind::AddrNotAvailable
        )));
    }

    #[test]
    fn splits_connect_authority_including_bracketed_ipv6() {
        assert_eq!(
            split_connect_authority("registry.npmjs.org:443"),
            Some(("registry.npmjs.org".to_string(), 443))
        );
        assert_eq!(
            split_connect_authority("files.pythonhosted.org"),
            Some(("files.pythonhosted.org".to_string(), 443))
        );
        assert_eq!(
            split_connect_authority("140.82.112.3:8443"),
            Some(("140.82.112.3".to_string(), 8443))
        );
        // Bracketed IPv6 literal — the inner colons must NOT be read as the port
        // separator; the brackets are stripped from the host.
        assert_eq!(
            split_connect_authority("[2606:50c0:8000::153]:443"),
            Some(("2606:50c0:8000::153".to_string(), 443))
        );
        assert_eq!(
            split_connect_authority("[2606:50c0:8000::153]"),
            Some(("2606:50c0:8000::153".to_string(), 443))
        );
        // Malformed inputs are rejected rather than silently mis-parsed.
        assert_eq!(split_connect_authority(""), None);
        assert_eq!(split_connect_authority("host:notaport"), None);
        assert_eq!(split_connect_authority(":443"), None);
        assert_eq!(split_connect_authority("[2606:50c0::1]:notaport"), None);
        assert_eq!(
            split_connect_authority("2606:50c0:8000::153:443"),
            Some(("2606:50c0:8000::153".to_string(), 443))
        );
        assert_eq!(
            split_connect_authority("2606:50c0::1:443"),
            Some(("2606:50c0::1".to_string(), 443))
        );
        assert_eq!(
            split_connect_authority("::1:8443"),
            Some(("::1".to_string(), 8443))
        );
        assert_eq!(split_connect_authority("2606::1"), None);
        assert_eq!(split_connect_authority("2606:50c0:8000::153"), None);
        assert_eq!(split_connect_authority("fe80::1%en0:443"), None);
    }

    #[test]
    fn upstream_authority_brackets_ipv6_and_leaves_out_port_443() {
        for (host, port, authority) in [
            ("registry.npmjs.org", 443, "registry.npmjs.org"),
            ("140.82.112.3", 8443, "140.82.112.3:8443"),
            ("2606:50c0:8000::153", 443, "[2606:50c0:8000::153]"),
            ("::1", 8443, "[::1]:8443"),
        ] {
            assert_eq!(upstream_authority(host, port), authority);
            let url = reqwest::Url::parse(&format!("https://{authority}/x"))
                .unwrap_or_else(|e| panic!("https://{authority}/x: {e}"));
            assert_eq!(url.port_or_known_default(), Some(port), "{authority}");
        }
    }

    #[tokio::test]
    async fn allow_all_allows_every_purl() {
        let purl = Purl::from_raw("pkg:npm/express@4.18.2");
        assert_eq!(AllowAll.decide(&purl).await, Decision::Allow);
    }

    #[test]
    fn bind_reports_its_local_addr() {
        use crate::proxy::ca::{CaPaths, CertificateAuthority};
        let dir = tempfile::TempDir::new().unwrap();
        let ca =
            CertificateAuthority::create("cscf-ca", &CaPaths::in_directory(dir.path())).unwrap();
        let proxy = Proxy::bind(
            "127.0.0.1:0",
            Arc::new(ca),
            Timeouts::defaults(),
            RetryPolicy::default(),
        )
        .unwrap();
        let addr = proxy.local_addr().unwrap();
        assert_eq!(addr.ip().to_string(), "127.0.0.1");
        assert_ne!(
            addr.port(),
            0,
            "an ephemeral port should have been assigned"
        );
    }

    /// An unserved loopback port: connecting to it fails fast (connection
    /// refused) without a timeout, so it yields a non-timeout transport error.
    fn unused_loopback_url() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        format!("http://{addr}/whatever")
    }

    #[tokio::test]
    async fn upstream_timeout_maps_to_504() {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(50))
            .build()
            .unwrap();
        // TEST-NET-1 (RFC 5737) is reserved and non-routable, so the connect
        // stalls until the connect_timeout fires — a timeout error.
        let error = client
            .get("http://192.0.2.1/never")
            .send()
            .await
            .expect_err("connect must time out");
        assert!(error.is_timeout(), "expected a timeout error: {error:?}");
        let response = upstream_error_response(&error, 0);
        assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
    }

    #[tokio::test]
    async fn upstream_transport_failure_maps_to_502() {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let error = client
            .get(unused_loopback_url())
            .send()
            .await
            .expect_err("connection must be refused");
        assert!(
            !error.is_timeout(),
            "expected a non-timeout transport error: {error:?}"
        );
        let response = upstream_error_response(&error, 0);
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    }

    #[test]
    fn gateway_timeout_is_504() {
        assert_eq!(gateway_timeout(2).status(), StatusCode::GATEWAY_TIMEOUT);
    }

    // The relay tests below exercise `relay_with_retries` — the
    // retryable-request path — directly against an httpmock server. The
    // upstream leg is a plain reqwest call, so a plaintext mock is a faithful
    // stand-in for a registry without needing to make the client trust a mock
    // TLS cert (which would require a test-only seam the product deliberately
    // does not have).

    use http_body_util::BodyExt;
    use httpmock::{Method as MockMethod, MockServer};

    async fn drain(response: Response<ProxyBody>) -> (StatusCode, Vec<u8>) {
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body collects")
            .to_bytes()
            .to_vec();
        (status, bytes)
    }

    fn test_client() -> reqwest::Client {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn relays_a_200_body_byte_for_byte() {
        let server = MockServer::start_async().await;
        let payload = b"\x1f\x8b\x08\x00 arbitrary bytes, some non-utf8 \xff\xfe\x00";
        let mock = server
            .mock_async(|when, then| {
                when.method(MockMethod::GET).path("/pkg.tgz");
                then.status(200)
                    .header("content-type", "application/octet-stream")
                    .body(payload);
            })
            .await;

        let response = relay_with_retries(
            &test_client(),
            hyper::Method::GET,
            hyper::HeaderMap::new(),
            format!("{}/pkg.tgz", server.base_url()),
            RetryPolicy::default(),
            Duration::ZERO,
        )
        .await;

        mock.assert_async().await;
        let (status, body) = drain(response).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, payload);
    }

    #[tokio::test]
    async fn retries_a_502_then_succeeds() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let server = MockServer::start_async().await;
        // Deterministic sequencing via a captured counter: the first upstream
        // call gets a 502 (a transient upstream-leg failure, retryable), the next
        // a 200. A `respond_with` closure keeps this stateful without native
        // response sequencing. (503 is deliberately NOT used here — it is a
        // throttle that relays rather than retries.)
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let seen = std::sync::Arc::clone(&calls);
        let mock = server
            .mock_async(move |when, then| {
                when.method(MockMethod::GET).path("/flaky");
                let seen = std::sync::Arc::clone(&seen);
                then.respond_with(move |_req| {
                    let n = seen.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        httpmock::HttpMockResponse::builder().status(502).build()
                    } else {
                        httpmock::HttpMockResponse::builder()
                            .status(200)
                            .body(b"recovered".to_vec())
                            .build()
                    }
                });
            })
            .await;

        let response = relay_with_retries(
            &test_client(),
            hyper::Method::GET,
            hyper::HeaderMap::new(),
            format!("{}/flaky", server.base_url()),
            RetryPolicy::default(),
            Duration::ZERO,
        )
        .await;

        let (status, body) = drain(response).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2, "expected one retry");
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, b"recovered");
        let _ = mock;
    }

    #[tokio::test]
    async fn a_throttle_503_is_relayed_not_retried() {
        let server = MockServer::start_async().await;
        let mock = server
            .mock_async(|when, then| {
                when.method(MockMethod::GET).path("/throttled");
                then.status(503).body("slow down");
            })
            .await;

        let response = relay_with_retries(
            &test_client(),
            hyper::Method::GET,
            hyper::HeaderMap::new(),
            format!("{}/throttled", server.base_url()),
            RetryPolicy::default(),
            Duration::ZERO,
        )
        .await;

        // Exactly one upstream call: a throttle is the registry's backpressure to
        // the real client, so it is relayed to the package manager, not retried.
        mock.assert_calls_async(1).await;
        let (status, body) = drain(response).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body, b"slow down");
    }

    #[tokio::test]
    async fn a_non_retryable_500_is_relayed_unchanged() {
        let server = MockServer::start_async().await;
        let mock = server
            .mock_async(|when, then| {
                when.method(MockMethod::GET).path("/boom");
                then.status(500).body("app error");
            })
            .await;

        let response = relay_with_retries(
            &test_client(),
            hyper::Method::GET,
            hyper::HeaderMap::new(),
            format!("{}/boom", server.base_url()),
            RetryPolicy::default(),
            Duration::ZERO,
        )
        .await;

        mock.assert_calls_async(1).await;
        let (status, body) = drain(response).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body, b"app error");
    }

    #[tokio::test]
    async fn a_chunked_upstream_body_is_relayed_intact() {
        // Keep-alive/framing audit: reqwest decodes chunked transfer-encoding
        // before handing us the body via bytes_stream(). We copy the upstream
        // headers verbatim and let hyper re-frame the streamed body downstream.
        // This asserts the end-to-end result is the intact decoded body with a
        // correct status — i.e. no double-encoding or truncation from forwarding
        // a Transfer-Encoding header alongside an already-decoded stream.
        let server = MockServer::start_async().await;
        let payload: Vec<u8> = (0..10_000u32).map(|i| (i % 256) as u8).collect();
        let expected = payload.clone();
        let mock = server
            .mock_async(move |when, then| {
                when.method(MockMethod::GET).path("/chunked");
                // A large body with no explicit Content-Length; httpmock/hyper
                // serve it with chunked transfer-encoding, which reqwest decodes.
                then.status(200)
                    .header("transfer-encoding", "chunked")
                    .body(payload.clone());
            })
            .await;

        let response = relay_with_retries(
            &test_client(),
            hyper::Method::GET,
            hyper::HeaderMap::new(),
            format!("{}/chunked", server.base_url()),
            RetryPolicy::default(),
            Duration::ZERO,
        )
        .await;

        mock.assert_async().await;
        let (status, body) = drain(response).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, expected, "chunked body must relay decoded and intact");
    }

    #[tokio::test]
    async fn a_slow_upstream_past_the_total_deadline_returns_504() {
        let server = MockServer::start_async().await;
        let mock = server
            .mock_async(|when, then| {
                when.method(MockMethod::GET).path("/slow");
                then.status(200)
                    .delay(Duration::from_secs(2))
                    .body("too late");
            })
            .await;

        let response = relay_with_retries(
            &test_client(),
            hyper::Method::GET,
            hyper::HeaderMap::new(),
            format!("{}/slow", server.base_url()),
            RetryPolicy::default(),
            Duration::from_millis(150), // total deadline well under the 2s delay
        )
        .await;

        let (status, _body) = drain(response).await;
        assert_eq!(
            status,
            StatusCode::GATEWAY_TIMEOUT,
            "an upstream slower than the total deadline must yield 504"
        );
        // Best-effort: the deadline fired before the mock could serve a body.
        let _ = mock;
    }

    struct BlockAll;

    impl ArtifactPolicy for BlockAll {
        async fn decide(&self, _purl: &Purl) -> Decision {
            Decision::Block {
                reason: "MALICIOUS_PACKAGE".to_string(),
            }
        }
    }

    fn manager(name: &str) -> &'static dyn PackageManager {
        crate::pm::find(name).expect("a registered manager")
    }

    fn empty_log() -> SharedLog {
        Arc::new(Mutex::new(SessionLog::default()))
    }

    fn uninspected_urls(log: &SharedLog) -> Vec<String> {
        let log = log.lock().unwrap();
        log.uninspected.iter().map(|r| r.url.clone()).collect()
    }

    #[tokio::test]
    async fn a_query_string_does_not_hide_a_recognized_artifact() {
        let log = empty_log();
        let response = inspect(
            "registry.yarnpkg.com",
            "/fs/-/fs-0.0.1-security.tgz?x=1",
            manager("npm"),
            &BlockAll,
            &log,
        )
        .await;

        assert_eq!(response.map(|r| r.status()), Some(StatusCode::FORBIDDEN));
        assert_eq!(log.lock().unwrap().blocks.len(), 1);
    }

    #[tokio::test]
    async fn an_unrecognized_redirect_target_is_recorded_as_uninspected() {
        let log = empty_log();
        let response = inspect(
            "cdn.npmmirror.com",
            "/packages/fs/0.0.1-security/fs-0.0.1-security.tgz",
            manager("npm"),
            &BlockAll,
            &log,
        )
        .await;

        assert!(response.is_none(), "an unrecognized download is relayed");
        assert_eq!(
            uninspected_urls(&log),
            ["https://cdn.npmmirror.com/packages/fs/0.0.1-security/fs-0.0.1-security.tgz"]
        );
    }

    #[tokio::test]
    async fn another_ecosystems_artifact_is_recorded_as_uninspected() {
        let log = empty_log();
        inspect(
            "registry.npmjs.org",
            "/fs/-/fs-0.0.1-security.tgz",
            manager("pip"),
            &BlockAll,
            &log,
        )
        .await;
        inspect(
            "files.pythonhosted.org",
            "/packages/b7/ce/six-1.17.0-py2.py3-none-any.whl",
            manager("npm"),
            &BlockAll,
            &log,
        )
        .await;

        assert_eq!(uninspected_urls(&log).len(), 2);
    }

    #[tokio::test]
    async fn an_artifact_any_adapter_recognizes_is_recorded_as_uninspected() {
        let log = empty_log();
        for (authority, path) in [
            ("static.crates.io", "/crates/libc/0.2.189/download"),
            (
                "files.pythonhosted.org",
                "/packages/source/s/six/six-1.17.0.tar.bz2",
            ),
            (
                "repo.maven.apache.org",
                "/maven2/org/apache/xmlgraphics/batik-anim/1.9.1/batik-anim-1.9.1.pom",
            ),
        ] {
            let response = inspect(authority, path, manager("npm"), &BlockAll, &log).await;
            assert!(response.is_none(), "{path} is relayed");
        }

        assert_eq!(uninspected_urls(&log).len(), 3);
    }

    #[tokio::test]
    async fn a_percent_encoded_suffix_is_recorded_as_uninspected() {
        let log = empty_log();
        for path in [
            "/packages/fs/0.0.1-security/fs-0.0.1-security%2Etgz",
            "/packages/fs/0.0.1-security/fs-0.0.1-security%2etgz",
        ] {
            let response = inspect("tarballs.example", path, manager("npm"), &BlockAll, &log).await;
            assert!(response.is_none(), "{path} is relayed");
        }

        assert_eq!(
            uninspected_urls(&log),
            [
                "https://tarballs.example/packages/fs/0.0.1-security/fs-0.0.1-security%2Etgz",
                "https://tarballs.example/packages/fs/0.0.1-security/fs-0.0.1-security%2etgz",
            ]
        );
    }

    #[tokio::test]
    async fn index_requests_are_not_recorded() {
        let log = empty_log();
        for (manager_name, path) in [("npm", "/fs"), ("pip", "/simple/six/")] {
            let response = inspect(
                "registry.example",
                path,
                manager(manager_name),
                &BlockAll,
                &log,
            )
            .await;
            assert!(response.is_none());
        }

        assert!(uninspected_urls(&log).is_empty());
    }

    #[tokio::test]
    async fn an_uninspected_url_is_recorded_without_its_query() {
        let log = empty_log();
        inspect(
            "cdn.example",
            "/pkg-1.0.0.tgz?token=secret",
            manager("npm"),
            &BlockAll,
            &log,
        )
        .await;

        assert_eq!(
            uninspected_urls(&log),
            ["https://cdn.example/pkg-1.0.0.tgz"]
        );
    }
}
