// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Lifecycle for one package-manager inspection run.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use tracing::{debug, error};

use crate::decision::DecisionClient;
use crate::pm::{InterceptionKind, InterceptionMode, PackageManager};
use crate::proxy::ca::{CaPaths, CertificateAuthority};
use crate::proxy::engine::{Proxy, SessionLog, SharedLog};
use crate::proxy::facade::Facade;
use crate::proxy::policy::{UnknownAction, VerdictPolicy};
use crate::proxy::retry::RetryPolicy;
use crate::proxy::timeouts::Timeouts;

/// Exit code for a run whose child succeeded with nothing blocked, but where at
/// least one package was installed without a verdict.
pub const UNVERIFIED_EXIT_CODE: u8 = 3;

/// A live inspection backend and its child configuration.
pub struct InspectionSession {
    mode: InterceptionMode,
    active: ActiveSession,
}

impl std::fmt::Debug for InspectionSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("InspectionSession")
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

/// Resources that must outlive the proxy thread.
struct ActiveSession {
    log: SharedLog,
    shutdown: Arc<AtomicBool>,
    // Set when a fatal listener failure ends inspection without a panic.
    proxy_failed: Arc<AtomicBool>,
    server: Option<JoinHandle<()>>,
    // Must outlive the joined server thread so teardown aborts detached connection tasks.
    _runtime: tokio::runtime::Runtime,
}

impl InspectionSession {
    /// Starts the manager's selected backend, checking packages against the
    /// decision service. Rejects an unsupported forced backend.
    pub fn start(
        forced_kind: Option<InterceptionKind>,
        manager: &'static dyn PackageManager,
        workspace_dir: &Path,
    ) -> Result<Self, String> {
        let kind = Self::select_interception_kind(forced_kind, manager)?;

        match kind {
            InterceptionKind::TlsProxy => Self::start_tls(manager, workspace_dir),
            InterceptionKind::RegistryProxy => Self::start_registry(manager),
        }
    }

    fn select_interception_kind(
        forced_kind: Option<InterceptionKind>,
        manager: &dyn PackageManager,
    ) -> Result<InterceptionKind, String> {
        let kind = forced_kind.unwrap_or_else(|| manager.preferred_interception());
        if manager.supported_interceptions().contains(&kind) {
            Ok(kind)
        } else {
            Err(format!(
                "{} does not support {kind} interception",
                manager.id()
            ))
        }
    }

    fn start_tls(
        manager: &'static dyn PackageManager,
        workspace_dir: &Path,
    ) -> Result<Self, String> {
        let (runtime, policy, timeouts) = Self::runtime_and_policy()?;

        let ca_paths = CaPaths::in_directory(workspace_dir);
        let ca = CertificateAuthority::create("cscf-ca", &ca_paths)
            .map_err(|error| error.to_string())?;
        let ca_certificate_path = ca.certificate_path().to_path_buf();

        let proxy = Proxy::bind(
            "127.0.0.1:0",
            Arc::new(ca),
            timeouts,
            RetryPolicy::from_env(),
        )
        .map_err(|error| format!("bind: {error}"))?;
        let proxy_address = proxy
            .local_addr()
            .map_err(|error| format!("local_addr: {error}"))?
            .to_string();

        let mode = InterceptionMode::TlsProxy {
            proxy_address: proxy_address.clone(),
            ca_certificate_path: ca_certificate_path.clone(),
        };
        debug!(
            proxy_address = %proxy_address,
            ca = %ca_certificate_path.display(),
            "TLS inspection proxy listening"
        );

        let backend = "inspection proxy";
        Ok(Self::spawn(runtime, mode, move |log, shutdown, failed| {
            Box::pin(async move {
                if let Err(error) = proxy.serve_until(manager, policy, log, shutdown).await {
                    error!("{backend} stopped unexpectedly: {error}");
                    failed.store(true, Ordering::Release);
                }
            })
        }))
    }

