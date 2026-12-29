//! unit scanning adapted from cargo-gc, MIT.

pub(crate) mod auto;
mod cargo_log;
mod cargo_run;
pub(crate) mod collect;
pub(crate) mod command;
mod fingerprint;
mod kache_auto;
mod layout;
mod lockfile;
mod objects;
mod outdated;
pub(crate) mod printer;
pub(crate) mod signals;
mod state;
pub(crate) mod store;
#[cfg(test)]
mod test_rng;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone, deser::Serialize)]
pub(crate) struct Bytes {
    pub allocated: u64,
    pub shared: u64,
    pub private: u64,
    pub unknown: u64,
    pub private_by_category: BTreeMap<String, u64>,
    pub unit_kind_bytes: BTreeMap<String, u64>,
    pub unit_kind_shared_bytes: BTreeMap<String, u64>,
    pub unit_kind_unknown_bytes: BTreeMap<String, u64>,
}

impl Default for Bytes {
    fn default() -> Self {
        Self {
            allocated: 0, shared: 0, private: 0, unknown: 0,
            private_by_category: ["incremental", "incremental.kache-auto", "stale_codegen_objects", "deps", "rlib", "rmeta", "build_script_out", "executables", "other"].into_iter().map(|name| (name.to_string(), 0)).collect(),
            unit_kind_bytes: BTreeMap::new(),
            unit_kind_shared_bytes: BTreeMap::new(),
            unit_kind_unknown_bytes: BTreeMap::new(),
        }
    }
}

#[derive(Debug, deser::Serialize)]
pub(crate) struct ProfileReport {
    pub path: String,
    pub layouts: Vec<String>,
    pub units: usize,
    pub bytes: Bytes,
}

#[derive(Debug, deser::Serialize)]
pub(crate) struct TargetReport {
    pub target_dir: String,
    pub measurement: &'static str,
    pub profiles: Vec<ProfileReport>,
    pub other: Bytes,
    pub total: Bytes,
}

#[derive(Debug)]
struct Unit {
    hash: String,
    kind: String,
    root: PathBuf,
    invoked: Option<SystemTime>,
    split: bool,
}

