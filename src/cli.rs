// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Command-line parsing for the `cscf` supply-chain firewall.

use crate::logging::LogLevel;
use crate::pm::InterceptionKind;

/// Program name shown in usage and version output.
pub const PROGRAM: &str = "cscf";

/// The parsed result of a command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Invocation {
    /// Print usage and exit successfully.
    Help,
    /// Print the version and exit successfully.
    Version,
    /// Run a package-manager command through cscf.
    Pkg(PkgRequest),
}

/// A request to run a wrapped command through cscf.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PkgRequest {
    /// Package-manager executable to run.
    pub tool: String,
    /// Arguments forwarded to the package manager.
    pub args: Vec<String>,
    /// Logging verbosity for this run.
    pub log_level: LogLevel,
    /// User-selected interception backend, if any.
    pub forced_interception: Option<InterceptionKind>,
}

/// Why a command line could not be parsed into an [`Invocation`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// No wrapped command was given (e.g. bare `cscf`, or only flags).
    MissingCommand,
    /// A flag that requires a value was given without one.
    MissingFlagValue(String),
    /// An unrecognised flag appeared before the wrapped command.
    UnknownFlag(String),
    /// Both `--tls-proxy` and `--registry-proxy` were given; a run uses one
    /// backend.
    ConflictingInterception,
    /// `--log-level` was given a value that is not a known level name.
    InvalidLogLevel(String),
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ParseError::MissingCommand => write!(f, "no package-manager command given"),
            ParseError::MissingFlagValue(flag) => write!(f, "flag '{flag}' requires a value"),
            ParseError::UnknownFlag(flag) => write!(f, "unknown flag '{flag}'"),
            ParseError::ConflictingInterception => write!(
                f,
                "--tls-proxy and --registry-proxy cannot be combined; choose one"
            ),
            ParseError::InvalidLogLevel(value) => {
                write!(
                    f,
                    "unknown log level '{value}' (expected error, warn, info, debug, or trace)"
                )
            }
        }
    }
}

impl std::error::Error for ParseError {}

/// Parses cscf flags until a wrapped command, then forwards remaining arguments unchanged.
pub fn parse<I>(args: I) -> Result<Invocation, ParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut log_level = LogLevel::default();
    let mut forced_interception: Option<InterceptionKind> = None;
    let mut iter = args.into_iter();

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--help" | "-h" => return Ok(Invocation::Help),
            "--version" | "-V" => return Ok(Invocation::Version),
            "--debug" => log_level = LogLevel::Debug,
            _ if is_log_level_flag(&arg) => log_level = parse_log_level_flag(&arg, &mut iter)?,
            "--tls-proxy" => {
                set_forced_interception(&mut forced_interception, InterceptionKind::TlsProxy)?
            }
            "--registry-proxy" => {
                set_forced_interception(&mut forced_interception, InterceptionKind::RegistryProxy)?
            }
            _ if !arg.starts_with('-') => {
                let args: Vec<String> = iter.collect();
                return Ok(Invocation::Pkg(PkgRequest {
                    tool: arg,
                    args,
                    log_level,
                    forced_interception,
                }));
            }
            other => return Err(ParseError::UnknownFlag(other.to_string())),
        }
    }

    Err(ParseError::MissingCommand)
}

const LOG_LEVEL_FLAG: &str = "--log-level";

fn is_log_level_flag(arg: &str) -> bool {
    arg == LOG_LEVEL_FLAG || arg.starts_with("--log-level=")
}

/// Parse a `--log-level` flag's value, consuming the following argument when the
/// value is not attached with `=`.
fn parse_log_level_flag<I>(arg: &str, rest: &mut I) -> Result<LogLevel, ParseError>
where
    I: Iterator<Item = String>,
{
    let value = match arg.split_once('=') {
        Some((_, value)) => value.to_string(),
        None => rest
            .next()
            .ok_or_else(|| ParseError::MissingFlagValue(LOG_LEVEL_FLAG.to_string()))?,
    };
    value
        .parse()
        .map_err(|_| ParseError::InvalidLogLevel(value))
}

