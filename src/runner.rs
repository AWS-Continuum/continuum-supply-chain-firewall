// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Spawns prepared package-manager processes, relays interruptions to them, and
//! normalizes their exit status.

use std::ffi::OsStr;
use std::path::PathBuf;
use std::process::Command;

use tokio::sync::mpsc;
use tracing::debug;

use crate::pm::PreparedLaunch;

/// Exit code for a run stopped by Ctrl-C (SIGINT), following the shell's
/// 128 + signal number convention.
pub const INTERRUPTED_EXIT_CODE: i32 = 130;

/// Exit code for a run stopped by SIGTERM.
#[cfg(unix)]
pub const TERMINATED_EXIT_CODE: i32 = 143;

/// Resolves explicit paths unchanged and bare commands via PATH/PATHEXT without CWD lookup.
///
/// Excluding the working directory prevents a project-local launcher from hijacking a run.
pub(crate) fn resolve_program(program: &OsStr) -> Result<PathBuf, std::io::Error> {
    if is_explicit_path(program) {
        return Ok(PathBuf::from(program));
    }

    which::which_global(program)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::NotFound, error.to_string()))
}

fn is_explicit_path(program: &OsStr) -> bool {
    std::path::Path::new(program).components().count() > 1
}

/// Why a child process could not run to completion.
#[derive(Debug)]
pub enum RunError {
    /// The program could not be launched.
    Spawn {
        /// Program cscf attempted to launch.
        program: String,
        /// Underlying OS error.
        source: std::io::Error,
    },
    /// cscf could not wait for a launched child.
    Wait(std::io::Error),
}

impl std::fmt::Display for RunError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Spawn { program, source } => {
                write!(
                    formatter,
                    "failed to run '{program}' (is it installed and on PATH?): {source}"
                )
            }
            Self::Wait(source) => write!(formatter, "failed waiting for child process: {source}"),
        }
    }
}

impl std::error::Error for RunError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Spawn { source, .. } | Self::Wait(source) => Some(source),
        }
    }
}

/// A signal asking cscf to stop the run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Interruption {
    Interrupt,
    #[cfg(unix)]
    Terminate,
}

impl Interruption {
    fn exit_code(self) -> i32 {
        match self {
            Interruption::Interrupt => INTERRUPTED_EXIT_CODE,
            #[cfg(unix)]
            Interruption::Terminate => TERMINATED_EXIT_CODE,
        }
    }
}

/// Handlers that keep SIGINT and SIGTERM (Ctrl-C on Windows) from ending cscf
/// before it cleans up after the run.
///
/// Install them before creating anything the run must remove.
#[derive(Debug)]
pub struct Interrupts {
    runtime: tokio::runtime::Runtime,
    received: mpsc::UnboundedReceiver<Interruption>,
}

impl Interrupts {
    /// Installs the handlers for the rest of the process's life.
    pub fn install() -> std::io::Result<Self> {
        let (interrupts, sender) = Self::unconnected()?;
        let mut signals = {
            let _runtime = interrupts.runtime.enter();
            Signals::install()?
        };
        interrupts.runtime.spawn(async move {
            while let Some(interruption) = signals.next().await {
                if sender.send(interruption).is_err() {
                    break;
                }
            }
        });
        Ok(interrupts)
    }

    /// Interrupts fed by the returned sender instead of by signals.
    fn unconnected() -> std::io::Result<(Self, mpsc::UnboundedSender<Interruption>)> {
        // A worker thread, so a signal that arrives before the child starts is
        // already in the channel when `run_command` checks it.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()?;
        let (sender, received) = mpsc::unbounded_channel();
        Ok((Self { runtime, received }, sender))
    }

    /// The first interruption received since the last call.
    fn take_received(&mut self) -> Option<Interruption> {
        let mut first = None;
        while let Ok(interruption) = self.received.try_recv() {
            first.get_or_insert(interruption);
        }
        first
    }
}

