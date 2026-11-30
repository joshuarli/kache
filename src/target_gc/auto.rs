//! Collecting after the Cargo commands the `cargo` shim and `kache cargo` run.

use std::ffi::OsString;
use std::process::Command;
use std::time::Duration;

use anyhow::Context;

use crate::config::{CargoGcConfig, CargoGcOutput};
use crate::target_gc::cargo_run;
use crate::target_gc::cargo_run::{Nested, Started};
use crate::target_gc::collect::{Mode, Settings};
use crate::target_gc::command;
use crate::target_gc::command::Lease;
use crate::target_gc::printer::{Printer, Verbosity};
use crate::target_gc::signals;
use crate::target_gc::store::Retention;

pub(crate) const LOCK_TIMEOUT: Duration = Duration::from_secs(1);

pub(crate) struct HandBack {
    pub cargo: Command,
    pub lease: Lease,
}

pub(crate) fn run_or_hand_back(mut cargo: Command, args: &[OsString]) -> anyhow::Result<HandBack> {
    if let Some(nested) = Nested::from_env() {
        if !nested.reaches_outer()
            && let Some(original) = Nested::cargo_log_without_ours(std::env::var_os("CARGO_LOG").as_deref())
        {
            match original {
                Some(value) => cargo.env("CARGO_LOG", value),
                None => cargo.env_remove("CARGO_LOG"),
            };
        }
        return Ok(HandBack { cargo, lease: Lease::None });
    }
    if !command::builds_units(args) {
        return Ok(HandBack { cargo, lease: Lease::None });
    }
    let program = cargo.get_program().to_owned();
    let lease = command::lease(&program, args, LOCK_TIMEOUT);
    let config = CargoGcConfig::load_for(&crate::invocation::InvocationEnv::capture());
    if let Some(reason) = &config.off_because {
        Printer::new(Verbosity::Quiet, LOCK_TIMEOUT).warn(reason);
    }
    if !config.auto {
        return Ok(HandBack { cargo, lease });
    }
    let run = match cargo_run::run_command(cargo, std::env::var_os("CARGO_LOG")).with_context(|| format!("running Cargo program {:?}", program.to_string_lossy()))? {
        Started::Ran(run) => run,
        Started::Unobserved(cargo, _) => return Ok(HandBack { cargo, lease }),
    };
    let problem = lease.release();
    let mut collected = command::collect_ran(&run, args, settings(&config), &program);
    if let (Some(collected), Some(problem)) = (collected.as_mut(), problem) {
        collected.warnings.push(problem);
    }
    if let Some(collected) = &collected {
        let printer = |verbosity| Printer::new(verbosity, LOCK_TIMEOUT);
        match config.output {
            CargoGcOutput::Silent => {}
            CargoGcOutput::Summary => printer(Verbosity::Quiet).briefly(collected, &config.problems),
            CargoGcOutput::Verbose => {
                let printer = printer(Verbosity::Verbose);
                for problem in &config.problems {
                    printer.warn(problem);
                }
                printer.collected(collected);
            }
        }
        if let Some(signal) = collected.interrupted {
            kache_client::raise_to_signal(signal);
        }
    }
    exit_like(run.status)
}

fn settings(config: &CargoGcConfig) -> Settings {
    Settings { retention: Retention { keep: config.keep, max_bytes: config.max_size }, mode: Mode::Remove, lock_timeout: LOCK_TIMEOUT, interrupted: signals::interrupted }
}

fn exit_like(status: std::process::ExitStatus) -> ! {
    use std::os::unix::process::ExitStatusExt as _;
    if let Some(code) = status.code() {
        std::process::exit(code);
    }
    if let Some(signal) = status.signal() {
        kache_client::raise_to_signal(signal);
    }
    std::process::exit(101)
}
