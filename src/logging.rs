// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Process-wide logging: one configured subscriber for the whole run.

use std::io::IsTerminal;
use std::str::FromStr;

use tracing_subscriber::EnvFilter;

use crate::cli::PROGRAM;

/// Logging target scoped to this crate's own events, so `--log-level` tunes
/// this crate's verbosity without unleashing the AWS SDK's internal debug logs.
const CRATE_TARGET: &str = "continuum_supply_chain_firewall";

/// Logging verbosity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    /// Error.
    Error,
    /// Warning.
    #[default]
    Warn,
    /// Info.
    Info,
    /// Debug.
    Debug,
    /// Trace.
    Trace,
}

impl LogLevel {
    fn as_filter_level(self) -> tracing::Level {
        match self {
            LogLevel::Error => tracing::Level::ERROR,
            LogLevel::Warn => tracing::Level::WARN,
            LogLevel::Info => tracing::Level::INFO,
            LogLevel::Debug => tracing::Level::DEBUG,
            LogLevel::Trace => tracing::Level::TRACE,
        }
    }
}

/// Rejects a `--log-level` value that is not one of the five level names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseLogLevelError(pub String);

impl std::fmt::Display for ParseLogLevelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "unknown log level '{}' (expected error, warn, info, debug, or trace)",
            self.0
        )
    }
}

impl std::error::Error for ParseLogLevelError {}

impl FromStr for LogLevel {
    type Err = ParseLogLevelError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "error" => Ok(LogLevel::Error),
            "warn" => Ok(LogLevel::Warn),
            "info" => Ok(LogLevel::Info),
            "debug" => Ok(LogLevel::Debug),
            "trace" => Ok(LogLevel::Trace),
            _ => Err(ParseLogLevelError(value.to_string())),
        }
    }
}

/// Installs the global subscriber on stderr at `level`.
///
/// `RUST_LOG`, when set, overrides this entirely for per-module control without
/// a rebuild.
pub fn init(level: LogLevel) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| default_filter(level));

    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .with_target(false)
        .without_time()
        .try_init();
}

fn default_filter(level: LogLevel) -> EnvFilter {
    let dependency_floor = level.min(LogLevel::Warn).as_filter_level();
    let level = level.as_filter_level();
    // The binary's own events (src/main.rs) use its crate name as their target.
    // That's the `[[bin]] name` in Cargo.toml, which is the same as `PROGRAM`.
    EnvFilter::new(format!(
        "{dependency_floor},{CRATE_TARGET}={level},{PROGRAM}={level}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_level_is_warn() {
        assert_eq!(LogLevel::default(), LogLevel::Warn);
    }

    #[test]
    fn parses_every_level_name_case_insensitively() {
        assert_eq!("error".parse(), Ok(LogLevel::Error));
        assert_eq!("WARN".parse(), Ok(LogLevel::Warn));
        assert_eq!("Info".parse(), Ok(LogLevel::Info));
        assert_eq!("debug".parse(), Ok(LogLevel::Debug));
        assert_eq!("trace".parse(), Ok(LogLevel::Trace));
    }

    #[test]
    fn rejects_an_unknown_level() {
        let error = "verbose".parse::<LogLevel>().expect_err("not a level");
        assert_eq!(error, ParseLogLevelError("verbose".to_string()));
        assert!(error.to_string().contains("verbose"));
    }

    #[test]
    fn levels_order_from_least_to_most_verbose() {
        assert!(LogLevel::Error < LogLevel::Warn);
        assert!(LogLevel::Warn < LogLevel::Info);
        assert!(LogLevel::Info < LogLevel::Debug);
        assert!(LogLevel::Debug < LogLevel::Trace);
    }

    #[test]
    fn default_filter_scopes_our_crate_and_caps_dependencies_at_warn() {
        // EnvFilter's Display may reorder directives, so assert membership.
        let filter = default_filter(LogLevel::Trace).to_string();
        assert!(
            filter.contains(&format!("{CRATE_TARGET}=trace")),
            "{filter}"
        );
        assert!(filter.contains(&format!("{PROGRAM}=trace")), "{filter}");
        assert!(directives(&filter).contains(&"warn"), "{filter}");
    }

    #[test]
    fn default_filter_tightens_the_dependency_floor_to_error_for_a_quiet_run() {
        let filter = default_filter(LogLevel::Error).to_string();
        assert!(directives(&filter).contains(&"error"), "{filter}");
        assert!(
            filter.contains(&format!("{CRATE_TARGET}=error")),
            "{filter}"
        );
    }

    fn directives(filter: &str) -> Vec<&str> {
        filter.split(',').collect()
    }
}
