use std::error::Error;
use std::future::Future;
use std::io::{self, Write};
use std::pin::Pin;
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use monitor_hub_sdk::settings::answer;
use monitor_hub_sdk::{NOT_LAUNCHED_BY_HUB, launched_by_hub, logging};
use sei_monitor::app::run_monitor;
use sei_monitor::cli::{
    Cli, Command, command_exit, diagnose, orgs, test_login, usage_exit, validate_settings,
};
use sei_monitor::config::{
    Config, ConfigError, ORGS_VARIABLES, SEI_VARIABLES, Source, load_document, operator_source,
};
use sei_monitor::harden::harden;
use tokio::runtime::{Builder, Runtime};
use tokio::signal::unix::{SignalKind, signal};
use tracing::{error, warn};

const RUNTIME_SHUTDOWN_LIMIT: Duration = Duration::from_millis(500);

type Operation = for<'a> fn(
    &'a Source,
    &'a mut dyn Write,
) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + 'a>>;

fn main() -> ExitCode {
    let hardening = harden();
    if let Err(failure) = &hardening {
        eprintln!("warning: could not harden the process: {failure}");
    }
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(usage) => return usage_exit(usage),
    };
    match cli.command {
        Some(Command::Monitor) => monitor(hardening.err()),
        Some(Command::TestLogin) => operate(SEI_VARIABLES, |source, out| {
            Box::pin(test_login(source, out))
        }),
        Some(Command::Orgs) => operate(ORGS_VARIABLES, |source, out| Box::pin(orgs(source, out))),
        Some(Command::Diagnose) => {
            operate(SEI_VARIABLES, |source, out| Box::pin(diagnose(source, out)))
        }
        Some(Command::ValidateSettings) => answer(&validate_settings()),
        None => not_launched_by_hub(),
    }
}

fn operate(names: &[&str], operation: Operation) -> ExitCode {
    let source = match operator_source(names) {
        Ok(source) => source,
        Err(problems) => return command_exit(Err(problems.into()), false),
    };
    let runtime = match runtime() {
        Ok(runtime) => runtime,
        Err(failure) => return command_exit(Err(failure.into()), false),
    };
    let mut stdout = io::stdout().lock();
    let (result, interrupted) =
        runtime.block_on(until_interrupted(operation(&source, &mut stdout)));
    let flushed = stdout.flush();
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN_LIMIT);
    command_exit(result.and(flushed.map_err(Into::into)), interrupted)
}

async fn until_interrupted(
    work: impl Future<Output = anyhow::Result<()>>,
) -> (anyhow::Result<()>, bool) {
    let (mut interrupt, mut terminate) = match (
        signal(SignalKind::interrupt()),
        signal(SignalKind::terminate()),
    ) {
        (Ok(interrupt), Ok(terminate)) => (interrupt, terminate),
        (Err(failure), _) | (_, Err(failure)) => return (Err(failure.into()), false),
    };
    tokio::select! {
        biased;
        _ = interrupt.recv() => (Ok(()), true),
        _ = terminate.recv() => (Ok(()), true),
        result = work => (result, false),
    }
}

fn not_launched_by_hub() -> ExitCode {
    eprintln!("{NOT_LAUNCHED_BY_HUB}");
    ExitCode::FAILURE
}

fn monitor(hardening: Option<io::Error>) -> ExitCode {
    if !launched_by_hub() {
        return not_launched_by_hub();
    }
    let config = match load_document().and_then(|source| Config::load(&source)) {
        Ok(config) => config,
        Err(problems) => return refuse(&problems),
    };
    if let Err(failure) = logging::init(config.log_filter()) {
        eprintln!("cannot start logging: {failure}");
        return ExitCode::FAILURE;
    }
    if let Some(failure) = &hardening {
        warn!(
            error = failure as &dyn Error,
            "could not harden the process"
        );
    }
    let runtime = match runtime() {
        Ok(runtime) => runtime,
        Err(failure) => {
            error!(
                error = &failure as &dyn Error,
                "cannot start the async runtime"
            );
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(run_monitor(config));
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN_LIMIT);
    let Err(failure) = result else {
        return ExitCode::SUCCESS;
    };
    error!(error = &*failure as &dyn Error, "fatal");
    ExitCode::FAILURE
}

fn refuse(problems: &ConfigError) -> ExitCode {
    if let Err(failure) = logging::init("info") {
        eprintln!("cannot start logging: {failure}");
        return ExitCode::FAILURE;
    }
    error!(error = problems as &dyn Error, "fatal");
    ExitCode::FAILURE
}

fn runtime() -> io::Result<Runtime> {
    Builder::new_multi_thread().enable_all().build()
}
