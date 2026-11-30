//! Units and incremental caches in a Cargo profile directory, adapted from cargo-gc, MIT.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct UnitHash(String);

impl UnitHash {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let is_hash = text.len() == 16 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        is_hash.then(|| Self(text.to_owned()))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Layout {
    PerUnit,
    Legacy,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct UnitId {
    pub layout: Layout,
    pub package: String,
    pub hash: UnitHash,
}

impl fmt::Display for UnitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.package, self.hash.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum ArtifactId {
    Unit(UnitId),
    Incremental(String),
    KacheAuto(String),
}

impl ArtifactId {
    pub(crate) fn starts_generation(&self) -> bool {
        matches!(self, ArtifactId::Unit(_))
    }

    pub(crate) fn key(&self) -> String {
        match self {
            ArtifactId::Unit(UnitId { layout: Layout::PerUnit, package, hash }) => format!("build/{package}/{}", hash.as_str()),
            ArtifactId::Unit(unit) => format!(".fingerprint/{unit}"),
            ArtifactId::Incremental(name) => format!("incremental/{name}"),
            ArtifactId::KacheAuto(name) => format!("{}/{name}", crate::incremental_policy::AUTO_ROOT),
        }
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        let parts: Vec<&str> = key.split('/').collect();
        if !Path::new(key).components().all(|c| matches!(c, Component::Normal(_))) || parts.iter().any(|part| part.is_empty()) {
            return None;
        }
        match parts.as_slice() {
            ["build", package, hash] => Some(ArtifactId::Unit(UnitId { layout: Layout::PerUnit, package: (*package).to_owned(), hash: UnitHash::parse(hash)? })),
            [".fingerprint", name] => {
                let (package, hash) = split_package_hash(name)?;
                Some(ArtifactId::Unit(UnitId { layout: Layout::Legacy, package: package.to_owned(), hash }))
            }
            ["incremental", name] => Some(ArtifactId::Incremental((*name).to_owned())),
            [root, version, unit] if *root == crate::incremental_policy::AUTO_ROOT => {
                let name = format!("{version}/{unit}");
                crate::incremental_policy::is_managed_name(&name).then_some(ArtifactId::KacheAuto(name))
            }
            _ => None,
        }
    }
}

impl fmt::Display for ArtifactId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArtifactId::Unit(unit) => write!(f, "{unit}"),
            ArtifactId::Incremental(name) => write!(f, "incremental/{name}"),
            ArtifactId::KacheAuto(_) => write!(f, "{}", self.key()),
        }
    }
}

pub(crate) fn unit_of_fingerprint(path: &Path) -> Option<(PathBuf, UnitId)> {
    let unit_dir = path.parent()?;
    if unit_dir.file_name()? == "fingerprint" {
        let hash_dir = unit_dir.parent()?;
        let package_dir = hash_dir.parent()?;
        let build_dir = package_dir.parent()?;
        if build_dir.file_name()? != "build" {
            return None;
        }
        let hash = UnitHash::parse(hash_dir.file_name()?.to_str()?)?;
        let package = package_dir.file_name()?.to_str()?.to_owned();
        let profile = build_dir.parent()?.to_path_buf();
        return Some((profile, UnitId { layout: Layout::PerUnit, package, hash }));
    }
    let fingerprints = unit_dir.parent()?;
    if fingerprints.file_name()? != ".fingerprint" {
        return None;
    }
    let (package, hash) = split_package_hash(unit_dir.file_name()?.to_str()?)?;
    let profile = fingerprints.parent()?.to_path_buf();
    Some((profile, UnitId { layout: Layout::Legacy, package: package.to_owned(), hash }))
}

pub(crate) fn split_package_hash(name: &str) -> Option<(&str, UnitHash)> {
    let (package, hash) = name.rsplit_once('-')?;
    if package.is_empty() {
        return None;
    }
    Some((package, UnitHash::parse(hash)?))
}

pub(crate) fn fingerprint_dir(profile: &Path, unit: &UnitId) -> PathBuf {
    match unit.layout {
        Layout::PerUnit => profile.join("build").join(&unit.package).join(unit.hash.as_str()).join("fingerprint"),
        Layout::Legacy => profile.join(".fingerprint").join(unit.to_string()),
    }
}

#[derive(Debug, Clone)]
pub(crate) struct DiskArtifact {
    pub id: ArtifactId,
    pub paths: Vec<PathBuf>,
    pub modified: Option<SystemTime>,
}

