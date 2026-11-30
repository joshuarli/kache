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
use crate::target_gc::state;

pub(crate) const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_secs(10);

const BUILDING: [&str; 14] = ["build", "b", "check", "c", "test", "t", "bench", "run", "r", "doc", "d", "rustc", "rustdoc", "clippy"];
const RUNS_PROGRAMS: [&str; 5] = ["test", "t", "bench", "run", "r"];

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
    let program = cargo_run::cargo_program(args, std::env::var_os("CARGO"));
    let lease = lease(&program, args, settings.lock_timeout);
    let cargo = cargo_run::run(args)?;
    let problem = lease.release();
    let mut collected = collect_ran(&cargo, args, settings, &program);
    if let (Some(collected), Some(problem)) = (collected.as_mut(), problem) {
        collected.warnings.push(problem);
    }
    Ok(Ran { cargo, collected })
}

pub(crate) enum Lease {
    None,
    Held { _in_use: state::InUse },
    Failed(String),
}

impl Lease {
    pub(crate) fn release(self) -> Option<String> {
        match self {
            Lease::None | Lease::Held { .. } => None,
            Lease::Failed(problem) => Some(problem),
        }
    }
}

pub(crate) fn lease(cargo: &OsStr, args: &[OsString], timeout: Duration) -> Lease {
    let Some(building) = building(args).filter(|building| building.runs_programs) else { return Lease::None };
    let Ok(build_dir) = build_directory(cargo, &building) else { return Lease::None };
    if !build_dir.is_dir() {
        return Lease::None;
    }
    let unprotected = |why: String| Lease::Failed(format!("could not keep other collections out of {} while this command runs: {why}", build_dir.display()));
    match state::hold_in_use(&build_dir, timeout, signals::interrupted) {
        Ok(Some(in_use)) => Lease::Held { _in_use: in_use },
        Ok(None) => unprotected(format!("another process held its in-use lock for {}s", timeout.as_secs_f64())),
        Err(err) => unprotected(err.to_string()),
    }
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
    let Some(building) = building(args) else { return true };
    let Ok(build_dir) = build_directory(cargo, &building) else { return true };
    let Ok(profiles) = layout::profile_dirs(&build_dir) else { return true };
    profiles.iter().any(|profile| layout::scan(profile).map_or(true, |artifacts| artifacts.iter().any(|artifact| artifact.modified.is_some_and(|modified| modified >= since))))
}