fn entries(path: &Path) -> io::Result<Vec<fs::DirEntry>> {
    match fs::read_dir(path) {
        Ok(entries) => entries.collect(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

fn dirs(path: &Path) -> io::Result<Vec<PathBuf>> {
    let mut result = Vec::new();
    for entry in entries(path)? {
        if entry.file_type()?.is_dir() { result.push(entry.path()); }
    }
    result.sort();
    Ok(result)
}

fn kind(fingerprint: &Path) -> io::Result<String> {
    for entry in entries(fingerprint)? {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        for prefix in ["run-build-script-", "build-script-", "lib-", "bin-", "test-", "example-", "bench-"] {
            if name.starts_with(prefix) { return Ok(prefix.trim_end_matches('-').to_string()); }
        }
    }
    Ok("unknown".to_string())
}

fn units(profile: &Path) -> io::Result<Vec<Unit>> {
    let mut result = Vec::new();
    for root in dirs(&profile.join(".fingerprint"))? {
        let Some(name) = root.file_name().and_then(|x| x.to_str()) else { continue };
        if crate::cargo_layout::legacy_unit_package(name).is_none() { continue; }
        let Some((_, hash)) = name.rsplit_once('-') else { continue };
        result.push(Unit { hash: hash.to_string(), kind: kind(&root)?, invoked: fs::metadata(root.join("invoked.timestamp")).and_then(|m| m.modified()).ok(), root, split: false });
    }
    for package in dirs(&profile.join("build"))? {
        for root in dirs(&package)? {
            let Some(hash) = root.file_name().and_then(|x| x.to_str()) else { continue };
            if !crate::cargo_layout::is_unit_hash(hash) { continue; }
            let fingerprint = root.join("fingerprint");
            result.push(Unit { hash: hash.to_string(), kind: kind(&fingerprint)?, invoked: fs::metadata(fingerprint.join("invoked.timestamp")).and_then(|m| m.modified()).ok(), root: root.clone(), split: true });
        }
    }
    Ok(result)
}

fn is_profile(path: &Path) -> bool {
    (path.join(".cargo-lock").is_file() || path.join(".cargo-build-lock").is_file())
        && (path.join(".fingerprint").is_dir() || path.join("build").is_dir())
}

fn profiles(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for child in dirs(root)? {
        if is_profile(&child) { found.push(child); continue; }
        for nested in dirs(&child)? {
            if is_profile(&nested) { found.push(nested); }
        }
    }
    found.sort();
    Ok(found)
}

fn object_name(name: &str) -> Option<(&str, &str)> {
    let stem = name.strip_suffix(".rcgu.o").or_else(|| name.strip_suffix(".rcgu.dwo"))?;
    let (prefix, invocation) = stem.rsplit_once('.')?;
    let (base, cgu) = prefix.rsplit_once('.')?;
    let valid = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    if base.is_empty() || !valid(cgu) || !valid(invocation) { return None; }
    Some((base, invocation))
}

struct UnitIndex<'a> {
    split: BTreeMap<PathBuf, &'a Unit>,
    legacy_names: BTreeMap<String, &'a Unit>,
    legacy_hashes: BTreeMap<String, &'a Unit>,
}

impl<'a> UnitIndex<'a> {
    fn new(units: &'a [Unit]) -> Self {
        let mut index = Self { split: BTreeMap::new(), legacy_names: BTreeMap::new(), legacy_hashes: BTreeMap::new() };
        for unit in units {
            if unit.split { index.split.insert(unit.root.clone(), unit); }
            else {
                if let Some(name) = unit.root.file_name().and_then(|name| name.to_str()) { index.legacy_names.insert(name.to_string(), unit); }
                index.legacy_hashes.insert(unit.hash.clone(), unit);
            }
        }
        index
    }

    fn unit_for(&self, profile: &Path, path: &Path) -> Option<&'a Unit> {
        let relative = path.strip_prefix(profile).ok()?;
        let components: Vec<_> = relative.components().collect();
        if components.len() < 2 { return None; }
        let top = components[0].as_os_str().to_str()?;
        let name = components[1].as_os_str().to_str()?;
        if top == "build" && components.len() >= 3 {
            let root = profile.join("build").join(components[1].as_os_str()).join(components[2].as_os_str());
            if let Some(unit) = self.split.get(&root) { return Some(unit); }
        }
        if top == ".fingerprint" || top == "build" { return self.legacy_names.get(name).copied(); }
        if top == "deps" || top == "examples" {
            for (i, _) in name.match_indices('-') {
                let tail = &name[i + 1..];
                if let Some(hash) = tail.get(..16) {
                    let rest = &tail[16..];
                    if (rest.is_empty() || rest.starts_with('.')) && let Some(unit) = self.legacy_hashes.get(hash) { return Some(unit); }
                }
            }
        }
        None
    }
}

fn files(path: &Path, result: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in entries(path)? {
        let ty = entry.file_type()?;
        if ty.is_dir() { files(&entry.path(), result)?; }
        else if ty.is_file() { result.push(entry.path()); }
    }
    Ok(())
}

fn stale_objects(profile: &Path, all: &[PathBuf], units: &[Unit]) -> BTreeSet<PathBuf> {
    let mut groups: BTreeMap<PathBuf, Vec<(PathBuf, String, SystemTime)>> = BTreeMap::new();
    let index = UnitIndex::new(units);
    for path in all {
        let Some(unit) = index.unit_for(profile, path) else { continue };
        if unit.invoked.is_none() { continue; }
        let parent = path.parent();
        let output_dir = if unit.split { parent == Some(unit.root.join("out").as_path()) }
            else { parent == Some(profile.join("deps").as_path()) || parent == Some(profile.join("examples").as_path()) };
        if !output_dir { continue; }
        let Some((_, invocation)) = path.file_name().and_then(|n| n.to_str()).and_then(object_name) else { continue };
        let Ok(modified) = fs::metadata(path).and_then(|m| m.modified()) else { continue };
        groups.entry(unit.root.clone()).or_default().push((path.clone(), invocation.to_string(), modified));
    }
    let mut stale = BTreeSet::new();
    for unit in units {
        let (Some(invoked), Some(objects)) = (unit.invoked, groups.get(&unit.root)) else { continue };
        let current: BTreeSet<_> = objects.iter().filter(|(_, _, modified)| *modified >= invoked).map(|(_, name, _)| name.as_str()).collect();
        if !current.is_empty() {
            stale.extend(objects.iter().filter(|(_, name, _)| !current.contains(name.as_str())).map(|(path, _, _)| path.clone()));
        }
    }
    stale
}

fn category(profile: &Path, path: &Path, stale: &BTreeSet<PathBuf>, unit: Option<&Unit>) -> &'static str {
    let rel = path.strip_prefix(profile).unwrap_or(path);
    if rel.starts_with("incremental") { return "incremental"; }
    if rel.starts_with("incremental.kache-auto") { return "incremental.kache-auto"; }
    if stale.contains(path) { return "stale_codegen_objects"; }
    if let Some(unit) = unit {
        let build_output = if unit.split { unit.root.join("out") }
            else { profile.join("build").join(unit.root.file_name().unwrap_or_default()).join("out") };
        if unit.kind == "run-build-script" && path.starts_with(build_output) { return "build_script_out"; }
        let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
        if ext == "rlib" { return "rlib"; }
        if ext == "rmeta" { return "rmeta"; }
        let output_file = if unit.split { path.parent() == Some(unit.root.join("out").as_path()) }
            else { path.parent() == Some(profile.join("deps").as_path()) || path.parent() == Some(profile.join("examples").as_path()) || path.parent() == Some(profile.join("build").join(unit.root.file_name().unwrap_or_default()).as_path()) };
        if output_file && (unit.kind == "bin" || unit.kind == "build-script" || unit.kind == "test" || unit.kind == "example" || unit.kind == "bench") && (ext.is_empty() || ext == "exe") { return "executables"; }
        if rel.starts_with("deps") || (unit.split && path.starts_with(unit.root.join("out"))) { return "deps"; }
    }
    "other"
}

