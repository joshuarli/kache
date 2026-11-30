//! Object files of earlier rustc invocations inside units that stay, adapted from cargo-gc,
//! MIT.
//!
//! With incremental compilation and `split-debuginfo=unpacked`, rustc names each codegen
//! unit's object `<crate>[-<hash>].<cgu>.<invocation>.rcgu.{o,dwo}` and never deletes an
//! earlier invocation's. Cargo touches `invoked.timestamp` before it runs rustc, and reused
//! codegen units are hard links that keep their old modification time.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::target_gc::layout;
use crate::target_gc::layout::{Layout, UnitHash, UnitId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ObjectName {
    pub unit_hash: Option<UnitHash>,
    pub invocation: String,
}

impl ObjectName {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        let stem = name.strip_suffix(".rcgu.o").or_else(|| name.strip_suffix(".rcgu.dwo"))?;
        let mut parts = stem.rsplitn(3, '.');
        let invocation = parts.next()?;
        let cgu = parts.next()?;
        let prefix = parts.next()?;
        let base36 = |part: &str| !part.is_empty() && part.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'z'));
        if prefix.is_empty() || !base36(cgu) || !base36(invocation) {
            return None;
        }
        let unit_hash = prefix.rsplit_once('-').and_then(|(_, hash)| UnitHash::parse(hash));
        Some(Self { unit_hash, invocation: invocation.to_owned() })
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Object {
    pub path: PathBuf,
    pub invocation: String,
    pub modified: SystemTime,
}

#[derive(Debug, Clone)]
pub(crate) struct UnitObjects {
    pub unit: UnitId,
    pub invoked: SystemTime,
    pub objects: Vec<Object>,
}

