//! Collecting one profile directory: observe what a run used, plan, and remove, adapted from
//! cargo-gc, MIT.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::target_gc::fingerprint;
use crate::target_gc::fingerprint::Fingerprint;
use crate::target_gc::kache_auto;
use crate::target_gc::layout;
use crate::target_gc::layout::{ArtifactId, DiskArtifact, Layout, UnitId};
use crate::target_gc::lockfile;
use crate::target_gc::objects;
use crate::target_gc::outdated;
use crate::target_gc::outdated::{Cache, Current, PackageVersion, UnitFacts};
use crate::target_gc::state;
use crate::target_gc::state::{CargoLock, GcDir, Measured, State, Trash};
use crate::target_gc::store::{Generation, Observation, Retention, Store};

pub(crate) const FAULT_ENV: &str = "KACHE_CARGO_GC_TEST_FAULT";
const FAULT_AFTER_LEGACY_FINGERPRINT: &str = "after-legacy-fingerprint";
const TOOLCHAIN_WITNESSES: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Remove,
    DryRun,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Settings {
    pub retention: Retention,
    pub mode: Mode,
    pub lock_timeout: Duration,
    pub interrupted: fn() -> bool,
}

#[derive(Debug, Clone)]
pub(crate) struct RunEvidence {
    pub used: BTreeSet<ArtifactId>,
    pub packages: BTreeMap<UnitId, PackageVersion>,
    pub lockfiles: BTreeSet<PathBuf>,
    pub started_at: SystemTime,
}

