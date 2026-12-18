//! What the collector keeps in `<profile>/.kache-gc/`, and Cargo's locks on the profile,
//! adapted from cargo-gc, MIT.
//!
//! Cargo holds an exclusive flock on `.cargo-build-lock` and `.cargo-artifact-lock` and a
//! shared one on `.cargo-lock` for a whole build (1.102); older Cargo holds `.cargo-lock`
//! exclusively. Holding every one of them exclusively keeps any Cargo out.
//!
//! Cargo releases all three before it runs tests, benchmarks or a program, which still read
//! the build directory. A `test`, `bench` or `run` that kache starts holds
//! `<build-dir>/.kache-gc/in-use` shared from before Cargo starts until it exits.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::target_gc::layout::{ArtifactId, UnitId};
use crate::target_gc::outdated::PackageVersion;
use crate::target_gc::store::{Entry, Generation, Store};

const FORMAT_VERSION: u32 = 1;
pub(crate) const CARGO_LOCKS: [&str; 3] = [".cargo-lock", ".cargo-build-lock", ".cargo-artifact-lock"];
pub(crate) const DIR_NAME: &str = ".kache-gc";
const IN_USE: &str = "in-use";

#[derive(Debug, Clone)]
pub(crate) struct GcDir {
    root: PathBuf,
}

impl GcDir {
    pub(crate) fn of(profile: &Path) -> Self {
        Self { root: profile.join(DIR_NAME) }
    }

    pub(crate) fn exists(&self) -> bool {
        real_dir(&self.root).unwrap_or(false)
    }

    pub(crate) fn create(&self) -> io::Result<()> {
        match fs::create_dir(&self.root) {
            Err(err) if err.kind() != io::ErrorKind::AlreadyExists => return Err(err),
            _ => {}
        }
        if real_dir(&self.root)? { Ok(()) } else { Err(io::Error::other(format!("{} is not a directory", self.root.display()))) }
    }

    pub(crate) fn state_file(&self) -> PathBuf {
        self.root.join("state.json")
    }

    pub(crate) fn trash_root(&self) -> PathBuf {
        self.root.join("trash")
    }

    pub(crate) fn lock(&self, timeout: Duration, interrupted: fn() -> bool) -> io::Result<Option<File>> {
        let file = OpenOptions::new().create(true).truncate(false).write(true).open(self.root.join("lock"))?;
        Ok(lock_within(&file, File::try_lock, timeout, interrupted)?.then_some(file))
    }

    fn in_use_file(&self) -> PathBuf {
        self.root.join(IN_USE)
    }
}

fn lock_within(file: &File, try_lock: fn(&File) -> Result<(), TryLockError>, timeout: Duration, interrupted: fn() -> bool) -> io::Result<bool> {
    const RETRY: Duration = Duration::from_millis(20);
    let deadline = Instant::now() + timeout;
    loop {
        match try_lock(file) {
            Ok(()) => return Ok(true),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline && !interrupted() => std::thread::sleep(RETRY.min(deadline.saturating_duration_since(Instant::now()))),
            Err(TryLockError::WouldBlock) => return Ok(false),
            Err(TryLockError::Error(err)) => return Err(err),
        }
    }
}

#[derive(Debug)]
pub(crate) struct InUse {
    _held: File,
}

pub(crate) fn hold_in_use(build_dir: &Path, timeout: Duration, interrupted: fn() -> bool) -> io::Result<Option<InUse>> {
    let gc_dir = GcDir::of(build_dir);
    gc_dir.create()?;
    let file = OpenOptions::new().create(true).truncate(false).write(true).open(gc_dir.in_use_file())?;
    Ok(lock_within(&file, File::try_lock_shared, timeout, interrupted)?.then_some(InUse { _held: file }))
}

/// Only meaningful while the caller holds the profile's Cargo locks: a command that takes the
/// lock after this check starts a Cargo that waits for those locks before it reads the profile.
pub(crate) fn in_use(profile: &Path) -> io::Result<bool> {
    for build_dir in profile.ancestors().skip(1).take(2) {
        let file = match File::open(GcDir::of(build_dir).in_use_file()) {
            Ok(file) => file,
            Err(err) if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => continue,
            Err(err) => return Err(err),
        };
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(true),
            Err(TryLockError::Error(err)) => return Err(err),
        }
    }
    Ok(false)
}