    fn start_registry(manager: &'static dyn PackageManager) -> Result<Self, String> {
        // Go is the only manager with an implemented registry facade. Other
        // managers may declare RegistryProxy support, but no backend speaks their
        // protocol yet, so registry mode fails honestly for them rather than
        // forwarding their requests to Go's upstream. Select per manager here when
        // a second facade lands.
        if manager.id() != "go" {
            return Err(format!(
                "registry-proxy interception is unsupported for {}",
                manager.id()
            ));
        }

        let (runtime, policy, timeouts) = Self::runtime_and_policy()?;
        let facade = Facade::bind(
            "127.0.0.1:0",
            timeouts,
            Box::new(crate::pm::go::upstream_url),
            crate::pm::go::FACADE_BLOCK_STATUS,
        )
        .map_err(|error| format!("bind: {error}"))?;
        let facade_address = facade
            .local_addr()
            .map_err(|error| format!("local_addr: {error}"))?
            .to_string();
        let registry_url = format!("http://{facade_address}");

        let mode = InterceptionMode::RegistryProxy {
            registry_url: registry_url.clone(),
            ca_certificate_path: None,
        };
        debug!(
            manager = manager.id(),
            registry_url = %registry_url,
            "registry facade listening"
        );

        let backend = "inspection facade";
        Ok(Self::spawn(runtime, mode, move |log, shutdown, failed| {
            Box::pin(async move {
                if let Err(error) = facade.serve_until(manager, policy, log, shutdown).await {
                    error!("{backend} stopped unexpectedly: {error}");
                    failed.store(true, Ordering::Release);
                }
            })
        }))
    }