pub(crate) fn builds_units(command: &[OsString]) -> bool {
    building(command).is_some()
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Building {
    runs_programs: bool,
    global: Vec<OsString>,
    manifest_path: Option<OsString>,
    target_dir: Option<OsString>,
}

fn building(command: &[OsString]) -> Option<Building> {
    let mut building = Building::default();
    let mut args = command.iter().peekable();
    building.global.extend(args.next_if(|arg| arg.as_encoded_bytes().starts_with(b"+")).cloned());
    while let Some(arg) = args.next() {
        let bytes = arg.as_encoded_bytes();
        match bytes {
            b"--color" => {
                args.next();
            }
            b"--config" | b"-C" | b"-Z" => {
                building.global.push(arg.clone());
                building.global.extend(args.next().cloned());
            }
            b"-q" | b"--quiet" | b"--verbose" | b"--frozen" | b"--locked" | b"--offline" => {}
            _ if bytes.len() > 1 && bytes[0] == b'-' && bytes[1..].iter().all(|b| *b == b'v') => {}
            _ if bytes.starts_with(b"--color=") => {}
            _ if bytes.starts_with(b"--config=") || (bytes.len() > 2 && (bytes.starts_with(b"-C") || bytes.starts_with(b"-Z"))) => building.global.push(arg.clone()),
            _ if bytes.starts_with(b"-") => return None,
            subcommand => {
                let rest: Vec<&OsString> = args.take_while(|arg| arg.as_encoded_bytes() != b"--").collect();
                if !BUILDING.iter().any(|building| building.as_bytes() == subcommand) || rest.iter().any(|arg| matches!(arg.as_encoded_bytes(), b"-h" | b"--help")) {
                    return None;
                }
                building.runs_programs = RUNS_PROGRAMS.iter().any(|running| running.as_bytes() == subcommand) && !rest.iter().any(|arg| arg.as_encoded_bytes() == b"--no-run");
                building.read_options(&rest);
                return Some(building);
            }
        }
    }
    None
}

impl Building {
    fn read_options(&mut self, options: &[&OsString]) {
        use std::os::unix::ffi::OsStrExt;
        let value = |bytes: &[u8]| OsStr::from_bytes(bytes).to_owned();
        let mut options = options.iter();
        while let Some(option) = options.next() {
            let bytes = option.as_encoded_bytes();
            match bytes {
                b"--config" | b"-Z" => {
                    self.global.push((*option).clone());
                    self.global.extend(options.next().map(|value| (*value).clone()));
                }
                b"--manifest-path" => self.manifest_path = options.next().map(|path| (*path).clone()),
                b"--target-dir" => self.target_dir = options.next().map(|dir| (*dir).clone()),
                _ if bytes.starts_with(b"--config=") || (bytes.len() > 2 && bytes.starts_with(b"-Z")) => self.global.push((*option).clone()),
                _ => {
                    if let Some(path) = bytes.strip_prefix(b"--manifest-path=") {
                        self.manifest_path = Some(value(path));
                    } else if let Some(dir) = bytes.strip_prefix(b"--target-dir=") {
                        self.target_dir = Some(value(dir));
                    }
                }
            }
        }
    }

    fn metadata(&self, cargo: &OsStr) -> Command {
        let mut command = Command::new(cargo);
        command.args(&self.global).args(["metadata", "--format-version", "1", "--no-deps"]);
        if let Some(path) = &self.manifest_path {
            command.arg("--manifest-path").arg(path);
        }
        if let Some(dir) = &self.target_dir {
            command.env("CARGO_TARGET_DIR", dir);
        }
        command
    }
}

fn build_directory(cargo: &OsStr, building: &Building) -> io::Result<PathBuf> {
    let output = building.metadata(cargo).env_remove("CARGO_LOG").env_remove(cargo_run::NESTED_ENV).stdin(Stdio::null()).stderr(Stdio::null()).output()?;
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

    #[test]
    fn only_a_command_that_runs_programs_after_cargo_unlocks_finds_its_build_directory() {
        let args = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>();
        for running in RUNS_PROGRAMS {
            assert!(building(&args(&["-q", running])).unwrap().runs_programs, "{running}");
        }
        for other in BUILDING.iter().filter(|building| !RUNS_PROGRAMS.contains(building)) {
            assert!(!building(&args(&[other])).unwrap().runs_programs, "{other}");
        }
        for compiled_only in [&["test", "--no-run"][..], &["t", "-p", "app", "--no-run"], &["bench", "--no-run"]] {
            assert!(!building(&args(compiled_only)).unwrap().runs_programs, "{compiled_only:?}");
        }
        assert!(building(&args(&["test", "--", "--no-run"])).unwrap().runs_programs);
        assert!(building(&args(&["run", "--", "--no-run"])).unwrap().runs_programs);
        let found = building(&args(&["+nightly", "-v", "--color", "never", "--color=never", "-C", "sub", "--config", "a=1", "-Zx", "--locked", "test", "-p", "app", "--manifest-path", "m/Cargo.toml", "--target-dir=t", "--config=b=2", "-Z", "y", "--", "--target-dir", "no", "--manifest-path=no", "--config", "no"])).unwrap();
        assert_eq!(found, Building { runs_programs: true, global: args(&["+nightly", "-C", "sub", "--config", "a=1", "-Zx", "--config=b=2", "-Z", "y"]), manifest_path: Some("m/Cargo.toml".into()), target_dir: Some("t".into()) });
        let metadata = found.metadata(OsStr::new("cargo"));
        assert_eq!(metadata.get_args().collect::<Vec<_>>(), ["+nightly", "-C", "sub", "--config", "a=1", "-Zx", "--config=b=2", "-Z", "y", "metadata", "--format-version", "1", "--no-deps", "--manifest-path", "m/Cargo.toml"]);
        assert_eq!(metadata.get_envs().collect::<Vec<_>>(), [(OsStr::new("CARGO_TARGET_DIR"), Some(OsStr::new("t")))]);
        let other = building(&args(&["run", "--target-dir", "a", "--manifest-path=b", "--release"])).unwrap();
        assert_eq!((other.global, other.manifest_path, other.target_dir), (Vec::new(), Some("b".into()), Some("a".into())));
        let plain = building(&args(&["build"])).unwrap().metadata(OsStr::new("cargo"));
        assert_eq!((plain.get_args().count(), plain.get_envs().count()), (4, 0));
    }
}