fn real_dir(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Measured {
    pub bytes: u64,
    pub modified_ns: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct State {
    pub store: Store<ArtifactId>,
    pub observed_at: Option<SystemTime>,
    pub sizes: BTreeMap<ArtifactId, Measured>,
    pub packages: BTreeMap<UnitId, PackageVersion>,
    pub workspaces: BTreeMap<PathBuf, BTreeSet<u64>>,
    pub outdated_checked: Option<u64>,
}

#[derive(deser::Deserialize)]
struct Versioned {
    version: u32,
}

#[derive(deser::Serialize, deser::Deserialize)]
struct StateFile {
    version: u32,
    generation: u64,
    #[deser(default, skip_serializing_if = Option::is_none)]
    observed_at_ns: Option<u64>,
    #[deser(default)]
    artifacts: Vec<ArtifactRecord>,
    #[deser(default)]
    workspaces: Vec<WorkspaceRecord>,
    #[deser(default, skip_serializing_if = Option::is_none)]
    outdated_checked: Option<u64>,
}

#[derive(deser::Serialize, deser::Deserialize)]
struct WorkspaceRecord {
    lock: String,
    #[deser(default)]
    rustc: Vec<u64>,
}

#[derive(deser::Serialize, deser::Deserialize)]
struct ArtifactRecord {
    key: String,
    stamp: u64,
    ever_used: bool,
    #[deser(default, skip_serializing_if = Option::is_none)]
    size_bytes: Option<u64>,
    #[deser(default, skip_serializing_if = Option::is_none)]
    size_modified_ns: Option<u64>,
    #[deser(default, skip_serializing_if = Option::is_none)]
    package_name: Option<String>,
    #[deser(default, skip_serializing_if = Option::is_none)]
    package_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Unreadable {
    Io(String),
    Format(String),
    Version(u32),
    Record(String),
}

impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unreadable::Io(err) => write!(f, "could not read it: {err}"),
            Unreadable::Format(err) => write!(f, "it is not valid: {err}"),
            Unreadable::Version(version) => write!(f, "unknown format version {version}"),
            Unreadable::Record(key) => write!(f, "unknown artifact {key:?}"),
        }
    }
}

impl State {
    pub(crate) fn load(path: &Path) -> (State, Option<Unreadable>) {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return (State::default(), None),
            Err(err) => return (State::default(), Some(Unreadable::Io(err.to_string()))),
        };
        match deser_json::from_slice::<Versioned>(&bytes) {
            Ok(Versioned { version: FORMAT_VERSION }) => {}
            Ok(Versioned { version }) => return (State::default(), Some(Unreadable::Version(version))),
            Err(err) => return (State::default(), Some(Unreadable::Format(err.to_string()))),
        }
        match deser_json::from_slice::<StateFile>(&bytes) {
            Ok(file) => match State::from_file(file) {
                Ok(state) => (state, None),
                Err(problem) => (State::default(), Some(problem)),
            },
            Err(err) => (State::default(), Some(Unreadable::Format(err.to_string()))),
        }
    }

    fn from_file(file: StateFile) -> Result<State, Unreadable> {
        let mut state = State::default();
        let mut entries = Vec::with_capacity(file.artifacts.len());
        for record in file.artifacts {
            let artifact = ArtifactId::from_key(&record.key).ok_or_else(|| Unreadable::Record(record.key.clone()))?;
            if let Some(bytes) = record.size_bytes {
                state.sizes.insert(artifact.clone(), Measured { bytes, modified_ns: record.size_modified_ns });
            }
            if let (ArtifactId::Unit(unit), Some(name), Some(version)) = (&artifact, record.package_name, record.package_version) {
                state.packages.insert(unit.clone(), PackageVersion { name, version });
            }
            entries.push(Entry { key: artifact, stamp: Generation::new(record.stamp), ever_used: record.ever_used });
        }
        state.store = Store::from_parts(Generation::new(file.generation), entries);
        state.observed_at = file.observed_at_ns.map(|ns| UNIX_EPOCH + Duration::from_nanos(ns));
        state.workspaces = file.workspaces.into_iter().map(|record| (PathBuf::from(record.lock), record.rustc.into_iter().collect())).collect();
        state.outdated_checked = file.outdated_checked;
        Ok(state)
    }

    pub(crate) fn save(&self, path: &Path) -> io::Result<()> {
        let artifacts = self
            .store
            .entries()
            .map(|entry| {
                let size = self.sizes.get(entry.key);
                let package = match entry.key {
                    ArtifactId::Unit(unit) => self.packages.get(unit),
                    ArtifactId::Incremental(_) | ArtifactId::KacheAuto(_) => None,
                };
                ArtifactRecord {
                    key: entry.key.key(),
                    stamp: entry.stamp.get(),
                    ever_used: entry.ever_used,
                    size_bytes: size.map(|size| size.bytes),
                    size_modified_ns: size.and_then(|size| size.modified_ns),
                    package_name: package.map(|package| package.name.clone()),
                    package_version: package.map(|package| package.version.clone()),
                }
            })
            .collect();
        let workspaces = self.workspaces.iter().filter_map(|(lock, rustc)| Some(WorkspaceRecord { lock: lock.to_str()?.to_owned(), rustc: rustc.iter().copied().collect() })).collect();
        let file = StateFile { version: FORMAT_VERSION, generation: self.store.generation().get(), observed_at_ns: self.observed_at.and_then(unix_nanos), artifacts, workspaces, outdated_checked: self.outdated_checked };
        let json = deser_json::to_string(&file).map_err(|err| io::Error::other(err.to_string()))?;
        crate::atomic::atomic_replace_deferrable(path, json.as_bytes(), false).map_err(io::Error::other)
    }
}