pub(crate) fn superseded(unit: &UnitObjects) -> Vec<&Object> {
    let current: BTreeSet<&str> = unit.objects.iter().filter(|object| object.modified >= unit.invoked).map(|object| object.invocation.as_str()).collect();
    if current.is_empty() {
        return Vec::new();
    }
    unit.objects.iter().filter(|object| !current.contains(object.invocation.as_str())).collect()
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Scope<'a> {
    All,
    Only(&'a BTreeSet<UnitId>),
}

pub(crate) fn scan(profile: &Path, scope: Scope) -> io::Result<Vec<UnitObjects>> {
    let mut units = scan_per_unit(profile, scope)?;
    units.extend(scan_legacy(profile, scope)?);
    Ok(units)
}

fn scan_per_unit(profile: &Path, scope: Scope) -> io::Result<Vec<UnitObjects>> {
    let mut unit_dirs = Vec::new();
    match scope {
        Scope::Only(units) => {
            for unit in units.iter().filter(|unit| unit.layout == Layout::PerUnit) {
                unit_dirs.push((unit.clone(), profile.join("build").join(&unit.package).join(unit.hash.as_str())));
            }
        }
        Scope::All => {
            for package_dir in layout::subdirectories(&profile.join("build"))? {
                let Some(package) = package_dir.file_name().and_then(|name| name.to_str()) else { continue };
                for unit_dir in layout::subdirectories(&package_dir)? {
                    let Some(hash) = unit_dir.file_name().and_then(|name| name.to_str()).and_then(UnitHash::parse) else { continue };
                    unit_dirs.push((UnitId { layout: Layout::PerUnit, package: package.to_owned(), hash }, unit_dir));
                }
            }
        }
    }
    let found = layout::parallel_map(&unit_dirs, |(unit, dir)| -> io::Result<Option<UnitObjects>> {
        let Some(invoked) = modified(&dir.join("fingerprint").join("invoked.timestamp")) else { return Ok(None) };
        let mut by_name: Vec<(PathBuf, ObjectName)> = Vec::new();
        for entry in layout::entries(&dir.join("out"))? {
            if let Some(name) = entry.file_name().to_str().and_then(ObjectName::parse) {
                by_name.push((entry.path(), name));
            }
        }
        Ok(with_several_invocations(unit.clone(), invoked, by_name))
    });
    found.into_iter().filter_map(Result::transpose).collect()
}

fn scan_legacy(profile: &Path, scope: Scope) -> io::Result<Vec<UnitObjects>> {
    let wanted: Option<BTreeSet<&UnitHash>> = match scope {
        Scope::All => None,
        Scope::Only(units) => Some(units.iter().filter(|unit| unit.layout == Layout::Legacy).map(|unit| &unit.hash).collect()),
    };
    if wanted.as_ref().is_some_and(BTreeSet::is_empty) {
        return Ok(Vec::new());
    }
    let mut files: BTreeMap<UnitHash, Vec<(PathBuf, ObjectName)>> = BTreeMap::new();
    for dir in ["deps", "examples"] {
        for entry in layout::entries(&profile.join(dir))? {
            let Some(name) = entry.file_name().to_str().and_then(ObjectName::parse) else { continue };
            let Some(hash) = name.unit_hash.clone() else { continue };
            if wanted.as_ref().is_some_and(|wanted| !wanted.contains(&hash)) {
                continue;
            }
            files.entry(hash).or_default().push((entry.path(), name));
        }
    }
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let mut units = Vec::new();
    for fingerprint_dir in layout::subdirectories(&profile.join(".fingerprint"))? {
        let Some((package, hash)) = fingerprint_dir.file_name().and_then(|name| name.to_str()).and_then(layout::split_package_hash) else { continue };
        let Some(objects) = files.remove(&hash) else { continue };
        let Some(invoked) = modified(&fingerprint_dir.join("invoked.timestamp")) else { continue };
        units.extend(with_several_invocations(UnitId { layout: Layout::Legacy, package: package.to_owned(), hash }, invoked, objects));
    }
    Ok(units)
}

fn with_several_invocations(unit: UnitId, invoked: SystemTime, files: Vec<(PathBuf, ObjectName)>) -> Option<UnitObjects> {
    let invocations: BTreeSet<&str> = files.iter().map(|(_, name)| name.invocation.as_str()).collect();
    if invocations.len() < 2 {
        return None;
    }
    let objects = files.into_iter().filter_map(|(path, name)| Some(Object { modified: modified(&path)?, path, invocation: name.invocation })).collect();
    Some(UnitObjects { unit, invoked, objects })
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::symlink_metadata(path).and_then(|metadata| metadata.modified()).ok()
}

pub(crate) fn freed_bytes(paths: &[&Path]) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let mut files: BTreeMap<(u64, u64), (u64, u64, u64)> = BTreeMap::new();
    for path in paths {
        let Ok(metadata) = fs::symlink_metadata(path) else { continue };
        let file = files.entry((metadata.dev(), metadata.ino())).or_insert((0, metadata.nlink(), metadata.blocks() * 512));
        file.0 += 1;
    }
    files.values().filter(|(names, links, _)| names >= links).map(|(_, _, bytes)| bytes).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::target_gc::test_rng::Rng;
    use std::time::Duration;

    #[test]
    fn object_names_carry_their_invocation_and_any_unit_hash() {
        let lib = ObjectName::parse("nu_command-236e628bd69f3822.f5a03cjf8of4uuw2mz8boluj4.03db8t1.rcgu.o").unwrap();
        assert_eq!(lib.invocation, "03db8t1");
        assert_eq!(lib.unit_hash, UnitHash::parse("236e628bd69f3822"));
        let bin = ObjectName::parse("demo.0jfvr1f9ontzjhb2u3m8veljg.048q04o.rcgu.o").unwrap();
        assert_eq!((bin.invocation.as_str(), bin.unit_hash), ("048q04o", None));
        assert!(ObjectName::parse("demo-0123456789abcdef.cgu.0abc.rcgu.dwo").is_some());
        for other in ["demo-0123456789abcdef.0jfvr1f9ontzjhb2u3m8veljg.rcgu.o", "libdemo-0123456789abcdef.rlib", "demo-0123456789abcdef", ".cgu.0abc.rcgu.o", "demo.CGU.0abc.rcgu.o", "demo.cgu.0abc.rcgu.o.tmp"] {
            assert_eq!(ObjectName::parse(other), None, "{other}");
        }
    }

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    fn unit(invoked: u64, objects: &[(&str, u64)]) -> UnitObjects {
        UnitObjects {
            unit: UnitId { layout: Layout::PerUnit, package: "p".into(), hash: UnitHash::parse("0123456789abcdef").unwrap() },
            invoked: at(invoked),
            objects: objects.iter().enumerate().map(|(i, (invocation, modified))| Object { path: PathBuf::from(format!("{i}-{invocation}.o")), invocation: (*invocation).into(), modified: at(*modified) }).collect(),
        }
    }

    fn invocations(objects: &[&Object]) -> BTreeSet<String> {
        objects.iter().map(|object| object.invocation.clone()).collect()
    }

    #[test]
    fn earlier_invocations_are_superseded_even_by_a_set_of_mostly_reused_objects() {
        let unit = unit(100, &[("a", 10), ("a", 11), ("a", 12), ("b", 10), ("b", 11), ("b", 101)]);
        assert_eq!(invocations(&superseded(&unit)), BTreeSet::from(["a".to_owned()]));
        assert_eq!(superseded(&unit).len(), 3);
    }

    #[test]
    fn nothing_is_superseded_when_the_last_invocation_cannot_be_told_apart() {
        assert!(superseded(&unit(100, &[("a", 10), ("b", 10)])).is_empty());
        assert!(superseded(&unit(100, &[])).is_empty());
    }

    #[test]
    fn the_current_set_is_never_superseded() {
        let mut rng = Rng::new(0x5eed_0004);
        let names = ["a", "b", "c", "d"];
        for _ in 0..2000 {
            let objects: Vec<(&str, u64)> = (0..rng.below(12)).map(|_| (names[rng.below(4) as usize], rng.below(20))).collect();
            let unit = unit(rng.below(20), &objects);
            let removed = invocations(&superseded(&unit));
            for object in &unit.objects {
                let current = unit.objects.iter().any(|other| other.invocation == object.invocation && other.modified >= unit.invoked);
                assert!(!(current && removed.contains(&object.invocation)), "{unit:?}");
            }
            assert_eq!(unit.objects.iter().filter(|object| removed.contains(&object.invocation)).count(), superseded(&unit).len());
            assert!(removed.is_empty() || unit.objects.iter().any(|object| object.modified >= unit.invoked));
        }
    }

    #[test]
    fn scanning_reads_both_layouts_and_needs_an_invocation_time() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        let touch = |path: PathBuf, time: SystemTime| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::File::create(&path).unwrap().set_modified(time).unwrap();
        };
        let hash = "0123456789abcdef";
        let unit_dir = profile.join("build/app").join(hash);
        touch(unit_dir.join("fingerprint/invoked.timestamp"), at(100));
        touch(unit_dir.join("out/app-0123456789abcdef.cgu.old.rcgu.o"), at(50));
        touch(unit_dir.join("out/app-0123456789abcdef.cgu.new.rcgu.o"), at(150));
        touch(profile.join(".fingerprint/lib-fedcba9876543210/invoked.timestamp"), at(100));
        touch(profile.join("deps/lib-fedcba9876543210.cgu.old.rcgu.o"), at(50));
        touch(profile.join("deps/lib-fedcba9876543210.cgu.new.rcgu.o"), at(150));
        touch(profile.join("build/untimed/1111111111111111/out/x.cgu.old.rcgu.o"), at(50));
        touch(profile.join("build/untimed/1111111111111111/out/x.cgu.new.rcgu.o"), at(150));
        let mut found: Vec<(String, usize)> = scan(profile, Scope::All).unwrap().iter().map(|unit| (unit.unit.to_string(), superseded(unit).len())).collect();
        found.sort();
        assert_eq!(found, [("app-0123456789abcdef".to_owned(), 1), ("lib-fedcba9876543210".to_owned(), 1)]);
        let only = BTreeSet::from([UnitId { layout: Layout::PerUnit, package: "app".into(), hash: UnitHash::parse(hash).unwrap() }]);
        assert_eq!(scan(profile, Scope::Only(&only)).unwrap().len(), 1);
    }

    #[test]
    fn hard_linked_objects_free_bytes_only_when_every_name_goes() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let one = dir.path().join("one.o");
        fs::write(&one, vec![1u8; 64 * 1024]).unwrap();
        let linked = dir.path().join("linked.o");
        fs::hard_link(&one, &linked).unwrap();
        let alone = dir.path().join("alone.o");
        fs::write(&alone, vec![2u8; 64 * 1024]).unwrap();
        let size = |path: &Path| fs::metadata(path).unwrap().blocks() * 512;
        assert_eq!(freed_bytes(&[&one]), 0);
        assert_eq!(freed_bytes(&[&one, &linked]), size(&one));
        assert_eq!(freed_bytes(&[&one, &alone]), size(&alone));
    }
}