#[cfg(unix)]
struct Signals {
    interrupt: tokio::signal::unix::Signal,
    terminate: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl Signals {
    fn install() -> std::io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }

    async fn next(&mut self) -> Option<Interruption> {
        tokio::select! {
            Some(()) = self.interrupt.recv() => Some(Interruption::Interrupt),
            Some(()) = self.terminate.recv() => Some(Interruption::Terminate),
            else => None,
        }
    }
}

#[cfg(windows)]
struct Signals {
    ctrl_c: tokio::signal::windows::CtrlC,
}

#[cfg(windows)]
impl Signals {
    fn install() -> std::io::Result<Self> {
        Ok(Self {
            ctrl_c: tokio::signal::windows::ctrl_c()?,
        })
    }

    async fn next(&mut self) -> Option<Interruption> {
        self.ctrl_c.recv().await.map(|()| Interruption::Interrupt)
    }
}

#[cfg(test)]
fn run<P, A, S>(program: P, arguments: A, interrupts: &mut Interrupts) -> Result<i32, RunError>
where
    P: AsRef<OsStr>,
    A: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let program_display = program.as_ref().to_string_lossy().into_owned();
    let resolved = resolve_program(program.as_ref()).map_err(|source| RunError::Spawn {
        program: program_display.clone(),
        source,
    })?;
    let mut command = Command::new(resolved);
    command.args(arguments);
    run_command(command, &program_display, interrupts)
}

/// Runs a prepared launch and returns its normalized exit code.
///
/// An interruption received before the launch skips it. One received while the
/// child runs is relayed to it and waited out. Either way, the returned code
/// reports the interruption.
pub fn run_prepared(launch: &PreparedLaunch, interrupts: &mut Interrupts) -> Result<i32, RunError> {
    let resolved =
        resolve_program(OsStr::new(&launch.program)).map_err(|source| RunError::Spawn {
            program: launch.program.clone(),
            source,
        })?;
    let mut command = Command::new(resolved);
    launch.apply(&mut command);
    run_command(command, &launch.program, interrupts)
}

// Call only after `resolve_program` enforces the command-resolution policy.
fn run_command(
    command: Command,
    program_display: &str,
    interrupts: &mut Interrupts,
) -> Result<i32, RunError> {
    if let Some(interruption) = interrupts.take_received() {
        debug!(
            ?interruption,
            "interrupted before starting {program_display}"
        );
        return Ok(interruption.exit_code());
    }

    let Interrupts { runtime, received } = interrupts;
    let (status, interruption) = runtime.block_on(async {
        let mut child = tokio::process::Command::from(command)
            .spawn()
            .map_err(|source| RunError::Spawn {
                program: program_display.to_string(),
                source,
            })?;
        debug!(pid = child.id(), "started {program_display}");

        let mut first_interruption = None;
        loop {
            tokio::select! {
                status = child.wait() => {
                    return status
                        .map(|status| (status, first_interruption))
                        .map_err(RunError::Wait);
                }
                Some(interruption) = received.recv() => {
                    debug!(?interruption, "waiting for {program_display} to exit");
                    first_interruption.get_or_insert(interruption);
                    #[cfg(unix)]
                    forward_sigterm(interruption, &child);
                }
            }
        }
    })?;

    Ok(match interruption.or_else(|| interrupts.take_received()) {
        Some(interruption) => interruption.exit_code(),
        None => exit_code_from_status(status),
    })
}

#[cfg(unix)]
fn forward_sigterm(interruption: Interruption, child: &tokio::process::Child) {
    use rustix::process::{Pid, Signal, kill_process};

    // The terminal sends Ctrl-C to the whole process group, child included.
    if interruption != Interruption::Terminate {
        return;
    }
    // `id` is None once the child is reaped, so a reused PID is never signaled.
    let Some(pid) = child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .and_then(Pid::from_raw)
    else {
        return;
    };
    if let Err(error) = kill_process(pid, Signal::TERM) {
        debug!("could not forward SIGTERM: {error}");
    }
}