pub(crate) fn scan(profile: &Path) -> io::Result<Vec<DiskArtifact>> {
    let mut artifacts = scan_per_unit(profile)?;
    artifacts.extend(scan_legacy(profile)?);
    artifacts.extend(scan_incremental(profile)?);
    Ok(artifacts)
}

fn scan_per_unit(profile: &Path) -> io::Result<Vec<DiskArtifact>> {
    let package_dirs = subdirectories(&profile.join("build"))?;
    let mut units = Vec::new();
    for package in parallel_map(&package_dirs, |dir| scan_package(dir)) {
        units.extend(package?);
    }
    Ok(units)
}

fn scan_package(package_dir: &Path) -> io::Result<Vec<DiskArtifact>> {
    let Some(package) = package_dir.file_name().and_then(OsStr::to_str) else { return Ok(Vec::new()) };
    let mut units = Vec::new();
    for hash_dir in subdirectories(package_dir)? {
        let Some(hash) = hash_dir.file_name().and_then(OsStr::to_str).and_then(UnitHash::parse) else { continue };
        let modified = last_written(&hash_dir.join("fingerprint"));
        let id = ArtifactId::Unit(UnitId { layout: Layout::PerUnit, package: package.to_owned(), hash });
        units.push(DiskArtifact { id, paths: vec![hash_dir], modified });
    }
    Ok(units)
}

fn scan_legacy(profile: &Path) -> io::Result<Vec<DiskArtifact>> {
    let fingerprint_dirs = subdirectories(&profile.join(".fingerprint"))?;
    if fingerprint_dirs.is_empty() {
        return Ok(Vec::new());
    }
    let mut files_by_hash = files_by_unit_hash(&profile.join("deps"))?;
    for (hash, files) in files_by_unit_hash(&profile.join("examples"))? {
        files_by_hash.entry(hash).or_default().extend(files);
    }
    let modified = parallel_map(&fingerprint_dirs, |dir| last_written(dir));
    let mut units = Vec::new();
    for (fingerprint_dir, modified) in fingerprint_dirs.into_iter().zip(modified) {
        let Some(name) = fingerprint_dir.file_name().and_then(OsStr::to_str).map(str::to_owned) else { continue };
        let Some((package, hash)) = split_package_hash(&name) else { continue };
        let mut paths = vec![fingerprint_dir];
        let build_dir = profile.join("build").join(&name);
        if fs::symlink_metadata(&build_dir).is_ok_and(|metadata| metadata.is_dir()) {
            paths.push(build_dir);
        }
        paths.extend(files_by_hash.remove(&hash).unwrap_or_default());
        let id = ArtifactId::Unit(UnitId { layout: Layout::Legacy, package: package.to_owned(), hash });
        units.push(DiskArtifact { id, paths, modified });
    }
    Ok(units)
}

fn files_by_unit_hash(dir: &Path) -> io::Result<BTreeMap<UnitHash, Vec<PathBuf>>> {
    let mut by_hash: BTreeMap<UnitHash, Vec<PathBuf>> = BTreeMap::new();
    for entry in entries(dir)? {
        let path = entry.path();
        if let Some(hash) = path.file_name().and_then(OsStr::to_str).and_then(unit_hash_in_file_name) {
            by_hash.entry(hash).or_default().push(path);
        }
    }
    Ok(by_hash)
}

fn unit_hash_in_file_name(name: &str) -> Option<UnitHash> {
    name.match_indices('-').find_map(|(dash, _)| {
        let candidate = name.get(dash + 1..dash + 17)?;
        let rest = &name[dash + 17..];
        (rest.is_empty() || rest.starts_with('.')).then(|| UnitHash::parse(candidate)).flatten()
    })
}

fn scan_incremental(profile: &Path) -> io::Result<Vec<DiskArtifact>> {
    let dirs = subdirectories(&profile.join("incremental"))?;
    let modified = parallel_map(&dirs, |dir| fs::metadata(dir).and_then(|m| m.modified()).ok());
    let mut caches = Vec::new();
    for (dir, modified) in dirs.into_iter().zip(modified) {
        let Some(name) = dir.file_name().and_then(OsStr::to_str).map(str::to_owned) else { continue };
        if crate::target_gc::outdated::cache_crate(&name).is_none() {
            continue;
        }
        caches.push(DiskArtifact { id: ArtifactId::Incremental(name), paths: vec![dir], modified });
    }
    Ok(caches)
}

pub(crate) fn is_profile_dir(dir: &Path) -> bool {
    let locked = [".cargo-lock", ".cargo-build-lock"].iter().any(|lock| dir.join(lock).is_file());
    locked && (dir.join("build").is_dir() || dir.join(".fingerprint").is_dir())
}