fn add(bytes: &mut Bytes, sizing: &kache_fs::FileSizing, category: &str, unit_kind: Option<&str>) {
    bytes.allocated += sizing.allocated;
    let (shared, private, unknown) = if sizing.nlink > 1 { (sizing.allocated, 0, 0) }
        else if let (Some(shared), Some(private)) = (sizing.shared(), sizing.unique) { (shared, private.min(sizing.allocated), 0) }
        else { (0, 0, sizing.allocated) };
    bytes.shared += shared;
    bytes.private += private;
    bytes.unknown += unknown;
    *bytes.private_by_category.entry(category.to_string()).or_default() += private;
    if let Some(kind) = unit_kind {
        *bytes.unit_kind_bytes.entry(kind.to_string()).or_default() += sizing.allocated;
        *bytes.unit_kind_shared_bytes.entry(kind.to_string()).or_default() += shared;
        *bytes.unit_kind_unknown_bytes.entry(kind.to_string()).or_default() += unknown;
    }
}

fn merge(to: &mut Bytes, from: &Bytes) {
    to.allocated += from.allocated; to.shared += from.shared; to.private += from.private; to.unknown += from.unknown;
    for (category, value) in &from.private_by_category { *to.private_by_category.entry(category.clone()).or_default() += value; }
    for (kind, value) in &from.unit_kind_bytes { *to.unit_kind_bytes.entry(kind.clone()).or_default() += value; }
    for (kind, value) in &from.unit_kind_shared_bytes { *to.unit_kind_shared_bytes.entry(kind.clone()).or_default() += value; }
    for (kind, value) in &from.unit_kind_unknown_bytes { *to.unit_kind_unknown_bytes.entry(kind.clone()).or_default() += value; }
}

