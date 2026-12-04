// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Command-line entry point for the `cscf` supply-chain firewall.

use std::process::ExitCode;

use continuum_supply_chain_firewall::cli::{self, Invocation, PkgRequest};
use continuum_supply_chain_firewall::decision;
use continuum_supply_chain_firewall::logging;
use continuum_supply_chain_firewall::pm::{self, PackageManager, PreparedLaunch};
use continuum_supply_chain_firewall::runner;
use continuum_supply_chain_firewall::session::InspectionSession;
use tracing::{debug, error};

fn main() -> ExitCode {
    match cli::parse(std::env::args().skip(1)) {
        Ok(Invocation::Help) => {
            print!("{}", cli::usage());
            ExitCode::SUCCESS
        }
        Ok(Invocation::Version) => {
            println!("{}", cli::version());
            ExitCode::SUCCESS
        }
        Ok(Invocation::Pkg(request)) => run(request),
        Err(error) => {
            eprintln!("{}: {error}\n", cli::PROGRAM);
            eprint!("{}", cli::usage());
            ExitCode::from(2)
        }
    }
}

fn run(request: PkgRequest) -> ExitCode {
    logging::init(request.log_level);

    let Some(manager) = pm::find(&request.tool) else {
        error!(
            "'{}' is not a package manager cscf knows how to wrap (supported: {}).",
            request.tool,
            pm::supported()
                .map(PackageManager::id)
                .collect::<Vec<_>>()
                .join(", ")
        );
        return ExitCode::from(2);
    };

    if let Err(error) = decision::require_region() {
        error!("{error}");
        return ExitCode::FAILURE;
    }

    if let Some(setting) = manager.configured_proxy(&request) {
        error!(
            "cscf doesn't support a proxy setting in {id}'s own configuration ({setting}). \
             Remove it and set HTTPS_PROXY or NO_PROXY instead: cscf sends {id} through \
             itself and reaches the registry through HTTPS_PROXY and NO_PROXY.",
            id = manager.id()
        );
        return ExitCode::FAILURE;
    }

    let mut interrupts = match runner::Interrupts::install() {
        Ok(interrupts) => interrupts,
        Err(error) => {
            error!("could not install signal handlers: {error}");
            return ExitCode::FAILURE;
        }
    };

    let mut workspace = match pm::LaunchWorkspace::new() {
        Ok(workspace) => workspace,
        Err(error) => {
            error!("{error}");
            return ExitCode::FAILURE;
        }
    };

    let session =
        match InspectionSession::start(request.forced_interception, manager, workspace.directory())
        {
            Ok(session) => session,
            Err(error) => {
                error!("could not start inspection session: {error}");
                return ExitCode::FAILURE;
            }
        };

    let launch = match manager.prepare_launch(&request, session.mode(), &mut workspace) {
        Ok(launch) => launch,
        Err(error) => {
            error!("could not prepare {}: {error}", manager.id());
            return ExitCode::FAILURE;
        }
    };

    log_run_plan(manager, &launch);

    let child_code = match runner::run_prepared(&launch, &mut interrupts) {
        Ok(code) => code,
        Err(error) => {
            error!("{error}");
            return ExitCode::FAILURE;
        }
    };

    session.finish(child_code)
}

/// Log the resolved launch plan at debug level: the adapter, the child command,
/// and the cscf-injected environment (ambient child variables may be
/// sensitive and are not logged).
fn log_run_plan(manager: &dyn PackageManager, launch: &PreparedLaunch) {
    debug!(
        manager = manager.id(),
        program = launch.program,
        argument_count = launch.arguments.len(),
        "selected adapter; spawning child"
    );
    if launch.is_transparent() {
        debug!("transparent run (no interception configured)");
    } else {
        for (name, value) in &launch.environment {
            debug!("child env {name}={value}");
        }
    }
}
