//! `kache cargo-gc run` and `kache cargo-gc collect`, adapted from cargo-gc, MIT.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use crate::target_gc::cargo_run;
use crate::target_gc::cargo_run::CargoRun;
use crate::target_gc::collect;
use crate::target_gc::collect::{Mode, Report, RunEvidence, Settings};
use crate::target_gc::layout;
use crate::target_gc::layout::{ArtifactId, UnitId};
use crate::target_gc::lockfile;
use crate::target_gc::outdated::PackageVersion;
use crate::target_gc::signals;
use crate::target_gc::signals::Signals;

pub(crate) const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_secs(10);

const BUILDING: [&str; 14] = ["build", "b", "check", "c", "test", "t", "bench", "run", "r", "doc", "d", "rustc", "rustdoc", "clippy"];

#[derive(Debug)]
pub(crate) struct Failure {
    pub profile: PathBuf,
    pub error: io::Error,
}

#[derive(Debug, Default)]
pub(crate) struct Collected {
    pub reports: Vec<Report>,
    pub failures: Vec<Failure>,
    pub warnings: Vec<String>,
    pub interrupted: Option<libc::c_int>,
}

pub(crate) struct Ran {
    pub cargo: CargoRun,
    pub collected: Option<Collected>,
}

pub(crate) fn collect_target(target_dir: &Path, settings: Settings) -> io::Result<Collected> {
    let profiles = layout::profile_dirs(target_dir)?;
    let signals = Signals::cancelling()?;
    let mut collected = Collected::default();
    for profile in profiles {
        if (settings.interrupted)() {
            break;
        }
        match collect::collect_profile(&profile, None, settings) {
            Ok(report) => collected.reports.push(report),
            Err(error) => collected.failures.push(Failure { profile, error }),
        }
    }
    collected.interrupted = signals::received();
    drop(signals);
    Ok(collected)
}

pub(crate) fn run_and_collect(args: &[OsString], settings: Settings) -> io::Result<Ran> {
    let cargo = cargo_run::run(args)?;
    let collected = collect_ran(&cargo, args, settings, &cargo_run::cargo_program(args, std::env::var_os("CARGO")));
    Ok(Ran { cargo, collected })
}

pub(crate) fn collect_ran(run: &CargoRun, args: &[OsString], settings: Settings, cargo: &OsStr) -> Option<Collected> {
    if run.was_interrupted() || run.interrupted_by.is_some() {
        return None;
    }
    let mut collected = Collected::default();
    if let Some(err) = &run.log_error {
        collected.warnings.push(format!("nothing collected: could not read Cargo's stderr: {err}"));
        return Some(collected);
    }
    match Signals::cancelling() {
        Ok(signals) => {
            collect_used(run, args, settings, cargo, &mut collected);
            collected.interrupted = signals::received();
            drop(signals);
        }
        Err(err) => collected.warnings.push(format!("nothing collected: could not install signal handlers: {err}")),
    }
    Some(collected)
}

fn collect_used(run: &CargoRun, args: &[OsString], settings: Settings, cargo: &OsStr, collected: &mut Collected) {
    let mut used_by_profile: BTreeMap<PathBuf, BTreeSet<ArtifactId>> = BTreeMap::new();
    let mut packages: BTreeMap<UnitId, PackageVersion> = BTreeMap::new();
    for logged in &run.units {
        if let Some((profile, unit)) = layout::unit_of_fingerprint(&logged.fingerprint) {
            if let Some(package) = &logged.package {
                packages.insert(unit.clone(), package.version.clone());
            }
            used_by_profile.entry(profile).or_default().insert(ArtifactId::Unit(unit));
        }
    }
    let lockfiles = lockfile::above(run.units.iter().filter_map(|logged| logged.package.as_ref()?.dir.clone()));
    if used_by_profile.is_empty() {
        if !run.units.is_empty() {
            collected.warnings.push("this Cargo lays out its build directory in a way kache does not know; nothing collected".to_owned());
        } else if run.status.success() && builds_units(args) && wrote_units_since(run.started_at, cargo, args) {
            collected.warnings.push("Cargo built units its log did not name, so nothing was collected; this Cargo logs them in a way kache does not know".to_owned());
        }
        return;
    }
    for (profile, used) in used_by_profile {
        if (settings.interrupted)() {
            break;
        }
        if !layout::is_profile_dir(&profile) {
            continue;
        }
        let used_packages = used
            .iter()
            .filter_map(|artifact| match artifact {
                ArtifactId::Unit(unit) => Some((unit.clone(), packages.get(unit)?.clone())),
                ArtifactId::Incremental(_) | ArtifactId::KacheAuto(_) => None,
            })
            .collect();
        let evidence = RunEvidence { used, packages: used_packages, lockfiles: lockfiles.clone(), started_at: run.started_at };
        match collect::collect_profile(&profile, Some(&evidence), settings) {
            Ok(report) => collected.reports.push(report),
            Err(error) => collected.failures.push(Failure { profile, error }),
        }
    }
}