fn exit_code_from_status(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            // Mirror the shell convention for a signal-terminated child.
            return 128 + signal;
        }
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interrupts() -> Interrupts {
        Interrupts::unconnected().unwrap().0
    }

    #[cfg(unix)]
    #[test]
    fn runs_a_successful_command() {
        assert_eq!(
            run("true", std::iter::empty::<&str>(), &mut interrupts()).unwrap(),
            0
        );
    }

    #[cfg(windows)]
    #[test]
    fn runs_a_successful_command() {
        assert_eq!(
            run("cmd", ["/C", "exit", "0"], &mut interrupts()).unwrap(),
            0
        );
    }

    #[cfg(unix)]
    #[test]
    fn mirrors_a_nonzero_exit_code() {
        assert_eq!(
            run("false", std::iter::empty::<&str>(), &mut interrupts()).unwrap(),
            1
        );
    }

    #[cfg(windows)]
    #[test]
    fn mirrors_a_nonzero_exit_code() {
        assert_eq!(
            run("cmd", ["/C", "exit", "1"], &mut interrupts()).unwrap(),
            1
        );
    }

    #[cfg(unix)]
    #[test]
    fn passes_arguments_through() {
        assert_eq!(run("sh", ["-c", "exit 7"], &mut interrupts()).unwrap(), 7);
    }

    #[cfg(windows)]
    #[test]
    fn passes_arguments_through() {
        assert_eq!(
            run("cmd", ["/C", "exit", "7"], &mut interrupts()).unwrap(),
            7
        );
    }

    #[test]
    fn missing_program_is_a_not_found_spawn_error() {
        let error = run(
            "cscf-no-such-tool-xyz",
            std::iter::empty::<&str>(),
            &mut interrupts(),
        )
        .unwrap_err();
        let RunError::Spawn { source, .. } = &error else {
            panic!("expected a spawn error, got {error:?}");
        };
        assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn an_interruption_before_the_launch_skips_the_child() {
        let (mut interrupts, sender) = Interrupts::unconnected().unwrap();
        sender.send(Interruption::Interrupt).unwrap();
        let directory = tempfile::TempDir::new().unwrap();
        let marker = directory.path().join("started");

        #[cfg(unix)]
        let code = run("mkdir", [&marker], &mut interrupts).unwrap();
        #[cfg(windows)]
        let code = run(
            "cmd",
            [OsStr::new("/C"), OsStr::new("mkdir"), marker.as_os_str()],
            &mut interrupts,
        )
        .unwrap();

        assert_eq!(code, INTERRUPTED_EXIT_CODE);
        assert!(!marker.exists(), "the child should not have started");
    }

    #[cfg(unix)]
    #[test]
    fn sigterm_is_forwarded_to_the_child_and_reported() {
        let (mut interrupts, sender) = Interrupts::unconnected().unwrap();
        let started = std::time::Instant::now();
        let terminate = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(500));
            sender.send(Interruption::Terminate).unwrap();
        });

        let code = run("sleep", ["30"], &mut interrupts).unwrap();
        terminate.join().unwrap();

        assert_eq!(code, TERMINATED_EXIT_CODE);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "sleep should end on the forwarded SIGTERM, ran {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn an_explicit_path_is_returned_verbatim_without_resolution() {
        #[cfg(unix)]
        let explicit = "/opt/custom/bin/npm";
        #[cfg(windows)]
        let explicit = r"C:\tools\npm.cmd";
        assert!(is_explicit_path(OsStr::new(explicit)));
        assert_eq!(
            resolve_program(OsStr::new(explicit)).unwrap(),
            PathBuf::from(explicit)
        );
    }

    #[test]
    fn a_bare_name_resolves_to_an_absolute_executable() {
        #[cfg(unix)]
        let bare = "sh";
        #[cfg(windows)]
        let bare = "cmd";
        let resolved = resolve_program(OsStr::new(bare)).unwrap();
        assert!(
            resolved.is_absolute(),
            "resolved path should be absolute: {}",
            resolved.display()
        );
    }
}