#[derive(Debug, Clone)]
pub(crate) struct Removal {
    pub artifact: ArtifactId,
    pub bytes: u64,
    pub why: Why,
    pub serves: Option<UnitId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Why {
    Aged(LastUsed),
    Outdated,
    ExtraCache,
    UnitGone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LastUsed {
    GenerationsAgo(u64),
    Never,
}

#[derive(Debug, Clone)]
pub(crate) struct Superseded {
    pub unit: UnitId,
    pub files: Vec<PathBuf>,
    pub bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Removed,
    Planned,
    NothingDue,
    Adopting,
    CargoBusy,
    InUse,
    CollectorBusy,
    NoCargoLock,
    Interrupted,
    UnnamedUnits,
}

#[derive(Debug)]
pub(crate) struct Report {
    pub profile: PathBuf,
    pub generation: Generation,
    pub kept: usize,
    pub adopted: usize,
    pub removals: Vec<Removal>,
    pub superseded: Vec<Superseded>,
    pub outcome: Outcome,
    pub warnings: Vec<String>,
    pub unnamed: Vec<ArtifactId>,
}

struct Plan {
    disk: BTreeMap<ArtifactId, DiskArtifact>,
    removals: Vec<Removal>,
    superseded: Vec<Superseded>,
    adopted: usize,
}

impl Plan {
    fn due(&self) -> bool {
        !self.removals.is_empty() || !self.superseded.is_empty()
    }
}

pub(crate) fn collect_profile(profile: &Path, run: Option<&RunEvidence>, settings: Settings) -> io::Result<Report> {
    let gc_dir = GcDir::of(profile);
    if settings.mode == Mode::DryRun {
        return dry_run(profile, &gc_dir, run, settings);
    }
    gc_dir.create()?;
    let Some(_state_lock) = gc_dir.lock(settings.lock_timeout, settings.interrupted)? else {
        return Ok(Report { profile: profile.to_path_buf(), generation: Generation::default(), kept: 0, adopted: 0, removals: Vec::new(), superseded: Vec::new(), outcome: Outcome::CollectorBusy, warnings: Vec::new(), unnamed: Vec::new() });
    };
    let (loaded, mut warnings) = load_state(&gc_dir);
    if let Err(err) = state::empty_trash(&gc_dir.trash_root()) {
        warnings.push(format!("could not empty {}: {err}", gc_dir.trash_root().display()));
    }
    let generation = loaded.store.generation();
    let locks = match state::try_lock_cargo(profile)? {
        CargoLock::Busy => {
            let mut preview = loaded.clone();
            let mut plan = plan(&mut preview, profile, run, settings.retention)?;
            if let Some(unnamed) = unnamed_report(profile, generation, &plan, run, &mut warnings) {
                return Ok(unnamed);
            }
            if !plan.due() {
                preview.save(&gc_dir.state_file())?;
                return Ok(report(profile, &preview, plan, Outcome::NothingDue, warnings));
            }
            if preview.store.generation() == Generation::default() {
                plan.removals.clear();
                plan.superseded.clear();
                preview.save(&gc_dir.state_file())?;
                return Ok(report(profile, &preview, plan, Outcome::Adopting, warnings));
            }
            match state::wait_for_cargo(profile, settings.lock_timeout, settings.interrupted)? {
                CargoLock::Held(locks) => Some(locks),
                CargoLock::Busy => {
                    preview.save(&gc_dir.state_file())?;
                    return Ok(report(profile, &preview, plan, Outcome::CargoBusy, warnings));
                }
                CargoLock::Missing => None,
                CargoLock::Interrupted => {
                    plan.removals.clear();
                    plan.superseded.clear();
                    preview.save(&gc_dir.state_file())?;
                    return Ok(report(profile, &preview, plan, Outcome::Interrupted, warnings));
                }
            }
        }
        CargoLock::Held(locks) => Some(locks),
        CargoLock::Missing | CargoLock::Interrupted => None,
    };
    if locks.is_some() {
        remove_stopped_rustc_temp_dirs(profile, &mut warnings);
    }
    let mut state = loaded;
    let mut plan = plan(&mut state, profile, run, settings.retention)?;
    if let Some(unnamed) = unnamed_report(profile, generation, &plan, run, &mut warnings) {
        return Ok(unnamed);
    }
    let outcome = if state.store.generation() == Generation::default() && plan.due() {
        Some(Outcome::Adopting)
    } else if !plan.due() {
        Some(Outcome::NothingDue)
    } else if locks.is_none() {
        Some(Outcome::NoCargoLock)
    } else {
        None
    };
    if let Some(outcome) = outcome {
        if outcome == Outcome::Adopting {
            plan.removals.clear();
            plan.superseded.clear();
        }
        state.save(&gc_dir.state_file())?;
        return Ok(report(profile, &state, plan, outcome, warnings));
    }
    if state::in_use(profile)? {
        state.save(&gc_dir.state_file())?;
        return Ok(report(profile, &state, plan, Outcome::InUse, warnings));
    }
    let trash = Trash::new(&gc_dir);
    let removed = move_to_trash(&plan.removals, &plan.disk, &trash, settings.interrupted, &mut warnings)?;
    let interrupted = (settings.interrupted)();
    let superseded = if interrupted { Vec::new() } else { remove_superseded(std::mem::take(&mut plan.superseded), settings.interrupted, &mut warnings) };
    remove_empty_package_dirs(profile, &removed);
    drop(locks);
    plan.removals.retain(|removal| removed.contains(&removal.artifact));
    plan.superseded = superseded;
    state.store.forget(&removed);
    state.sizes.retain(|artifact, _| !removed.contains(artifact));
    state.packages.retain(|unit, _| !removed.contains(&ArtifactId::Unit(unit.clone())));
    state.save(&gc_dir.state_file())?;
    if !interrupted && let Err(err) = trash.empty() {
        warnings.push(format!("could not empty {}: {err}", gc_dir.trash_root().display()));
    }
    let outcome = if interrupted { Outcome::Interrupted } else { Outcome::Removed };
    let mut report = report(profile, &state, plan, outcome, warnings);
    report.kept = report.kept.saturating_sub(removed.len());
    Ok(report)
}

/// Remove the temporary directories a rustc that kache stopped on a cache hit
/// left in the legacy `deps/`, where units share one directory and nothing ties
/// a directory to the compiler that made it. Cargo's build lock is held, so no
/// compiler of this profile is live and none of them is another unit's.
fn remove_stopped_rustc_temp_dirs(profile: &Path, warnings: &mut Vec<String>) {
    let deps = profile.join("deps");
    let names = match crate::compile::rustc_temp_dirs_in(&deps) {
        Ok(names) => names,
        Err(err) if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => return,
        Err(err) => {
            warnings.push(format!("could not list {} for the temporary directories a stopped rustc left: {err}", deps.display()));
            return;
        }
    };
    for name in names {
        let path = deps.join(name);
        if let Err(err) = fs::remove_dir_all(&path) {
            warnings.push(format!("could not remove {}, left by a stopped rustc: {err}", path.display()));
        }
    }
}

fn report(profile: &Path, state: &State, plan: Plan, outcome: Outcome, warnings: Vec<String>) -> Report {
    let kept = match outcome {
        Outcome::Planned => plan.disk.len() - plan.removals.len(),
        _ => plan.disk.len(),
    };
    Report { profile: profile.to_path_buf(), generation: state.store.generation(), kept, adopted: plan.adopted, removals: plan.removals, superseded: plan.superseded, outcome, warnings, unnamed: Vec::new() }
}

fn unnamed_report(profile: &Path, generation: Generation, plan: &Plan, run: Option<&RunEvidence>, warnings: &mut Vec<String>) -> Option<Report> {
    let run = run?;
    let unnamed: Vec<ArtifactId> = plan
        .disk
        .values()
        .filter(|artifact| matches!(artifact.id, ArtifactId::Unit(_)) && artifact.modified.is_some_and(|modified| modified >= run.started_at) && !run.used.contains(&artifact.id))
        .map(|artifact| artifact.id.clone())
        .collect();
    if unnamed.is_empty() {
        return None;
    }
    Some(Report { profile: profile.to_path_buf(), generation, kept: plan.disk.len(), adopted: 0, removals: Vec::new(), superseded: Vec::new(), outcome: Outcome::UnnamedUnits, warnings: std::mem::take(warnings), unnamed })
}

fn dry_run(profile: &Path, gc_dir: &GcDir, run: Option<&RunEvidence>, settings: Settings) -> io::Result<Report> {
    let _state_lock = if gc_dir.exists() { gc_dir.lock(settings.lock_timeout, settings.interrupted)? } else { None };
    let (mut state, warnings) = load_state(gc_dir);
    let mut plan = plan(&mut state, profile, run, settings.retention)?;
    let outcome = if !plan.due() {
        Outcome::NothingDue
    } else if state.store.generation() == Generation::default() {
        plan.removals.clear();
        plan.superseded.clear();
        Outcome::Adopting
    } else {
        Outcome::Planned
    };
    Ok(report(profile, &state, plan, outcome, warnings))
}

fn load_state(gc_dir: &GcDir) -> (State, Vec<String>) {
    let (state, unreadable) = State::load(&gc_dir.state_file());
    let warnings = unreadable.map(|problem| format!("started over: the saved state was unreadable ({problem})"));
    (state, warnings.into_iter().collect())
}

fn plan(state: &mut State, profile: &Path, run: Option<&RunEvidence>, retention: Retention) -> io::Result<Plan> {
    let looked_at = SystemTime::now();
    let mut disk: BTreeMap<ArtifactId, DiskArtifact> = layout::scan(profile)?.into_iter().map(|artifact| (artifact.id.clone(), artifact)).collect();
    let mut serves = BTreeMap::new();
    for managed in kache_auto::scan(profile)? {
        if let Some(unit) = managed.serves {
            serves.insert(managed.artifact.id.clone(), unit);
        }
        disk.insert(managed.artifact.id.clone(), managed.artifact);
    }
    let scope = recompiled_since(&disk, run.and(state.observed_at));
    let (removals, adopted) = observe_and_plan(state, profile, &disk, &serves, run, retention);
    let superseded = plan_superseded(profile, &removals, scope.as_ref().map_or(objects::Scope::All, objects::Scope::Only))?;
    state.observed_at = Some(looked_at);
    Ok(Plan { disk, removals, superseded, adopted })
}

fn recompiled_since(disk: &BTreeMap<ArtifactId, DiskArtifact>, since: Option<SystemTime>) -> Option<BTreeSet<UnitId>> {
    let since = since?;
    Some(
        disk.values()
            .filter_map(|artifact| match &artifact.id {
                ArtifactId::Unit(unit) if artifact.modified.is_some_and(|modified| modified >= since) => Some(unit.clone()),
                _ => None,
            })
            .collect(),
    )
}

fn observe_and_plan(state: &mut State, profile: &Path, disk: &BTreeMap<ArtifactId, DiskArtifact>, serves: &BTreeMap<ArtifactId, UnitId>, run: Option<&RunEvidence>, retention: Retention) -> (Vec<Removal>, usize) {
    let observation = observe(disk, serves, &state.store, run, state.observed_at);
    let observed = state.store.observe(&observation, ArtifactId::starts_generation);
    state.sizes.retain(|artifact, _| disk.contains_key(artifact));
    state.packages.retain(|unit, _| disk.contains_key(&ArtifactId::Unit(unit.clone())));
    if let Some(run) = run {
        learn(state, profile, disk, run);
    }
    let current = current(state);
    if retention.max_bytes.is_some() {
        for artifact in disk.values() {
            size_of(artifact, &mut state.sizes);
        }
    }
    let sizes = &state.sizes;
    let mut served_bytes: BTreeMap<ArtifactId, u64> = BTreeMap::new();
    for (managed, unit) in serves {
        *served_bytes.entry(ArtifactId::Unit(unit.clone())).or_default() += sizes.get(managed).map_or(0, |measured| measured.bytes);
    }
    let aged = state.store.plan(retention, |artifact| sizes.get(artifact).map_or(0, |measured| measured.bytes) + served_bytes.get(artifact).copied().unwrap_or(0));
    let generation = state.store.generation();
    let mut planned: Vec<(ArtifactId, Why)> = Vec::new();
    for artifact in aged {
        let last_used = if state.store.ever_used(&artifact) { LastUsed::GenerationsAgo(generation.since(state.store.stamp(&artifact).unwrap_or(generation))) } else { LastUsed::Never };
        planned.push((artifact, Why::Aged(last_used)));
    }
    let units: Vec<UnitId> = disk.keys().filter_map(|artifact| match artifact {
        ArtifactId::Unit(unit) => Some(unit.clone()),
        ArtifactId::Incremental(_) | ArtifactId::KacheAuto(_) => None,
    }).collect();
    let inputs = outdated_inputs(disk, &current, &state.packages);
    if !planned.is_empty() || state.outdated_checked != Some(inputs) {
        let fingerprints = fingerprint::read_all(profile, &units);
        let (more, settled) = plan_outdated(state, &current, disk, &fingerprints, &observation.used, &planned);
        planned.extend(more);
        state.outdated_checked = settled.then(|| {
            let removed: BTreeSet<&ArtifactId> = planned.iter().map(|(artifact, _)| artifact).collect();
            let left: BTreeMap<ArtifactId, DiskArtifact> = disk.iter().filter(|(artifact, _)| !removed.contains(artifact)).map(|(artifact, found)| (artifact.clone(), found.clone())).collect();
            let packages = state.packages.iter().filter(|(unit, _)| !removed.contains(&ArtifactId::Unit((*unit).clone()))).map(|(unit, package)| (unit.clone(), package.clone())).collect();
            outdated_inputs(&left, &current, &packages)
        });
    }
    let followed = kache_auto::follow_units(serves, &planned, disk);
    planned.extend(followed);
    let removals = planned.into_iter().map(|(artifact, why)| Removal { bytes: size_of(&disk[&artifact], &mut state.sizes), why, serves: serves.get(&artifact).cloned(), artifact }).collect();
    (removals, observed.adopted)
}

fn learn(state: &mut State, profile: &Path, disk: &BTreeMap<ArtifactId, DiskArtifact>, run: &RunEvidence) {
    for (unit, package) in &run.packages {
        if disk.contains_key(&ArtifactId::Unit(unit.clone())) {
            state.packages.insert(unit.clone(), package.clone());
        }
    }
    let mut newest: Vec<(Option<SystemTime>, &UnitId)> = run
        .used
        .iter()
        .filter_map(|artifact| match artifact {
            ArtifactId::Unit(unit) => Some((disk.get(artifact)?.modified, unit)),
            ArtifactId::Incremental(_) | ArtifactId::KacheAuto(_) => None,
        })
        .collect();
    newest.sort_by(|a, b| b.cmp(a));
    let rustc: BTreeSet<u64> = newest.iter().take(TOOLCHAIN_WITNESSES).filter_map(|(_, unit)| fingerprint::read(&layout::fingerprint_dir(profile, unit)).rustc).collect();
    for lock in &run.lockfiles {
        let known = state.workspaces.entry(lock.clone()).or_default();
        if !rustc.is_empty() {
            *known = rustc.clone();
        }
    }
}

fn current(state: &mut State) -> Current {
    let mut packages = Some(BTreeSet::new());
    state.workspaces.retain(|lock, _| match lockfile::read(lock) {
        lockfile::Read::Packages(listed) => {
            if let Some(packages) = packages.as_mut() {
                packages.extend(listed);
            }
            true
        }
        lockfile::Read::Missing => false,
        lockfile::Read::Unknown => {
            packages = None;
            true
        }
    });
    if state.workspaces.is_empty() {
        return Current::default();
    }
    let rustc = (!state.workspaces.values().any(BTreeSet::is_empty)).then(|| state.workspaces.values().flatten().copied().collect());
    Current { packages, rustc }
}

fn outdated_inputs(disk: &BTreeMap<ArtifactId, DiskArtifact>, current: &Current, packages: &BTreeMap<UnitId, PackageVersion>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::hash::DefaultHasher::new();
    for artifact in disk.keys().filter(|artifact| !matches!(artifact, ArtifactId::KacheAuto(_))) {
        artifact.hash(&mut hasher);
        if let ArtifactId::Unit(unit) = artifact {
            packages.get(unit).hash(&mut hasher);
        }
    }
    current.hash(&mut hasher);
    hasher.finish()
}

fn plan_outdated(state: &State, current: &Current, disk: &BTreeMap<ArtifactId, DiskArtifact>, fingerprints: &BTreeMap<UnitId, Fingerprint>, used: &BTreeSet<ArtifactId>, planned: &[(ArtifactId, Why)]) -> (Vec<(ArtifactId, Why)>, bool) {
    let planned: BTreeSet<&ArtifactId> = planned.iter().map(|(artifact, _)| artifact).collect();
    let facts: BTreeMap<ArtifactId, UnitFacts> = fingerprints
        .iter()
        .map(|(unit, fingerprint)| {
            let facts = UnitFacts { package: state.packages.get(unit).cloned(), fingerprint: fingerprint.hash, rustc: fingerprint.rustc, deps: fingerprint.deps.clone() };
            (ArtifactId::Unit(unit.clone()), facts)
        })
        .collect();
    let unprotected = outdated::outdated(&facts, current, &BTreeSet::new());
    let outdated: BTreeSet<ArtifactId> = unprotected.iter().filter(|unit| !planned.contains(unit) && !used.contains(*unit)).cloned().collect();
    let mut units_left: BTreeMap<String, usize> = BTreeMap::new();
    for (unit, fingerprint) in fingerprints {
        let artifact = ArtifactId::Unit(unit.clone());
        if let Some(krate) = &fingerprint.krate
            && !planned.contains(&artifact)
            && !outdated.contains(&artifact)
        {
            *units_left.entry(krate.clone()).or_default() += 1;
        }
    }
    let caches: Vec<Cache<ArtifactId>> = disk
        .values()
        .filter_map(|artifact| match &artifact.id {
            ArtifactId::Incremental(name) if !planned.contains(&artifact.id) => Some(Cache { key: artifact.id.clone(), name: name.clone(), modified: artifact.modified }),
            _ => None,
        })
        .collect();
    let extra = outdated::extra_caches(&caches, &units_left, &BTreeSet::new());
    let settled = unprotected.iter().all(|unit| planned.contains(unit) || outdated.contains(unit)) && extra.iter().all(|cache| !used.contains(cache));
    let outdated = outdated.into_iter().map(|unit| (unit, Why::Outdated));
    let extra = extra.into_iter().filter(|cache| !used.contains(cache)).map(|cache| (cache, Why::ExtraCache));
    (outdated.chain(extra).collect(), settled)
}

fn observe(disk: &BTreeMap<ArtifactId, DiskArtifact>, serves: &BTreeMap<ArtifactId, UnitId>, store: &Store<ArtifactId>, run: Option<&RunEvidence>, since: Option<SystemTime>) -> Observation<ArtifactId> {
    let since = since.or(run.map(|run| run.started_at));
    let written_since = |artifact: &DiskArtifact| match (artifact.modified, since) {
        (Some(modified), Some(since)) => modified >= since,
        _ => false,
    };
    let unmarked_first_seen = |artifact: &DiskArtifact| matches!(artifact.id, ArtifactId::KacheAuto(_)) && store.stamp(&artifact.id).is_none();
    let tracked: Vec<&DiskArtifact> = disk.values().filter(|artifact| !serves.contains_key(&artifact.id)).collect();
    let mut used: BTreeSet<ArtifactId> = tracked.iter().filter(|artifact| written_since(artifact) || unmarked_first_seen(artifact)).map(|artifact| artifact.id.clone()).collect();
    if let Some(run) = run {
        used.extend(run.used.iter().cloned());
    }
    Observation { present: tracked.iter().map(|artifact| artifact.id.clone()).collect(), used }
}

fn size_of(artifact: &DiskArtifact, sizes: &mut BTreeMap<ArtifactId, Measured>) -> u64 {
    let modified_ns = artifact.modified.and_then(state::unix_nanos);
    if let Some(measured) = sizes.get(&artifact.id)
        && measured.modified_ns.is_some()
        && measured.modified_ns == modified_ns
    {
        return measured.bytes;
    }
    let bytes = artifact.paths.iter().map(|path| disk_usage(path)).sum();
    sizes.insert(artifact.id.clone(), Measured { bytes, modified_ns });
    bytes
}

fn disk_usage(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let Ok(metadata) = fs::symlink_metadata(path) else { return 0 };
    let own = metadata.blocks() * 512;
    if !metadata.is_dir() {
        return own;
    }
    let Ok(entries) = fs::read_dir(path) else { return own };
    own + entries.flatten().map(|entry| disk_usage(&entry.path())).sum::<u64>()
}

fn plan_superseded(profile: &Path, removals: &[Removal], scope: objects::Scope) -> io::Result<Vec<Superseded>> {
    let removed: BTreeSet<&UnitId> = removals
        .iter()
        .filter_map(|removal| match &removal.artifact {
            ArtifactId::Unit(unit) => Some(unit),
            ArtifactId::Incremental(_) | ArtifactId::KacheAuto(_) => None,
        })
        .collect();
    let mut found = Vec::new();
    for unit in objects::scan(profile, scope)? {
        if removed.contains(&unit.unit) {
            continue;
        }
        let files: Vec<PathBuf> = objects::superseded(&unit).into_iter().map(|object| object.path.clone()).collect();
        if files.is_empty() {
            continue;
        }
        let bytes = objects::freed_bytes(&files.iter().map(PathBuf::as_path).collect::<Vec<_>>());
        found.push(Superseded { unit: unit.unit, files, bytes });
    }
    Ok(found)
}

fn remove_superseded(planned: Vec<Superseded>, interrupted: fn() -> bool, warnings: &mut Vec<String>) -> Vec<Superseded> {
    let mut removed = Vec::new();
    for mut set in planned {
        if interrupted() {
            break;
        }
        let mut failed = 0;
        set.files.retain(|path| match fs::remove_file(path) {
            Ok(()) => true,
            Err(err) if err.kind() == io::ErrorKind::NotFound => false,
            Err(err) => {
                if failed == 0 {
                    warnings.push(format!("left object files of {} behind: {}: {err}", set.unit, path.display()));
                }
                failed += 1;
                false
            }
        });
        if failed > 0 {
            set.bytes = 0;
        }
        if !set.files.is_empty() {
            removed.push(set);
        }
    }
    removed
}

fn move_to_trash(plan: &[Removal], disk: &BTreeMap<ArtifactId, DiskArtifact>, trash: &Trash, interrupted: fn() -> bool, warnings: &mut Vec<String>) -> io::Result<BTreeSet<ArtifactId>> {
    let fault = std::env::var_os(FAULT_ENV).is_some_and(|value| value == FAULT_AFTER_LEGACY_FINGERPRINT);
    let mut removed = BTreeSet::new();
    for removal in plan {
        if interrupted() {
            break;
        }
        let artifact = &removal.artifact;
        let mut paths = disk[artifact].paths.iter();
        let Some(first) = paths.next() else { continue };
        let taken = match artifact {
            ArtifactId::KacheAuto(_) => kache_auto::retire(first, trash),
            _ => trash.take(first),
        };
        if let Err(err) = taken {
            warnings.push(format!("kept {artifact}: could not move {}: {err}", first.display()));
            continue;
        }
        removed.insert(artifact.clone());
        if fault && matches!(artifact, ArtifactId::Unit(UnitId { layout: Layout::Legacy, .. })) {
            return Err(io::Error::other(format!("{FAULT_ENV} stopped the collector after it moved {}", first.display())));
        }
        for path in paths {
            if let Err(err) = trash.take(path) {
                warnings.push(format!("left {} behind: {err}", path.display()));
            }
        }
    }
    Ok(removed)
}

fn remove_empty_package_dirs(profile: &Path, removed: &BTreeSet<ArtifactId>) {
    let packages: BTreeSet<&str> = removed
        .iter()
        .filter_map(|artifact| match artifact {
            ArtifactId::Unit(unit) if unit.layout == Layout::PerUnit => Some(unit.package.as_str()),
            _ => None,
        })
        .collect();
    for package in packages {
        let _ = fs::remove_dir(profile.join("build").join(package));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroU64;

    const LOCK: &str = "version = 4\n\n[[package]]\nname = \"itoa\"\nversion = \"1.0.19\"\n";

    fn state_with(locks: &[(&Path, &[u64])]) -> State {
        let mut state = State::default();
        for (lock, rustc) in locks {
            state.workspaces.insert(lock.to_path_buf(), rustc.iter().copied().collect());
        }
        state
    }

    #[test]
    fn what_is_current_comes_from_every_lock_file_and_toolchain() {
        let dir = tempfile::tempdir().unwrap();
        let (one, two) = (dir.path().join("one.lock"), dir.path().join("two.lock"));
        fs::write(&one, LOCK).unwrap();
        fs::write(&two, LOCK.replace("itoa", "memchr")).unwrap();
        let mut state = state_with(&[(&one, &[7]), (&two, &[8])]);
        let current = current(&mut state);
        let names: BTreeSet<String> = current.packages.unwrap().into_iter().map(|p| p.name).collect();
        assert_eq!(names, BTreeSet::from(["itoa".to_owned(), "memchr".to_owned()]));
        assert_eq!(current.rustc, Some(BTreeSet::from([7, 8])));
    }

    #[test]
    fn a_lock_file_that_is_gone_stops_counting() {
        let dir = tempfile::tempdir().unwrap();
        let (kept, gone) = (dir.path().join("kept.lock"), dir.path().join("gone.lock"));
        fs::write(&kept, LOCK).unwrap();
        let mut state = state_with(&[(&kept, &[7]), (&gone, &[8])]);
        let current = current(&mut state);
        assert_eq!(current.packages.map(|packages| packages.len()), Some(1));
        assert_eq!(current.rustc, Some(BTreeSet::from([7])));
        assert!(!state.workspaces.contains_key(&gone));
        assert_eq!(super::current(&mut State::default()), Current::default());
    }

    #[test]
    fn what_is_not_known_makes_nothing_current_to_compare_with() {
        let dir = tempfile::tempdir().unwrap();
        let (lock, unreadable) = (dir.path().join("Cargo.lock"), dir.path().join("unreadable"));
        fs::write(&lock, LOCK).unwrap();
        fs::create_dir(&unreadable).unwrap();
        let mut state = state_with(&[(&lock, &[7]), (&unreadable, &[7])]);
        assert_eq!(current(&mut state).packages, None);
        let other = dir.path().join("other.lock");
        fs::write(&other, LOCK).unwrap();
        let mut state = state_with(&[(&lock, &[7]), (&other, &[])]);
        assert_eq!(current(&mut state).rustc, None);
    }

    fn touch(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"x").unwrap();
    }

    fn keep_one() -> Settings {
        Settings { retention: Retention { keep: NonZeroU64::new(1).unwrap(), max_bytes: None }, mode: Mode::Remove, lock_timeout: Duration::from_secs(30), interrupted: || false }
    }

    #[test]
    fn back_to_back_collections_succeed_while_other_threads_spawn_processes() {
        let stop = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            for _ in 0..6 {
                scope.spawn(|| {
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        let _ = std::process::Command::new("/bin/true").status();
                    }
                });
            }
            struct Stop<'a>(&'a std::sync::atomic::AtomicBool);
            impl Drop for Stop<'_> {
                fn drop(&mut self) {
                    self.0.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
            let _stop = Stop(&stop);
            for _ in 0..200 {
                let dir = tempfile::tempdir().unwrap();
                touch(&dir.path().join(".cargo-lock"));
                touch(&dir.path().join("build/app/79e076832f50e6da/fingerprint/invoked.timestamp"));
                for _ in 0..2 {
                    let report = collect_profile(dir.path(), None, keep_one()).unwrap();
                    assert_ne!(report.outcome, Outcome::CollectorBusy, "{report:?}");
                }
            }
        });
    }

    #[test]
    fn a_profile_without_a_generation_of_its_own_loses_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        touch(&profile.join(".cargo-lock"));
        touch(&profile.join("build/app/79e076832f50e6da/fingerprint/lib-app"));
        touch(&profile.join("build/app/79e076832f50e6da/out/a.cgu.old.rcgu.o"));
        touch(&profile.join("incremental/app-1aaa/s-1/dep-graph.bin"));
        touch(&profile.join("incremental/app-2bbb/s-1/dep-graph.bin"));
        let report = collect_profile(profile, None, keep_one()).unwrap();
        assert!(matches!(report.outcome, Outcome::Adopting | Outcome::NothingDue), "{report:?}");
        assert!(report.removals.is_empty());
        assert!(profile.join("incremental/app-1aaa").is_dir() && profile.join("incremental/app-2bbb").is_dir());
        assert_eq!(report.adopted, 3);
    }

    #[test]
    fn kache_auto_state_follows_its_unit_and_unmarked_state_waits_for_a_generation() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        touch(&profile.join(".cargo-lock"));
        let unit = profile.join("build/app/79e076832f50e6da");
        touch(&unit.join("fingerprint/invoked.timestamp"));
        let managed = |key: char, fingerprint: Option<&str>| {
            let dir = profile.join("incremental.kache-auto/v3").join(key.to_string().repeat(64));
            touch(&dir.join("rustc/s-1/dep-graph.bin"));
            touch(&dir.join("state.json"));
            if let Some(fingerprint) = fingerprint {
                fs::write(dir.join("cargo-unit.json"), format!("{{\"schema\":1,\"fingerprint\":\"{fingerprint}\"}}")).unwrap();
            }
            dir
        };
        let served = managed('a', Some("build/app/79e076832f50e6da/fingerprint"));
        let orphan = managed('b', Some("build/app/855cbe78cdaa3efc/fingerprint"));
        let unmarked = managed('c', None);
        let adopted = collect_profile(profile, None, keep_one()).unwrap();
        assert!(matches!(adopted.outcome, Outcome::Adopting | Outcome::NothingDue), "{adopted:?}");
        assert!(adopted.removals.is_empty() && served.is_dir() && orphan.is_dir() && unmarked.is_dir(), "{adopted:?}");

        fs::File::options().write(true).open(unit.join("fingerprint/invoked.timestamp")).unwrap().set_modified(SystemTime::now() + Duration::from_secs(1)).unwrap();
        let report = collect_profile(profile, None, keep_one()).unwrap();
        assert_eq!(report.outcome, Outcome::Removed, "{report:?}");
        let removed: BTreeMap<String, (Why, Option<String>)> = report.removals.iter().map(|removal| (removal.artifact.key(), (removal.why, removal.serves.as_ref().map(ToString::to_string)))).collect();
        assert_eq!(removed, BTreeMap::from([
            (format!("incremental.kache-auto/v3/{}", "b".repeat(64)), (Why::UnitGone, Some("app-855cbe78cdaa3efc".to_owned()))),
            (format!("incremental.kache-auto/v3/{}", "c".repeat(64)), (Why::Aged(LastUsed::GenerationsAgo(1)), None)),
        ]));
        assert!(report.removals.iter().all(|removal| removal.bytes > 0), "{report:?}");
        assert!(served.join("rustc/s-1/dep-graph.bin").is_file() && unit.is_dir());
        assert!(!orphan.exists() && !unmarked.exists());
        assert!(profile.join("incremental.kache-auto/v3").is_dir());
    }

    fn write_unit(profile: &Path, package: &str, hash: &str, fingerprint: &str, rustc: u64, deps: &[&str]) -> UnitId {
        let dir = profile.join("build").join(package).join(hash).join("fingerprint");
        touch(&dir.join("invoked.timestamp"));
        fs::write(dir.join(format!("lib-{package}")), fingerprint).unwrap();
        let deps: Vec<String> = deps.iter().map(|dep| format!("[1,\"{package}\",false,{}]", u64::from_le_bytes(u64::from_str_radix(dep, 16).unwrap().to_be_bytes()))).collect();
        fs::write(dir.join(format!("lib-{package}.json")), format!("{{\"rustc\":{rustc},\"deps\":[{}]}}", deps.join(","))).unwrap();
        UnitId { layout: Layout::PerUnit, package: package.to_owned(), hash: crate::target_gc::layout::UnitHash::parse(hash).unwrap() }
    }

    fn lock_listing(dep_version: &str) -> String {
        format!("version = 4\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"dep\"\nversion = \"{dep_version}\"\n")
    }

    fn evidence(used: &[&UnitId], lock: &Path) -> RunEvidence {
        let packages = used.iter().map(|unit| ((*unit).clone(), PackageVersion { name: unit.package.clone(), version: "0.1.0".to_owned() })).collect();
        RunEvidence { used: used.iter().map(|unit| ArtifactId::Unit((*unit).clone())).collect(), packages, lockfiles: BTreeSet::from([lock.to_path_buf()]), started_at: SystemTime::now() + Duration::from_secs(3600) }
    }

    fn removed_units(report: &Report) -> BTreeSet<String> {
        report.removals.iter().map(|removal| removal.artifact.to_string()).collect()
    }

    #[test]
    fn fingerprints_are_read_again_only_when_what_outdated_units_depend_on_changed() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("target/debug");
        touch(&profile.join(".cargo-lock"));
        let lock = dir.path().join("Cargo.lock");
        fs::write(&lock, lock_listing("0.1.0")).unwrap();
        let dep = write_unit(&profile, "dep", "855cbe78cdaa3efc", "0200000000000000", 7, &[]);
        let app = write_unit(&profile, "app", "79e076832f50e6da", "0100000000000000", 7, &["0200000000000000"]);
        let both = evidence(&[&app, &dep], &lock);
        let first = collect_profile(&profile, Some(&both), keep_one()).unwrap();
        assert!(first.removals.is_empty(), "{first:?}");
        let (state, _) = State::load(&GcDir::of(&profile).state_file());
        let checked = state.outdated_checked.expect("a collection that found nothing outdated records what it checked");

        let json = profile.join("build/dep/855cbe78cdaa3efc/fingerprint/lib-dep.json");
        fs::write(&json, "{\"rustc\":99,\"deps\":[]}").unwrap();
        let skipped = collect_profile(&profile, Some(&evidence(&[&app], &lock)), keep_one()).unwrap();
        assert!(skipped.removals.is_empty(), "nothing it depends on changed, so the fingerprints were not read: {skipped:?}");
        assert_eq!(State::load(&GcDir::of(&profile).state_file()).0.outdated_checked, Some(checked));
        fs::write(&json, "{\"rustc\":7,\"deps\":[]}").unwrap();

        fs::write(&lock, lock_listing("0.2.0")).unwrap();
        let protected = collect_profile(&profile, Some(&both), keep_one()).unwrap();
        assert!(protected.removals.is_empty(), "units the run used stay: {protected:?}");
        assert_eq!(State::load(&GcDir::of(&profile).state_file()).0.outdated_checked, None, "an outdated unit is left");
        let unused = collect_profile(&profile, Some(&evidence(&[], &lock)), keep_one()).unwrap();
        assert_eq!(removed_units(&unused), BTreeSet::from([app.to_string(), dep.to_string()]), "{unused:?}");
        assert!(unused.removals.iter().all(|removal| removal.why == Why::Outdated), "{unused:?}");
    }

    #[test]
    fn a_first_collection_finds_units_no_lock_file_lists() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("target/debug");
        touch(&profile.join(".cargo-lock"));
        let lock = dir.path().join("Cargo.lock");
        fs::write(&lock, lock_listing("0.2.0")).unwrap();
        let dep = write_unit(&profile, "dep", "855cbe78cdaa3efc", "0200000000000000", 7, &[]);
        let app = write_unit(&profile, "app", "79e076832f50e6da", "0100000000000000", 7, &[]);
        let mut run = evidence(&[&app], &lock);
        run.packages.insert(dep.clone(), PackageVersion { name: "dep".to_owned(), version: "0.1.0".to_owned() });
        let report = collect_profile(&profile, Some(&run), keep_one()).unwrap();
        assert_eq!(removed_units(&report), BTreeSet::from([dep.to_string()]), "{report:?}");
    }

    #[test]
    fn units_a_run_wrote_but_did_not_name_keep_the_profile_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("target/debug");
        touch(&profile.join(".cargo-lock"));
        let lock = dir.path().join("Cargo.lock");
        fs::write(&lock, lock_listing("0.1.0")).unwrap();
        let app = write_unit(&profile, "app", "79e076832f50e6da", "0100000000000000", 7, &[]);
        let dep = write_unit(&profile, "dep", "855cbe78cdaa3efc", "0200000000000000", 7, &[]);
        let mut run = evidence(&[&app], &lock);
        run.started_at = SystemTime::now() - Duration::from_secs(3600);
        let report = collect_profile(&profile, Some(&run), keep_one()).unwrap();
        assert_eq!(report.outcome, Outcome::UnnamedUnits, "{report:?}");
        assert_eq!(report.unnamed, [ArtifactId::Unit(dep)]);
        assert!(!GcDir::of(&profile).state_file().exists(), "an unnamed unit leaves no state");
        run.used.extend(report.unnamed.iter().cloned());
        assert_ne!(collect_profile(&profile, Some(&run), keep_one()).unwrap().outcome, Outcome::UnnamedUnits);
    }

    /// An interrupted collection does not wait for the state lock, and a concurrent test's
    /// fork holds an inherited copy of the lock's descriptor until it execs.
    fn collect_uncontended(profile: &Path, settings: Settings) -> Report {
        for _ in 0..100 {
            let report = collect_profile(profile, None, settings).unwrap();
            if report.outcome != Outcome::CollectorBusy {
                return report;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the state lock of {} stayed held", profile.display());
    }

    #[test]
    fn an_interrupt_stops_before_the_next_unit_and_keeps_the_state_readable() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        touch(&profile.join(".cargo-lock"));
        let old = profile.join("build/app/79e076832f50e6da");
        let new = profile.join("build/app/855cbe78cdaa3efc");
        touch(&old.join("fingerprint/invoked.timestamp"));
        touch(&new.join("fingerprint/invoked.timestamp"));
        collect_profile(profile, None, keep_one()).unwrap();
        fs::File::options().write(true).open(new.join("fingerprint/invoked.timestamp")).unwrap().set_modified(SystemTime::now() + Duration::from_secs(1)).unwrap();
        let interrupted = Settings { interrupted: || true, ..keep_one() };
        let preview = collect_uncontended(profile, Settings { mode: Mode::DryRun, ..interrupted });
        assert_eq!(preview.removals.len(), 1, "{preview:?}");
        let cargo = fs::File::open(profile.join(".cargo-lock")).unwrap();
        cargo.lock_shared().unwrap();
        let waiting = collect_uncontended(profile, interrupted);
        assert_eq!(waiting.outcome, Outcome::Interrupted, "{waiting:?}");
        assert!(waiting.removals.is_empty() && waiting.superseded.is_empty(), "{waiting:?}");
        assert!(old.is_dir() && new.is_dir());
        drop(cargo);
        let report = collect_uncontended(profile, interrupted);
        assert_eq!(report.outcome, Outcome::Interrupted, "{report:?}");
        assert!(report.removals.is_empty() && old.is_dir() && new.is_dir());
        assert!(!profile.join(".kache-gc/trash").exists() || state::empty_trash(&profile.join(".kache-gc/trash")).unwrap() == 0);
        let (state, problem) = State::load(&GcDir::of(profile).state_file());
        assert_eq!((problem, state.store.generation()), (None, Generation::new(1)));
        let report = collect_profile(profile, None, keep_one()).unwrap();
        assert_eq!(report.outcome, Outcome::Removed, "{report:?}");
        assert!(!old.exists() && new.is_dir());
    }
}