fn wrote_units_since(since: SystemTime, cargo: &OsStr, args: &[OsString]) -> bool {
    let Ok(build_dir) = build_directory(cargo, args) else { return true };
    let Ok(profiles) = layout::profile_dirs(&build_dir) else { return true };
    profiles.iter().any(|profile| layout::scan(profile).map_or(true, |artifacts| artifacts.iter().any(|artifact| artifact.modified.is_some_and(|modified| modified >= since))))
}

pub(crate) fn builds_units(command: &[OsString]) -> bool {
    let mut args = command.iter().map(|arg| arg.as_encoded_bytes()).peekable();
    args.next_if(|arg| arg.starts_with(b"+"));
    while let Some(arg) = args.next() {
        match arg {
            b"--color" | b"--config" | b"-C" | b"-Z" => {
                args.next();
            }
            b"-q" | b"--quiet" | b"--verbose" | b"--frozen" | b"--locked" | b"--offline" => {}
            _ if arg.len() > 1 && arg[0] == b'-' && arg[1..].iter().all(|b| *b == b'v') => {}
            _ if arg.starts_with(b"--color=") || arg.starts_with(b"--config=") || (arg.len() > 2 && (arg.starts_with(b"-C") || arg.starts_with(b"-Z"))) => {}
            _ if arg.starts_with(b"-") => return false,
            subcommand => {
                return BUILDING.iter().any(|building| building.as_bytes() == subcommand) && !args.by_ref().take_while(|arg| *arg != b"--").any(|arg| arg == b"-h" || arg == b"--help");
            }
        }
    }
    false
}

fn build_directory(cargo: &OsStr, args: &[OsString]) -> io::Result<PathBuf> {
    let mut command = Command::new(cargo);
    command.args(args.first().filter(|arg| arg.as_encoded_bytes().starts_with(b"+")));
    let output = command.args(["metadata", "--format-version", "1", "--no-deps"]).env_remove("CARGO_LOG").env_remove(cargo_run::NESTED_ENV).stdin(Stdio::null()).stderr(Stdio::null()).output()?;
    if !output.status.success() {
        return Err(io::Error::other("`cargo metadata` failed"));
    }
    let metadata: deser_value::Value = deser_json::from_slice(&output.stdout).map_err(|err| io::Error::other(err.to_string()))?;
    let dir = metadata.get("build_directory").and_then(|dir| dir.as_str()).or_else(|| metadata.get("target_directory").and_then(|dir| dir.as_str()));
    dir.map(PathBuf::from).ok_or_else(|| io::Error::other("`cargo metadata` named no target directory"))
}

pub(crate) fn settings(keep: Option<std::num::NonZeroU64>, max_bytes: Option<u64>, dry_run: bool, lock_timeout: Option<Duration>) -> Settings {
    let mut retention = crate::target_gc::store::Retention::default();
    if let Some(keep) = keep {
        retention.keep = keep;
    }
    retention.max_bytes = max_bytes;
    Settings { retention, mode: if dry_run { Mode::DryRun } else { Mode::Remove }, lock_timeout: lock_timeout.unwrap_or(DEFAULT_LOCK_TIMEOUT), interrupted: signals::interrupted }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn building_commands_are_recognized() {
        let args = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>();
        assert!(builds_units(&args(&["build", "--release"])));
        assert!(builds_units(&args(&["+nightly", "t"])));
        assert!(!builds_units(&args(&["fmt"])));
        assert!(!builds_units(&args(&["nextest", "run"])));
        for building in BUILDING {
            assert!(builds_units(&args(&[building])), "{building}");
        }
        for global in [&["-v"][..], &["-vv", "-q"], &["--locked", "--offline", "--frozen"], &["--color", "always"], &["--color=never"], &["--config", "build.jobs=2"], &["--config=x=1"], &["-C", "sub"], &["-Csub"], &["-Z", "unstable-options"], &["-Zunstable-options"], &["--verbose", "--quiet"]] {
            assert!(builds_units(&args(&[&["+stable"][..], global, &["clippy", "--all-targets"]].concat())), "{global:?}");
        }
        for passing in [&[][..], &["install", "ripgrep"], &["metadata", "--format-version", "1"], &["--version"], &["-V"], &["--list"], &["publish"], &["xtask"], &["build", "--help"], &["test", "-h"], &["-v", "--explain", "E0001"], &["--color"], &["+nightly"], &["fix"], &["-vq", "build"]] {
            assert!(!builds_units(&args(passing)), "{passing:?}");
        }
        assert!(builds_units(&args(&["run", "--", "--help"])));
        assert!(builds_units(&args(&["-C", "build", "check"])));
        assert!(!builds_units(&args(&["-C", "build", "metadata"])));
    }
}