pub(crate) fn unix_nanos(time: SystemTime) -> Option<u64> {
    u64::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_nanos()).ok()
}

#[derive(Debug)]
pub(crate) struct CargoLocks {
    _held: Vec<File>,
}

#[derive(Debug)]
pub(crate) enum CargoLock {
    Held(CargoLocks),
    Busy,
    Missing,
    Interrupted,
}

pub(crate) fn try_lock_cargo(profile: &Path) -> io::Result<CargoLock> {
    let mut held = Vec::new();
    for name in CARGO_LOCKS {
        let file = match OpenOptions::new().read(true).write(true).open(profile.join(name)) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        };
        match file.try_lock() {
            Ok(()) => held.push(file),
            Err(TryLockError::WouldBlock) => return Ok(CargoLock::Busy),
            Err(TryLockError::Error(err)) => return Err(err),
        }
    }
    Ok(if held.is_empty() { CargoLock::Missing } else { CargoLock::Held(CargoLocks { _held: held }) })
}

pub(crate) fn wait_for_cargo(profile: &Path, timeout: Duration, interrupted: fn() -> bool) -> io::Result<CargoLock> {
    const RETRY: Duration = Duration::from_millis(50);
    let deadline = Instant::now() + timeout;
    loop {
        if interrupted() {
            return Ok(CargoLock::Interrupted);
        }
        match try_lock_cargo(profile)? {
            CargoLock::Busy if Instant::now() < deadline => std::thread::sleep(RETRY.min(deadline.saturating_duration_since(Instant::now()))),
            outcome => return Ok(outcome),
        }
    }
}

pub(crate) struct Trash {
    root: PathBuf,
    dir: PathBuf,
    next: Cell<u64>,
}

impl Trash {
    pub(crate) fn new(gc_dir: &GcDir) -> Self {
        let root = gc_dir.trash_root();
        let run = format!("{}-{}", std::process::id(), unix_nanos(SystemTime::now()).unwrap_or(0));
        Self { dir: root.join(run), root, next: Cell::new(0) }
    }

    #[cfg(test)]
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn take(&self, path: &Path) -> io::Result<()> {
        if self.next.get() == 0 {
            match fs::create_dir(&self.root) {
                Err(err) if err.kind() != io::ErrorKind::AlreadyExists => return Err(err),
                _ => {}
            }
            if !real_dir(&self.root)? {
                return Err(io::Error::other(format!("{} is not a directory", self.root.display())));
            }
            fs::create_dir(&self.dir)?;
        }
        let n = self.next.get();
        self.next.set(n + 1);
        fs::rename(path, self.dir.join(n.to_string()))
    }