pub(crate) fn profile_dirs(build_dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut profiles = Vec::new();
    for child in subdirectories(build_dir)? {
        if is_profile_dir(&child) {
            profiles.push(child);
            continue;
        }
        for grandchild in subdirectories(&child)? {
            if is_profile_dir(&grandchild) {
                profiles.push(grandchild);
            }
        }
    }
    profiles.sort();
    Ok(profiles)
}

pub(crate) fn parallel_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    const MAX_THREADS: usize = 8;
    const ITEMS_PER_THREAD: usize = 128;
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(MAX_THREADS).min(items.len() / ITEMS_PER_THREAD).max(1);
    if threads == 1 {
        return items.iter().map(f).collect();
    }
    let chunk_len = items.len().div_ceil(threads).max(1);
    let f = &f;
    std::thread::scope(|scope| {
        let chunks: Vec<_> = items.chunks(chunk_len).map(|chunk| scope.spawn(move || chunk.iter().map(f).collect::<Vec<R>>())).collect();
        chunks.into_iter().flat_map(|chunk| chunk.join().expect("a scanning thread panicked")).collect()
    })
}

pub(crate) fn entries(dir: &Path) -> io::Result<Vec<fs::DirEntry>> {
    match fs::read_dir(dir) {
        Ok(read) => read.collect(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err),
    }
}

pub(crate) fn subdirectories(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    for entry in entries(dir)? {
        if entry.file_type()?.is_dir() {
            dirs.push(entry.path());
        }
    }
    dirs.sort();
    Ok(dirs)
}

fn last_written(fingerprint_dir: &Path) -> Option<SystemTime> {
    match fs::metadata(fingerprint_dir.join("invoked.timestamp")) {
        Ok(metadata) => metadata.modified().ok(),
        Err(_) => newest_modification(fingerprint_dir),
    }
}