/// Records a forced backend, rejecting conflicting selections.
fn set_forced_interception(
    current: &mut Option<InterceptionKind>,
    requested: InterceptionKind,
) -> Result<(), ParseError> {
    match current {
        Some(existing) if *existing != requested => Err(ParseError::ConflictingInterception),
        _ => {
            *current = Some(requested);
            Ok(())
        }
    }
}

/// Returns usage text.
pub fn usage() -> String {
    format!(
        "\
{PROGRAM} — Continuum Supply Chain Firewall

USAGE:
    {PROGRAM} [OPTIONS] <package-manager> <args...>

EXAMPLES:
    {PROGRAM} npm install express
    {PROGRAM} pip install -r requirements.txt
    {PROGRAM} pip3 install requests

{PROGRAM} runs your normal install command and inspects recognized resolved
artifacts before forwarding them. A package the decision service denies is
blocked, and the block names its decision id; everything else installs
normally. Inspection is on by default; each package manager picks
its own backend unless you force one below.

OPTIONS:
    -h, --help            Print this help and exit.
    -V, --version         Print the version and exit.
        --log-level=LEVEL Logging verbosity: error, warn (default), info,
                          debug, or trace. RUST_LOG overrides it when set.
        --debug           Alias for --log-level=debug.
        --tls-proxy       Force the TLS-intercepting inspection proxy (the
                          client must trust the {PROGRAM} CA).
        --registry-proxy  Force the registry-facade backend for this manager.
    (--tls-proxy and --registry-proxy are mutually exclusive.)
"
    )
}