    pub(crate) fn empty(&self) -> io::Result<usize> {
        empty_trash(&self.root)
    }
}

pub(crate) fn empty_trash(root: &Path) -> io::Result<usize> {
    if !real_dir(root)? {
        return Ok(0);
    }
    let mut removed = 0;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
            removed += 1;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::target_gc::layout::{Layout, UnitHash};
    use crate::target_gc::store::Observation;

    fn unit(hash: &str) -> ArtifactId {
        ArtifactId::Unit(UnitId { layout: Layout::PerUnit, package: "app".into(), hash: UnitHash::parse(hash).unwrap() })
    }

    #[test]
    fn state_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let a = unit("79e076832f50e6da");
        let b = ArtifactId::Incremental("app-3te3wuv2wdylp".into());
        let legacy = ArtifactId::Unit(UnitId { layout: Layout::Legacy, package: "dep".into(), hash: UnitHash::parse("855cbe78cdaa3efc").unwrap() });
        let mut state = State::default();
        let present = [a.clone(), b.clone(), legacy.clone()].into_iter().collect();
        let used = [a.clone()].into_iter().collect();
        state.store.observe(&Observation { present, used }, ArtifactId::starts_generation);
        state.sizes.insert(a.clone(), Measured { bytes: 42, modified_ns: Some(7) });
        state.observed_at = Some(UNIX_EPOCH + Duration::from_nanos(123));
        let ArtifactId::Unit(unit_a) = &a else { unreachable!() };
        state.packages.insert(unit_a.clone(), PackageVersion { name: "app".into(), version: "0.1.0".into() });
        state.workspaces.insert(PathBuf::from("/w/Cargo.lock"), BTreeSet::from([15541884597229483439]));
        state.outdated_checked = Some(u64::MAX - 1);
        state.save(&path).unwrap();
        let (loaded, problem) = State::load(&path);
        assert_eq!(problem, None);
        assert_eq!(loaded.store, state.store);
        assert_eq!(loaded.sizes, state.sizes);
        assert_eq!(loaded.observed_at, state.observed_at);
        assert_eq!(loaded.packages, state.packages);
        assert_eq!(loaded.workspaces, state.workspaces);
        assert_eq!(loaded.outdated_checked, Some(u64::MAX - 1));
        state.outdated_checked = None;
        state.save(&path).unwrap();
        assert!(!fs::read_to_string(&path).unwrap().contains("outdated_checked"));
        assert_eq!(State::load(&path).0.outdated_checked, None);
    }

    #[test]
    fn kache_auto_state_round_trips_and_a_cgc_02_file_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let managed = ArtifactId::KacheAuto(format!("v3/{}", "ab".repeat(32)));
        let mut state = State::default();
        state.store.observe(&Observation { present: [managed.clone(), unit("79e076832f50e6da")].into_iter().collect(), used: [managed.clone()].into_iter().collect() }, ArtifactId::starts_generation);
        state.sizes.insert(managed.clone(), Measured { bytes: 9, modified_ns: Some(3) });
        state.save(&path).unwrap();
        assert!(fs::read_to_string(&path).unwrap().contains(&format!("\"key\":\"incremental.kache-auto/v3/{}\"", "ab".repeat(32))));
        let (loaded, problem) = State::load(&path);
        assert_eq!(problem, None);
        assert_eq!((loaded.store.stamp(&managed), loaded.store.ever_used(&managed)), (Some(Generation::default()), true));
        assert_eq!(loaded.sizes.get(&managed), Some(&Measured { bytes: 9, modified_ns: Some(3) }));
        fs::write(&path, r#"{"version":1,"generation":2,"artifacts":[{"key":"build/app/79e076832f50e6da","stamp":2,"ever_used":true},{"key":"incremental/app-3te3wuv2wdylp","stamp":1,"ever_used":false}]}"#).unwrap();
        assert_eq!(State::load(&path).1, None);
    }

    #[test]
    fn unreadable_state_starts_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        assert_eq!(State::load(&path).1, None);
        let cases = [
            ("{", "format"),
            ("[]", "format"),
            (r#"{"version":99,"generation":1}"#, "version"),
            (r#"{"version":1,"generation":1,"artifacts":[{"key":"build/x/../../etc","stamp":1,"ever_used":true}]}"#, "record"),
            (r#"{"version":1,"generation":1,"artifacts":[{"key":"deps/x-79e076832f50e6da","stamp":1,"ever_used":true}]}"#, "record"),
        ];
        for (content, kind) in cases {
            fs::write(&path, content).unwrap();
            let (state, problem) = State::load(&path);
            let found = match problem {
                Some(Unreadable::Format(_)) => "format",
                Some(Unreadable::Version(_)) => "version",
                Some(Unreadable::Record(_)) => "record",
                other => panic!("{content}: {other:?}"),
            };
            assert_eq!(found, kind, "{content}");
            assert_eq!(state.store.generation(), Generation::default());
        }
        fs::write(&path, r#"{"version":1,"generation":2,"unknown":true,"artifacts":[{"key":"build/app/79e076832f50e6da","stamp":1,"ever_used":true,"later":1}]}"#).unwrap();
        let (state, problem) = State::load(&path);
        assert_eq!(problem, None);
        assert_eq!(state.store.stamp(&unit("79e076832f50e6da")), Some(Generation::new(1)));
    }

    /// Runs one fixture below alone in a child test process. A lock this process drops stays held
    /// while a child another test forked meanwhile still has the descriptor, until that child
    /// execs, so a zero-wait acquire right after a drop is only exact with no spawning beside it.
    fn run_fixture_alone(name: &str) {
        let fixture = format!("target_gc::state::tests::{name}");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", &fixture, "--test-threads=1"])
            .output()
            .expect("spawn lock fixture");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{fixture} did not pass:\nstdout:\n{stdout}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn cargo_locks_are_not_taken_while_cargo_holds_one() {
        run_fixture_alone("cargo_locks_are_not_taken_while_cargo_holds_one_fixture");
    }

    #[test]
    #[ignore = "run alone by cargo_locks_are_not_taken_while_cargo_holds_one"]
    fn cargo_locks_are_not_taken_while_cargo_holds_one_fixture() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        assert!(matches!(try_lock_cargo(profile).unwrap(), CargoLock::Missing));
        fs::write(profile.join(".cargo-lock"), b"").unwrap();
        fs::write(profile.join(".cargo-build-lock"), b"").unwrap();
        let cargo = File::options().read(true).write(true).open(profile.join(".cargo-lock")).unwrap();
        cargo.lock_shared().unwrap();
        assert!(matches!(try_lock_cargo(profile).unwrap(), CargoLock::Busy));
        let started = Instant::now();
        assert!(matches!(wait_for_cargo(profile, Duration::from_millis(120), || false).unwrap(), CargoLock::Busy));
        assert!(matches!(wait_for_cargo(profile, Duration::from_secs(60), || true).unwrap(), CargoLock::Interrupted));
        assert!(started.elapsed() >= Duration::from_millis(120));
        drop(cargo);
        let CargoLock::Held(held) = wait_for_cargo(profile, Duration::ZERO, || false).unwrap() else { panic!("nothing holds the locks") };
        let cargo = File::options().read(true).write(true).open(profile.join(".cargo-build-lock")).unwrap();
        assert!(matches!(cargo.try_lock_shared(), Err(TryLockError::WouldBlock)));
        drop(held);
        assert!(lock_within(&cargo, File::try_lock, Duration::from_secs(5), || false).unwrap());
    }

    #[test]
    fn the_state_lock_is_waited_for_only_as_long_as_cargo_locks_are() {
        let dir = tempfile::tempdir().unwrap();
        let gc_dir = GcDir::of(dir.path());
        gc_dir.create().unwrap();
        let held = gc_dir.lock(Duration::ZERO, || false).unwrap().expect("nothing holds the state lock");
        let started = Instant::now();
        assert!(gc_dir.lock(Duration::from_millis(120), || false).unwrap().is_none());
        assert!(started.elapsed() >= Duration::from_millis(120));
        let started = Instant::now();
        assert!(gc_dir.lock(Duration::from_secs(60), || true).unwrap().is_none());
        assert!(started.elapsed() < Duration::from_secs(30));
        drop(held);
        assert!(gc_dir.lock(Duration::from_secs(5), || false).unwrap().is_some());
    }

    #[test]
    fn a_command_that_holds_its_build_directory_keeps_collectors_out_of_every_profile_in_it() {
        run_fixture_alone("a_command_that_holds_its_build_directory_keeps_collectors_out_of_every_profile_in_it_fixture");
    }

    #[test]
    #[ignore = "run alone by a_command_that_holds_its_build_directory_keeps_collectors_out_of_every_profile_in_it"]
    fn a_command_that_holds_its_build_directory_keeps_collectors_out_of_every_profile_in_it_fixture() {
        let dir = tempfile::tempdir().unwrap();
        let build_dir = dir.path().join("target");
        let (host, cross) = (build_dir.join("debug"), build_dir.join("x86_64-unknown-linux-musl/debug"));
        fs::create_dir_all(&host).unwrap();
        fs::create_dir_all(&cross).unwrap();
        assert!(!in_use(&host).unwrap() && !in_use(&cross).unwrap());
        assert!(!GcDir::of(&build_dir).exists(), "a collector created the lock");
        let first = hold_in_use(&build_dir, Duration::ZERO, || false).unwrap().expect("nothing holds the lock");
        let second = hold_in_use(&build_dir, Duration::ZERO, || false).unwrap().expect("commands share the lock");
        assert!(in_use(&host).unwrap() && in_use(&cross).unwrap());
        assert!(!in_use(&dir.path().join("other/debug")).unwrap());
        drop(first);
        assert!(in_use(&host).unwrap(), "the second command still runs");
        drop(second);
        assert!(!in_use(&host).unwrap() && !in_use(&cross).unwrap());
        assert!(hold_in_use(&build_dir, Duration::ZERO, || false).unwrap().is_some(), "a collector's check left the lock held");

        let collector = File::open(GcDir::of(&build_dir).in_use_file()).unwrap();
        collector.lock().unwrap();
        let started = Instant::now();
        assert!(hold_in_use(&build_dir, Duration::from_millis(120), || false).unwrap().is_none());
        assert!(started.elapsed() >= Duration::from_millis(120));
        drop(collector);
        assert!(hold_in_use(&build_dir, Duration::ZERO, || false).unwrap().is_some());

        let blocked = dir.path().join("blocked");
        fs::create_dir_all(blocked.join("debug")).unwrap();
        fs::write(blocked.join(DIR_NAME), b"").unwrap();
        assert!(!in_use(&blocked.join("debug")).unwrap());
        assert!(hold_in_use(&blocked, Duration::ZERO, || false).is_err());
    }

    #[test]
    fn the_trash_holds_one_run_per_directory_and_empties_only_directories() {
        let dir = tempfile::tempdir().unwrap();
        let gc_dir = GcDir::of(dir.path());
        gc_dir.create().unwrap();
        let stale = gc_dir.trash_root().join("1-1");
        fs::create_dir_all(stale.join("0/nested")).unwrap();
        fs::write(gc_dir.trash_root().join("note"), b"").unwrap();
        let unit = dir.path().join("build/app/79e076832f50e6da");
        fs::create_dir_all(unit.join("out")).unwrap();
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep"), b"").unwrap();
        std::os::unix::fs::symlink(&outside, unit.join("out/link")).unwrap();
        let trash = Trash::new(&gc_dir);
        trash.take(&unit).unwrap();
        assert!(!unit.exists());
        assert!(trash.dir().join("0/out").is_dir());
        assert_eq!(trash.empty().unwrap(), 2);
        assert!(outside.join("keep").exists());
        assert!(gc_dir.trash_root().join("note").exists());
        assert!(!stale.exists());
    }

    #[test]
    fn lock_tests_hold_while_other_tests_spawn_processes() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let stop = AtomicBool::new(false);
        std::thread::scope(|threads| {
            for _ in 0..6 {
                threads.spawn(|| {
                    while !stop.load(Ordering::Relaxed) {
                        let _ = std::process::Command::new("/bin/true").status();
                    }
                });
            }
            let ran = std::panic::catch_unwind(|| {
                for _ in 0..4 {
                    cargo_locks_are_not_taken_while_cargo_holds_one();
                    a_command_that_holds_its_build_directory_keeps_collectors_out_of_every_profile_in_it();
                }
            });
            stop.store(true, Ordering::Relaxed);
            ran.unwrap();
        });
    }
}
