//! `kache cargo-gc run` and `kache cargo-gc collect`, adapted from cargo-gc, MIT.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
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
    if cargo.was_interrupted() || cargo.interrupted_by.is_some() {
        return Ok(Ran { cargo, collected: None });
    }
    let mut collected = Collected::default();
    match Signals::cancelling() {
        Ok(signals) => {
            collect_used(&cargo, args, settings, &mut collected);
            collected.interrupted = signals::received();
            drop(signals);
        }
        Err(err) => collected.warnings.push(format!("nothing collected: could not install signal handlers: {err}")),
    }
    Ok(Ran { cargo, collected: Some(collected) })
}

fn collect_used(run: &CargoRun, args: &[OsString], settings: Settings, collected: &mut Collected) {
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
        } else if run.status.success() && builds_units(args) && wrote_units_since(run.started_at) {
            collected.warnings.push("Cargo built units its log did not name, so nothing was collected; this Cargo logs them in a way kache does not know".to_owned());
        }
        return;
    }
    for (profile, used) in used_by_profile {
        if (settings.interrupted)() {
            break;
        }
        match unnamed_units(&profile, &used, run.started_at) {
            Ok(unnamed) if !unnamed.is_empty() => {
                let names: Vec<String> = unnamed.iter().take(3).map(ToString::to_string).collect();
                collected.warnings.push(format!("Cargo built {} units in {} that its log did not name ({}), so nothing was removed there", unnamed.len(), profile.display(), names.join(", ")));
                continue;
            }
            Ok(_) => {}
            Err(error) => {
                collected.failures.push(Failure { profile, error });
                continue;
            }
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

fn unnamed_units(profile: &Path, used: &BTreeSet<ArtifactId>, since: SystemTime) -> io::Result<Vec<ArtifactId>> {
    Ok(layout::scan(profile)?
        .into_iter()
        .filter(|artifact| matches!(artifact.id, ArtifactId::Unit(_)) && artifact.modified.is_some_and(|modified| modified >= since) && !used.contains(&artifact.id))
        .map(|artifact| artifact.id)
        .collect())
}

fn wrote_units_since(since: SystemTime) -> bool {
    let Ok(build_dir) = build_directory() else { return true };
    let Ok(profiles) = layout::profile_dirs(&build_dir) else { return true };
    profiles.iter().any(|profile| layout::scan(profile).map_or(true, |artifacts| artifacts.iter().any(|artifact| artifact.modified.is_some_and(|modified| modified >= since))))
}

fn builds_units(command: &[OsString]) -> bool {
    const BUILDING: [&str; 13] = ["build", "b", "check", "c", "test", "t", "bench", "run", "r", "doc", "d", "rustc", "rustdoc"];
    command.iter().find(|arg| !arg.as_encoded_bytes().starts_with(b"+")).is_some_and(|arg| BUILDING.iter().any(|b| arg == b))
}

fn build_directory() -> io::Result<PathBuf> {
    let cargo = std::env::var_os("CARGO").filter(|cargo| !cargo.is_empty()).unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo).args(["metadata", "--format-version", "1", "--no-deps"]).env_remove("CARGO_LOG").stdin(Stdio::null()).stderr(Stdio::null()).output()?;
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
    }
}