    /// Build the async runtime and verdict policy shared by both backends.
    ///
    /// A configuration failure here prevents an uninspected run; a per-lookup
    /// timeout is handled by the policy, not here.
    fn runtime_and_policy() -> Result<
        (
            tokio::runtime::Runtime,
            VerdictPolicy<DecisionClient>,
            Timeouts,
        ),
        String,
    > {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("could not start async runtime: {e}"))?;
        let timeouts = Timeouts::from_env();
        let client = runtime.block_on(DecisionClient::new());
        let on_unknown = UnknownAction::from_env();
        debug!(?on_unknown, "verdict policy");
        let policy = VerdictPolicy::with_timeout(client, on_unknown, timeouts.verdict_lookup);
        Ok((runtime, policy, timeouts))
    }

    /// Spawn a backend's serve loop on a thread and assemble the session.
    ///
    /// `serve` builds the backend future from the shared log, shutdown flag, and
    /// a failure flag it sets if the loop ends abnormally — the one part that
    /// differs between the TLS proxy and the registry facade.
    fn spawn<F>(runtime: tokio::runtime::Runtime, mode: InterceptionMode, serve: F) -> Self
    where
        F: FnOnce(
            SharedLog,
            Arc<AtomicBool>,
            Arc<AtomicBool>,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>,
    {
        let log: SharedLog = Arc::new(Mutex::new(SessionLog::default()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let proxy_failed = Arc::new(AtomicBool::new(false));
        let future = serve(
            Arc::clone(&log),
            Arc::clone(&shutdown),
            Arc::clone(&proxy_failed),
        );
        // Drive the async loop without exposing an async session API.
        let runtime_handle = runtime.handle().clone();
        let server = thread::spawn(move || runtime_handle.block_on(future));
        Self {
            mode,
            active: ActiveSession {
                log,
                shutdown,
                proxy_failed,
                server: Some(server),
                _runtime: runtime,
            },
        }
    }

    /// Returns this session's interception configuration.
    pub fn mode(&self) -> Option<&InterceptionMode> {
        Some(&self.mode)
    }

    /// Stops inspection, reports observations, and returns the final exit code.
    pub fn finish(mut self, child_code: i32) -> std::process::ExitCode {
        let joined_panicked = self.stop();
        let active = &self.active;
        // Preserve recorded blocks after a panic and fail closed.
        let (log, lock_poisoned) = match active.log.lock() {
            Ok(log) => (log, false),
            Err(poisoned) => (poisoned.into_inner(), true),
        };
        let proxy_failed =
            joined_panicked || lock_poisoned || active.proxy_failed.load(Ordering::Acquire);

        if !log.audit_denials.is_empty() {
            eprintln!(
                "\ncscf: ⚠ {} package(s) would be blocked once policy is enforced (audit mode):",
                log.audit_denials.len()
            );
            for record in &log.audit_denials {
                eprintln!("    • {} — {}", record.package, record.reason);
            }
        }

        if !log.unverified.is_empty() {
            eprintln!(
                "\ncscf: ⚠ {} package(s) were installed WITHOUT a verdict (not protected):",
                log.unverified.len()
            );
            for record in &log.unverified {
                eprintln!("    • {} — {}", record.package, record.reason);
            }
        }

        if !log.uninspected.is_empty() {
            eprintln!(
                "\ncscf: ⚠ {} download(s) were not recognized as packages and were relayed \
                 WITHOUT a verdict (not protected):",
                log.uninspected.len()
            );
            for record in &log.uninspected {
                eprintln!("    • {}", record.url);
            }
        }

        if !log.blocks.is_empty() {
            eprintln!("\ncscf: ⛔ blocked {} package(s):", log.blocks.len());
            for record in &log.blocks {
                eprintln!("    • {} — {}", record.package, record.reason);
            }
            return std::process::ExitCode::FAILURE;
        }

        if proxy_failed {
            eprintln!(
                "\ncscf: ⚠ the inspection proxy terminated abnormally; \
                 this run may not have been fully inspected"
            );
            return std::process::ExitCode::FAILURE;
        }

        let any_unverified = !log.unverified.is_empty() || !log.uninspected.is_empty();
        let exit_code = exit_code_for(child_code, any_unverified);
        if child_code == 0 && any_unverified {
            eprintln!(
                "\ncscf: exiting {UNVERIFIED_EXIT_CODE} because the install succeeded \
                 but was not fully verified"
            );
        }
        exit_code
    }

    // Returns whether the server thread panicked.
    fn stop(&mut self) -> bool {
        let active = &mut self.active;
        active.shutdown.store(true, Ordering::Release);
        // `server` is optional so `finish` and `Drop` can both stop the session.
        match active.server.take() {
            Some(server) => server.join().is_err(),
            None => false,
        }
    }
}

impl Drop for InspectionSession {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// The exit code for a run with nothing blocked: a failed child's own code wins,
/// then [`UNVERIFIED_EXIT_CODE`] if any package went unverified, else success.
fn exit_code_for(child_code: i32, any_unverified: bool) -> std::process::ExitCode {
    if child_code == 0 && any_unverified {
        std::process::ExitCode::from(UNVERIFIED_EXIT_CODE)
    } else {
        exit_code_from(child_code)
    }
}

/// Converts a child status without allowing a narrowed nonzero code to become success.
fn exit_code_from(child_code: i32) -> std::process::ExitCode {
    let byte = child_code as u8;
    let byte = if child_code != 0 && byte == 0 {
        1
    } else {
        byte
    };
    std::process::ExitCode::from(byte)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::PkgRequest;
    use crate::pm::{InterceptionMode, LaunchWorkspace, PreparationError, PreparedLaunch, find};
    use crate::purl::Purl;

    #[derive(Debug)]
    struct RegistryOnlyManager;

    static REGISTRY_ONLY: RegistryOnlyManager = RegistryOnlyManager;

    #[test]
    fn registered_adapters_choose_tls_by_default_and_accept_registry_when_forced() {
        for executable in ["npm", "pip", "pip3.12"] {
            let manager = find(executable).expect("registered package manager");
            assert_eq!(
                InspectionSession::select_interception_kind(None, manager).unwrap(),
                InterceptionKind::TlsProxy,
                "{executable} should retain TLS as its automatic choice"
            );
            assert_eq!(
                InspectionSession::select_interception_kind(
                    Some(InterceptionKind::RegistryProxy),
                    manager,
                )
                .unwrap(),
                InterceptionKind::RegistryProxy,
                "{executable} should declare registry configuration support"
            );
        }
    }

    #[test]
    fn forcing_registry_for_npm_or_pip_fails_until_a_facade_exists() {
        // npm/pip declare RegistryProxy support (kind selection accepts it), but
        // only Go has a facade backend — so starting registry mode for them must
        // still fail rather than forward their requests to Go's upstream.
        let workspace = tempfile::TempDir::new().unwrap();
        for executable in ["npm", "pip"] {
            let manager = find(executable).expect("registered package manager");
            let error = InspectionSession::start(
                Some(InterceptionKind::RegistryProxy),
                manager,
                workspace.path(),
            )
            .expect_err("registry mode must be unsupported for a manager without a facade");
            assert!(error.contains("unsupported"), "{executable}: {error}");
        }
    }

    impl PackageManager for RegistryOnlyManager {
        fn id(&self) -> &'static str {
            "fake-registry-only"
        }

        fn matches(&self, executable: &str) -> bool {
            executable == "fake-registry-only"
        }

        fn preferred_interception(&self) -> InterceptionKind {
            InterceptionKind::RegistryProxy
        }

        fn supported_interceptions(&self) -> &'static [InterceptionKind] {
            &[InterceptionKind::RegistryProxy]
        }

        fn prepare_launch(
            &self,
            request: &PkgRequest,
            _interception: Option<&InterceptionMode>,
            _workspace: &mut LaunchWorkspace,
        ) -> Result<PreparedLaunch, PreparationError> {
            Ok(PreparedLaunch::from_request(request))
        }

        fn recognize_artifact(&self, _request_path: &str) -> Option<Purl> {
            None
        }
    }

    #[test]
    fn preferred_registry_for_a_manager_without_a_facade_fails_honestly() {
        let workspace = tempfile::TempDir::new().unwrap();
        let error = InspectionSession::start(None, &REGISTRY_ONLY, workspace.path())
            .expect_err("registry mode must be unsupported without an implemented facade");
        assert!(error.contains("fake-registry-only"), "{error}");
        assert!(error.contains("unsupported"), "{error}");
    }

    #[test]
    fn forcing_registry_for_a_manager_without_a_facade_fails_honestly() {
        let workspace = tempfile::TempDir::new().unwrap();
        let error = InspectionSession::start(
            Some(InterceptionKind::RegistryProxy),
            &REGISTRY_ONLY,
            workspace.path(),
        )
        .expect_err("forced registry must be unsupported without an implemented facade");
        assert!(error.contains("unsupported"), "{error}");
    }

    #[test]
    fn go_starts_a_registry_facade() {
        let go = find("go").expect("go adapter is registered");
        let workspace = tempfile::TempDir::new().unwrap();
        let session = InspectionSession::start(None, go, workspace.path())
            .expect("go must start the registry facade");
        match session.mode() {
            Some(InterceptionMode::RegistryProxy { registry_url, .. }) => {
                assert!(
                    registry_url.starts_with("http://127.0.0.1:"),
                    "{registry_url}"
                );
            }
            other => panic!("expected a RegistryProxy mode, got {other:?}"),
        }
    }

    #[test]
    fn npm_starts_a_tls_proxy_session() {
        let npm = find("npm").expect("npm adapter is registered");
        let workspace = tempfile::TempDir::new().unwrap();
        let session = InspectionSession::start(None, npm, workspace.path())
            .expect("npm must start the TLS proxy");
        match session.mode() {
            Some(InterceptionMode::TlsProxy {
                proxy_address,
                ca_certificate_path,
            }) => {
                assert!(proxy_address.starts_with("127.0.0.1:"), "{proxy_address}");
                assert!(
                    ca_certificate_path.starts_with(workspace.path()),
                    "CA must be minted under the session workspace: {}",
                    ca_certificate_path.display()
                );
            }
            other => panic!("expected a TlsProxy mode, got {other:?}"),
        }
    }

    #[test]
    fn forcing_an_unsupported_backend_is_rejected_before_startup() {
        let workspace = tempfile::TempDir::new().unwrap();
        let error = InspectionSession::start(
            Some(InterceptionKind::TlsProxy),
            &REGISTRY_ONLY,
            workspace.path(),
        )
        .expect_err("an unsupported forced backend must be rejected");
        assert!(error.contains("does not support"), "{error}");
        assert!(error.contains("tls-proxy"), "{error}");
    }

    #[test]
    fn exit_code_preserves_failure_through_truncation() {
        assert_eq!(
            format!("{:?}", exit_code_from(0)),
            format!("{:?}", std::process::ExitCode::from(0))
        );
        assert_eq!(
            format!("{:?}", exit_code_from(1)),
            format!("{:?}", std::process::ExitCode::from(1))
        );
        assert_eq!(
            format!("{:?}", exit_code_from(256)),
            format!("{:?}", std::process::ExitCode::from(1))
        );
        assert_eq!(
            format!("{:?}", exit_code_from(0xC000_0000u32 as i32)),
            format!("{:?}", std::process::ExitCode::from(1))
        );
    }

    #[test]
    fn unverified_packages_make_a_successful_run_exit_unverified() {
        assert_eq!(
            format!("{:?}", exit_code_for(0, true)),
            format!("{:?}", std::process::ExitCode::from(UNVERIFIED_EXIT_CODE))
        );
        assert_eq!(
            format!("{:?}", exit_code_for(0, false)),
            format!("{:?}", std::process::ExitCode::SUCCESS)
        );
    }

    #[test]
    fn a_failed_child_keeps_its_own_code_over_unverified() {
        assert_eq!(
            format!("{:?}", exit_code_for(101, true)),
            format!("{:?}", std::process::ExitCode::from(101))
        );
    }
}