fn newest_modification(dir: &Path) -> Option<SystemTime> {
    let own = fs::metadata(dir).and_then(|m| m.modified()).ok()?;
    let entries = fs::read_dir(dir).ok()?;
    let newest_entry = entries.flatten().filter_map(|entry| entry.metadata().ok()?.modified().ok()).max();
    Some(newest_entry.map_or(own, |entry| entry.max(own)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH_A: &str = "79e076832f50e6da";
    const HASH_B: &str = "855cbe78cdaa3efc";

    fn hash(text: &str) -> UnitHash {
        UnitHash::parse(text).unwrap()
    }

    fn touch(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"").unwrap();
    }

    #[test]
    fn unit_hashes_are_exactly_16_lowercase_hex_digits() {
        assert!(UnitHash::parse(HASH_A).is_some());
        assert!(UnitHash::parse("79E076832F50E6DA").is_none());
        assert!(UnitHash::parse("79e076832f50e6d").is_none());
        assert!(UnitHash::parse("79e076832f50e6dag").is_none());
    }

    #[test]
    fn fingerprints_map_to_units_in_both_layouts() {
        let per_unit = Path::new("/t/debug/build/cr-probe/79e076832f50e6da/fingerprint/bin-cr-probe");
        assert_eq!(unit_of_fingerprint(per_unit), Some((PathBuf::from("/t/debug"), UnitId { layout: Layout::PerUnit, package: "cr-probe".into(), hash: hash(HASH_A) })));
        let legacy = Path::new("/t/x86_64-unknown-linux-gnu/release/.fingerprint/cr-probe-79e076832f50e6da/lib-x");
        assert_eq!(unit_of_fingerprint(legacy), Some((PathBuf::from("/t/x86_64-unknown-linux-gnu/release"), UnitId { layout: Layout::Legacy, package: "cr-probe".into(), hash: hash(HASH_A) })));
        for other in ["/t/debug/build/cr-probe/not-a-hash/fingerprint/bin-cr-probe", "/t/debug/other/cr-probe/79e076832f50e6da/fingerprint/bin-cr-probe", "/t/debug/.fingerprint/79e076832f50e6da/lib-x", "/t/debug/.fingerprint/-79e076832f50e6da/lib-x", "relative"] {
            assert_eq!(unit_of_fingerprint(Path::new(other)), None, "{other}");
        }
    }

    #[test]
    fn artifact_keys_round_trip_and_reject_other_paths() {
        let unit = |layout| ArtifactId::Unit(UnitId { layout, package: "app".into(), hash: hash(HASH_A) });
        for artifact in [unit(Layout::PerUnit), unit(Layout::Legacy), ArtifactId::Incremental("app-3te3wuv2wdylp".into())] {
            assert_eq!(ArtifactId::from_key(&artifact.key()), Some(artifact));
        }
        for bad in ["build/app/../../etc", "build/app/79E076832F50E6DA", "build/../79e076832f50e6da", "/build/app/79e076832f50e6da", ".fingerprint/app", "incremental/", "incremental/a/b", "deps/app-79e076832f50e6da", "build//79e076832f50e6da"] {
            assert_eq!(ArtifactId::from_key(bad), None, "{bad}");
        }
    }

    #[test]
    fn kache_auto_keys_round_trip_and_reject_other_paths() {
        let key = format!("incremental.kache-auto/v3/{}", "ab".repeat(32));
        let artifact = ArtifactId::from_key(&key).unwrap();
        assert_eq!(artifact, ArtifactId::KacheAuto(format!("v3/{}", "ab".repeat(32))));
        assert_eq!((artifact.key(), artifact.to_string()), (key.clone(), key));
        assert!(!artifact.starts_generation());
        for bad in [format!("incremental.kache-auto/v3/{}", "AB".repeat(32)), format!("incremental.kache-auto/x3/{}", "ab".repeat(32)), format!("incremental.kache-auto/{}", "ab".repeat(32)), format!("incremental.kache-auto/v3/{}/rustc", "ab".repeat(32)), format!("incremental.kache-auto/../{}", "ab".repeat(32)), format!("incremental/v3/{}", "ab".repeat(32))] {
            assert_ne!(ArtifactId::from_key(&bad).map(|artifact| matches!(artifact, ArtifactId::KacheAuto(_))), Some(true), "{bad}");
        }
    }

    #[test]
    fn legacy_file_names_carry_their_unit_hash() {
        let cases = [
            ("libserde-855cbe78cdaa3efc.rlib", Some(HASH_B)),
            ("serde-855cbe78cdaa3efc.serde.150fc7b4ff44cd44-cgu.0.rcgu.o", Some(HASH_B)),
            ("cr_probe-79e076832f50e6da", Some(HASH_A)),
            ("cr_probe-79e076832f50e6da.dSYM", Some(HASH_A)),
            ("tree-sitter-79e076832f50e6da.d", Some(HASH_A)),
            ("cr_probe", None),
            ("cr_probe-79e076832f50e6daa", None),
            ("cr_probe-79e076832f50e6da-x", None),
        ];
        for (name, expected) in cases {
            assert_eq!(unit_hash_in_file_name(name), expected.map(hash), "{name}");
        }
    }

    #[test]
    fn scanning_finds_each_unit_with_all_of_its_files() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        touch(&profile.join("build/app").join(HASH_A).join("fingerprint/bin-app"));
        touch(&profile.join("build/app").join(HASH_A).join("out/app"));
        touch(&profile.join(format!(".fingerprint/serde-{HASH_B}/lib-serde")));
        touch(&profile.join(format!("build/serde-{HASH_B}/out/generated.rs")));
        touch(&profile.join(format!("deps/libserde-{HASH_B}.rlib")));
        touch(&profile.join(format!("deps/serde-{HASH_B}.d")));
        touch(&profile.join(format!("deps/orphan-{HASH_A}.d")));
        touch(&profile.join("deps/unrelated.d"));
        touch(&profile.join("incremental/app-3te3wuv2wdylp/s-1.lock"));
        fs::create_dir_all(profile.join("incremental/nodash")).unwrap();
        let mut found: Vec<(String, usize)> = scan(profile).unwrap().into_iter().map(|a| (a.id.to_string(), a.paths.len())).collect();
        found.sort();
        assert_eq!(found, vec![(format!("app-{HASH_A}"), 1), ("incremental/app-3te3wuv2wdylp".into(), 1), (format!("serde-{HASH_B}"), 4)]);
    }

    #[test]
    fn profile_dirs_are_found_at_both_depths() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        touch(&root.join("debug/.cargo-lock"));
        fs::create_dir_all(root.join("debug/build")).unwrap();
        touch(&root.join("aarch64-apple-darwin/release/.cargo-build-lock"));
        fs::create_dir_all(root.join("aarch64-apple-darwin/release/.fingerprint")).unwrap();
        fs::create_dir_all(root.join("doc/build")).unwrap();
        fs::create_dir_all(root.join("tmp")).unwrap();
        assert_eq!(profile_dirs(root).unwrap(), vec![root.join("aarch64-apple-darwin/release"), root.join("debug")]);
    }
}