pub(crate) fn scan(target_dir: &Path) -> io::Result<TargetReport> {
    let metadata = fs::metadata(target_dir)?;
    if !metadata.is_dir() { return Err(io::Error::new(io::ErrorKind::InvalidInput, "target directory is not a directory")); }
    let profile_paths = profiles(target_dir)?;
    let mut all = Vec::new(); files(target_dir, &mut all)?;
    let mut reports = Vec::new();
    let mut total = Bytes::default();
    for profile in &profile_paths {
        let units = units(profile)?;
        let selected: Vec<_> = all.iter().filter(|path| path.starts_with(profile)).cloned().collect();
        let stale = stale_objects(profile, &selected, &units);
        let mut bytes = Bytes::default();
        let index = UnitIndex::new(&units);
        for path in selected {
            let unit = index.unit_for(profile, &path);
            add(&mut bytes, &kache_fs::measure_file(&path)?, category(profile, &path, &stale, unit), unit.map(|u| u.kind.as_str()));
        }
        let mut layouts = Vec::new();
        if units.iter().any(|u| !u.split) || profile.join(".fingerprint").is_dir() { layouts.push("legacy".to_string()); }
        if units.iter().any(|u| u.split) { layouts.push("per_unit".to_string()); }
        merge(&mut total, &bytes);
        reports.push(ProfileReport { path: profile.strip_prefix(target_dir).unwrap_or(profile).to_string_lossy().into_owned(), layouts, units: units.len(), bytes });
    }
    let mut other = Bytes::default();
    for path in all.iter().filter(|path| !profile_paths.iter().any(|profile| path.starts_with(profile))) {
        add(&mut other, &kache_fs::measure_file(path)?, "other", None);
    }
    merge(&mut total, &other);
    Ok(TargetReport { target_dir: target_dir.to_string_lossy().into_owned(), measurement: if cfg!(target_os = "linux") { "linux_fiemap_with_fallback" } else if cfg!(target_os = "macos") { "macos_getattrlist_with_fallback" } else { "fallback" }, profiles: reports, other, total })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn touch(path: &Path, time: SystemTime) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = fs::File::create(path).unwrap();
        file.set_modified(time).unwrap();
    }

    #[test]
    fn detects_both_layouts_and_cross_target_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let now = SystemTime::now();
        touch(&root.join("debug/.cargo-lock"), now);
        touch(&root.join("debug/.fingerprint/alpha-0123456789abcdef/lib-alpha"), now);
        touch(&root.join("debug/build/beta/fedcba9876543210/fingerprint/bin-beta"), now);
        touch(&root.join("aarch64-unknown-linux-musl/release/.cargo-build-lock"), now);
        touch(&root.join("aarch64-unknown-linux-musl/release/build/gamma/1234567890abcdef/fingerprint/lib-gamma"), now);
        let report = scan(root).unwrap();
        assert_eq!(report.profiles.len(), 2);
        assert_eq!(report.profiles[0].path, "aarch64-unknown-linux-musl/release");
        assert_eq!(report.profiles[0].layouts, ["per_unit"]);
        assert_eq!(report.profiles[1].layouts, ["legacy", "per_unit"]);
        assert_eq!(report.profiles[1].units, 2);
    }

    #[test]
    fn measurement_keeps_shared_private_and_unknown_separate() {
        let mut sizing = kache_fs::FileSizing {
            logical: 8192, allocated: 8192, unique: Some(2048),
            sharing: kache_fs::Sharing::Partial,
            inode: kache_fs::InodeId { dev: 1, ino: 1 }, nlink: 1,
            clone_id: None, clone_refcount: None,
        };
        let mut bytes = Bytes::default();
        add(&mut bytes, &sizing, "rlib", Some("lib"));
        assert_eq!((bytes.allocated, bytes.shared, bytes.private, bytes.unknown), (8192, 6144, 2048, 0));
        assert_eq!(bytes.private_by_category["rlib"], 2048);
        sizing.unique = None;
        sizing.sharing = kache_fs::Sharing::Unknown;
        add(&mut bytes, &sizing, "rlib", Some("lib"));
        assert_eq!((bytes.shared, bytes.private, bytes.unknown), (6144, 2048, 8192));
        sizing.nlink = 2;
        add(&mut bytes, &sizing, "rlib", Some("lib"));
        assert_eq!((bytes.shared, bytes.private, bytes.unknown), (14336, 2048, 8192));
    }

    #[test]
    fn categorizes_build_outputs_and_fingerprints() {
        let profile = Path::new("/target/debug");
        let root = profile.join("build/app/0123456789abcdef");
        let mut unit = Unit { hash: "0123456789abcdef".to_string(), kind: "bin".to_string(), root: root.clone(), invoked: None, split: true };
        let stale = BTreeSet::new();
        assert_eq!(category(profile, &root.join("fingerprint/bin-app"), &stale, Some(&unit)), "other");
        assert_eq!(category(profile, &root.join("out/app"), &stale, Some(&unit)), "executables");
        unit.kind = "run-build-script".to_string();
        assert_eq!(category(profile, &root.join("out/generated.rlib"), &stale, Some(&unit)), "build_script_out");
    }

    #[test]
    fn stale_objects_require_a_current_invocation() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        let now = SystemTime::now();
        let stamp = now - Duration::from_secs(10);
        touch(&profile.join(".fingerprint/a-0123456789abcdef/invoked.timestamp"), stamp);
        let old = profile.join("deps/a-0123456789abcdef.abc.old.rcgu.o");
        let retained = profile.join("deps/a-0123456789abcdef.def.new.rcgu.o");
        let current = profile.join("deps/a-0123456789abcdef.abc.new.rcgu.o");
        let nested = profile.join("deps/nested/a-0123456789abcdef.abc.old.rcgu.o");
        touch(&old, now - Duration::from_secs(20));
        touch(&retained, now - Duration::from_secs(20));
        let units = units(profile).unwrap();
        touch(&nested, now - Duration::from_secs(20));
        let mut paths = vec![old.clone(), retained.clone(), nested];
        assert!(stale_objects(profile, &paths, &units).is_empty());
        touch(&current, now);
        paths.push(current.clone());
        assert_eq!(stale_objects(profile, &paths, &units), BTreeSet::from([old]));
        assert_eq!(object_name("a.abc-cgu.0.rcgu.o"), None);
    }
}