/// The version string, e.g. `cscf 0.1.0`.
pub fn version() -> String {
    format!("{PROGRAM} {}", env!("CARGO_PKG_VERSION"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_args(args: &[&str]) -> Result<Invocation, ParseError> {
        parse(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn help_flag_short_circuits() {
        assert_eq!(parse_args(&["--help"]), Ok(Invocation::Help));
        assert_eq!(parse_args(&["-h"]), Ok(Invocation::Help));
        assert_eq!(parse_args(&["--help", "npm"]), Ok(Invocation::Help));
    }

    #[test]
    fn version_flag_short_circuits() {
        assert_eq!(parse_args(&["--version"]), Ok(Invocation::Version));
        assert_eq!(parse_args(&["-V"]), Ok(Invocation::Version));
    }

    #[test]
    fn bare_invocation_is_missing_command() {
        assert_eq!(parse_args(&[]), Err(ParseError::MissingCommand));
        assert_eq!(parse_args(&["--debug"]), Err(ParseError::MissingCommand));
    }

    #[test]
    fn unknown_leading_flag_is_error() {
        assert_eq!(
            parse_args(&["--nope", "npm"]),
            Err(ParseError::UnknownFlag("--nope".to_string()))
        );
    }

    #[test]
    fn simple_run_request() {
        let inv = parse_args(&["npm", "install", "express"]).unwrap();
        assert_eq!(
            inv,
            Invocation::Pkg(PkgRequest {
                tool: "npm".to_string(),
                args: vec!["install".to_string(), "express".to_string()],
                log_level: LogLevel::default(),
                forced_interception: None,
            })
        );
    }

    #[test]
    fn debug_flag_is_consumed_before_command() {
        let inv = parse_args(&["--debug", "pip", "install", "requests"]).unwrap();
        assert_eq!(
            inv,
            Invocation::Pkg(PkgRequest {
                tool: "pip".to_string(),
                args: vec!["install".to_string(), "requests".to_string()],
                log_level: LogLevel::Debug,
                forced_interception: None,
            })
        );
    }

    #[test]
    fn log_level_flag_sets_the_level_before_command() {
        for (args, expected) in [
            (
                vec!["--log-level=info", "pip", "install", "x"],
                LogLevel::Info,
            ),
            (
                vec!["--log-level", "trace", "pip", "install", "x"],
                LogLevel::Trace,
            ),
            (
                vec!["--log-level=ERROR", "pip", "install", "x"],
                LogLevel::Error,
            ),
        ] {
            let Invocation::Pkg(request) = parse_args(&args).unwrap() else {
                panic!("expected a run request for {args:?}");
            };
            assert_eq!(request.log_level, expected, "{args:?}");
        }
    }

    #[test]
    fn debug_is_an_alias_for_log_level_debug() {
        let via_debug = parse_args(&["--debug", "npm", "install"]).unwrap();
        let via_level = parse_args(&["--log-level=debug", "npm", "install"]).unwrap();
        assert_eq!(via_debug, via_level);
    }

    #[test]
    fn an_invalid_log_level_is_rejected() {
        assert_eq!(
            parse_args(&["--log-level=verbose", "npm", "install"]),
            Err(ParseError::InvalidLogLevel("verbose".to_string()))
        );
    }

    #[test]
    fn log_level_without_a_value_is_a_missing_flag_value() {
        assert_eq!(
            parse_args(&["--log-level"]),
            Err(ParseError::MissingFlagValue("--log-level".to_string()))
        );
    }

    #[test]
    fn a_log_level_flag_after_the_command_is_forwarded_verbatim() {
        let Invocation::Pkg(request) = parse_args(&["npm", "install", "--log-level=info"]).unwrap()
        else {
            panic!("expected a run request");
        };
        assert_eq!(request.log_level, LogLevel::default());
        assert_eq!(request.args, vec!["install", "--log-level=info"]);
    }

    #[test]
    fn tls_proxy_flag_forces_tls_interception() {
        let inv = parse_args(&["--tls-proxy", "npm", "install", "express"]).unwrap();
        assert_eq!(
            inv,
            Invocation::Pkg(PkgRequest {
                tool: "npm".to_string(),
                args: vec!["install".to_string(), "express".to_string()],
                log_level: LogLevel::default(),
                forced_interception: Some(InterceptionKind::TlsProxy),
            })
        );
    }

    #[test]
    fn registry_proxy_flag_forces_registry_interception() {
        let inv = parse_args(&["--registry-proxy", "npm", "install", "express"]).unwrap();
        assert_eq!(
            inv,
            Invocation::Pkg(PkgRequest {
                tool: "npm".to_string(),
                args: vec!["install".to_string(), "express".to_string()],
                log_level: LogLevel::default(),
                forced_interception: Some(InterceptionKind::RegistryProxy),
            })
        );
    }

    #[test]
    fn conflicting_force_flags_are_rejected() {
        assert_eq!(
            parse_args(&["--tls-proxy", "--registry-proxy", "npm", "install"]),
            Err(ParseError::ConflictingInterception)
        );
    }

    #[test]
    fn conflicting_force_flags_are_rejected_without_a_command() {
        // The conflict is detected at the second force flag, so it is reported
        // even when no wrapped command follows.
        assert_eq!(
            parse_args(&["--tls-proxy", "--registry-proxy"]),
            Err(ParseError::ConflictingInterception)
        );
    }

    #[test]
    fn repeating_the_same_force_flag_is_harmless() {
        let inv = parse_args(&["--tls-proxy", "--tls-proxy", "npm", "install"]).unwrap();
        let Invocation::Pkg(request) = inv else {
            panic!("expected a run request");
        };
        assert_eq!(
            request.forced_interception,
            Some(InterceptionKind::TlsProxy)
        );
    }

    #[test]
    fn no_force_flag_leaves_the_choice_to_the_manager() {
        let inv = parse_args(&["npm", "install", "express"]).unwrap();
        let Invocation::Pkg(request) = inv else {
            panic!("expected a run request");
        };
        assert_eq!(request.forced_interception, None);
    }

    #[test]
    fn a_force_flag_after_the_command_belongs_to_the_command() {
        let inv = parse_args(&["npm", "install", "--tls-proxy"]).unwrap();
        assert_eq!(
            inv,
            Invocation::Pkg(PkgRequest {
                tool: "npm".to_string(),
                args: vec!["install".to_string(), "--tls-proxy".to_string()],
                log_level: LogLevel::default(),
                forced_interception: None,
            })
        );
    }

    #[test]
    fn flags_after_command_pass_through_untouched() {
        let inv = parse_args(&["pip", "install", "--debug", "--user", "foo"]).unwrap();
        assert_eq!(
            inv,
            Invocation::Pkg(PkgRequest {
                tool: "pip".to_string(),
                args: vec![
                    "install".to_string(),
                    "--debug".to_string(),
                    "--user".to_string(),
                    "foo".to_string(),
                ],
                log_level: LogLevel::default(),
                forced_interception: None,
            })
        );
    }
}
