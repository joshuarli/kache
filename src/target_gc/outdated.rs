//! Units the current lock files and toolchains can no longer use, and incremental caches no
//! remaining unit can, adapted from cargo-gc, MIT.

use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct PackageVersion {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct UnitFacts {
    pub package: Option<PackageVersion>,
    pub fingerprint: Option<u64>,
    pub rustc: Option<u64>,
    pub deps: Vec<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub(crate) struct Current {
    pub packages: Option<BTreeSet<PackageVersion>>,
    pub rustc: Option<BTreeSet<u64>>,
}

impl Current {
    fn rules_out(&self, facts: &UnitFacts) -> bool {
        let old_package = match (&self.packages, &facts.package) {
            (Some(current), Some(package)) => !current.contains(package),
            _ => false,
        };
        let old_rustc = match (&self.rustc, facts.rustc) {
            (Some(current), Some(rustc)) => !current.contains(&rustc),
            _ => false,
        };
        old_package || old_rustc
    }
}

pub(crate) fn outdated<K: Ord + Clone>(units: &BTreeMap<K, UnitFacts>, current: &Current, protected: &BTreeSet<K>) -> BTreeSet<K> {
    let mut by_fingerprint: BTreeMap<u64, Vec<&K>> = BTreeMap::new();
    for (key, facts) in units {
        if let Some(fingerprint) = facts.fingerprint {
            by_fingerprint.entry(fingerprint).or_default().push(key);
        }
    }
    let mut dependents: BTreeMap<&K, Vec<&K>> = BTreeMap::new();
    for (key, facts) in units {
        for dep in &facts.deps {
            for dep_key in by_fingerprint.get(dep).into_iter().flatten() {
                dependents.entry(*dep_key).or_default().push(key);
            }
        }
    }
    let mut found: BTreeSet<&K> = units.iter().filter(|(_, facts)| current.rules_out(facts)).map(|(key, _)| key).collect();
    let mut pending: Vec<&K> = found.iter().copied().collect();
    while let Some(key) = pending.pop() {
        for dependent in dependents.get(key).into_iter().flatten() {
            if found.insert(*dependent) {
                pending.push(*dependent);
            }
        }
    }
    found.into_iter().filter(|key| !protected.contains(*key)).cloned().collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Cache<K> {
    pub key: K,
    pub name: String,
    pub modified: Option<SystemTime>,
}

pub(crate) fn cache_crate(name: &str) -> Option<&str> {
    let (krate, id) = name.rsplit_once('-')?;
    (!krate.is_empty() && !id.is_empty()).then_some(krate)
}

pub(crate) fn extra_caches<K: Ord + Clone>(caches: &[Cache<K>], units_left: &BTreeMap<String, usize>, protected: &BTreeSet<K>) -> BTreeSet<K> {
    let mut by_crate: BTreeMap<&str, Vec<(SystemTime, &K)>> = BTreeMap::new();
    for cache in caches {
        if let (Some(krate), Some(modified)) = (cache_crate(&cache.name), cache.modified) {
            by_crate.entry(krate).or_default().push((modified, &cache.key));
        }
    }
    let mut extra = BTreeSet::new();
    for (krate, mut caches) in by_crate {
        let keep = units_left.get(krate).copied().unwrap_or(0);
        caches.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        for (_, key) in caches.into_iter().skip(keep) {
            if !protected.contains(key) {
                extra.insert(key.clone());
            }
        }
    }
    extra
}

pub(crate) fn crate_of_fingerprint_file(name: &str) -> Option<String> {
    let name = ["test-", "doc-", "run-"].iter().find_map(|flavor| name.strip_prefix(flavor)).unwrap_or(name);
    let target = ["lib-", "bin-", "integration-test-", "example-", "bench-", "build-script-"].iter().find_map(|kind| name.strip_prefix(kind))?;
    (!target.is_empty()).then(|| target.replace('-', "_"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::target_gc::test_rng::Rng;
    use std::time::Duration;

    fn package(name: &str, version: &str) -> PackageVersion {
        PackageVersion { name: name.into(), version: version.into() }
    }

    fn facts(package: Option<PackageVersion>, fingerprint: u64, rustc: u64, deps: &[u64]) -> UnitFacts {
        UnitFacts { package, fingerprint: Some(fingerprint), rustc: Some(rustc), deps: deps.to_vec() }
    }

    #[test]
    fn a_bump_outdates_the_old_version_and_everything_built_on_it() {
        let units = BTreeMap::from([
            ("itoa-old", facts(Some(package("itoa", "1.0.18")), 3, 7, &[])),
            ("lib-old", facts(Some(package("lib", "0.1.0")), 2, 7, &[3])),
            ("app-old", facts(Some(package("app", "0.1.0")), 1, 7, &[2])),
            ("test-old", facts(None, 40, 7, &[2, 30])),
            ("itoa-new", facts(Some(package("itoa", "1.0.19")), 13, 7, &[])),
            ("lib-new", facts(Some(package("lib", "0.1.0")), 12, 7, &[13])),
            ("app-new", facts(Some(package("app", "0.1.0")), 11, 7, &[12])),
            ("memchr", facts(Some(package("memchr", "2.7.0")), 30, 7, &[])),
        ]);
        let lock = BTreeSet::from([package("itoa", "1.0.19"), package("lib", "0.1.0"), package("app", "0.1.0"), package("memchr", "2.7.0")]);
        let current = Current { packages: Some(lock), rustc: Some(BTreeSet::from([7])) };
        assert_eq!(outdated(&units, &current, &BTreeSet::new()), BTreeSet::from(["itoa-old", "lib-old", "app-old", "test-old"]));
        assert_eq!(outdated(&units, &current, &BTreeSet::from(["lib-old"])), BTreeSet::from(["itoa-old", "app-old", "test-old"]));
    }

    #[test]
    fn another_toolchain_outdates_what_it_built() {
        let units = BTreeMap::from([("stable", facts(None, 1, 7, &[])), ("nightly", facts(None, 2, 8, &[]))]);
        let current = Current { packages: None, rustc: Some(BTreeSet::from([7])) };
        assert_eq!(outdated(&units, &current, &BTreeSet::new()), BTreeSet::from(["nightly"]));
        assert!(outdated(&units, &Current::default(), &BTreeSet::new()).is_empty());
    }

    #[test]
    fn fingerprint_files_name_the_crate() {
        for (file, krate) in [("lib-nu_command", "nu_command"), ("test-lib-app", "app"), ("bin-cargo-gc", "cargo_gc"), ("test-integration-test-cargo_gc", "cargo_gc"), ("build-script-build-script-build", "build_script_build"), ("run-build-script-build-script-build", "build_script_build"), ("doc-lib-serde", "serde"), ("example-demo", "demo"), ("bench-speed", "speed")] {
            assert_eq!(crate_of_fingerprint_file(file).as_deref(), Some(krate), "{file}");
        }
        for other in ["invoked.timestamp", "lib-", "dep-lib-app", "output-lib-app"] {
            assert_eq!(crate_of_fingerprint_file(other), None, "{other}");
        }
    }

    fn at(seconds: u64) -> Option<SystemTime> {
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
    }

    #[test]
    fn a_crate_keeps_as_many_caches_as_units_left_newest_first() {
        let cache = |key: &'static str, name: &str, modified| Cache { key, name: name.into(), modified };
        let caches = [cache("a-old", "app-1aaa", at(1)), cache("a-check", "app-2bbb", at(5)), cache("a-new", "app-3ccc", at(9)), cache("gone", "removed-4ddd", at(9)), cache("odd", "nodash", at(1)), cache("untimed", "app-5eee", None)];
        let left = BTreeMap::from([("app".to_owned(), 2)]);
        assert_eq!(extra_caches(&caches, &left, &BTreeSet::new()), BTreeSet::from(["a-old", "gone"]));
        assert_eq!(extra_caches(&caches, &left, &BTreeSet::from(["a-old"])), BTreeSet::from(["gone"]));
    }

    fn reference(units: &BTreeMap<u8, UnitFacts>, current: &Current, protected: &BTreeSet<u8>) -> BTreeSet<u8> {
        let mut found: BTreeSet<u8> = BTreeSet::new();
        loop {
            let before = found.len();
            for (key, facts) in units {
                let on_outdated = facts.deps.iter().any(|dep| units.iter().any(|(other, f)| f.fingerprint == Some(*dep) && found.contains(other)));
                if current.rules_out(facts) || on_outdated {
                    found.insert(*key);
                }
            }
            if found.len() == before {
                break;
            }
        }
        found.difference(protected).copied().collect()
    }

    #[test]
    fn outdated_is_the_closure_of_what_is_ruled_out() {
        let mut rng = Rng::new(0x5eed_0003);
        for _ in 0..2000 {
            let mut units = BTreeMap::new();
            for key in 0..rng.below(12) as u8 {
                let package = (rng.below(2) == 0).then(|| package("p", &rng.below(4).to_string()));
                let deps = (0..rng.below(3)).map(|_| rng.below(14)).collect();
                let fingerprint = (rng.below(2) == 0).then(|| rng.below(14));
                let rustc = (rng.below(2) == 0).then(|| rng.below(3));
                units.insert(key, UnitFacts { package, fingerprint, rustc, deps });
            }
            let mut packages = BTreeSet::new();
            for version in 0..4 {
                if rng.below(2) == 0 {
                    packages.insert(package("p", &version.to_string()));
                }
            }
            let rustc: BTreeSet<u64> = (0..3).filter(|_| rng.below(2) == 0).collect();
            let current = Current { packages: (rng.below(2) == 0).then_some(packages), rustc: (rng.below(2) == 0).then_some(rustc) };
            let mut protected = BTreeSet::new();
            for key in units.keys() {
                if rng.below(4) == 0 {
                    protected.insert(*key);
                }
            }
            assert_eq!(outdated(&units, &current, &protected), reference(&units, &current, &protected), "{units:?} {current:?}");
            assert!(outdated(&units, &Current::default(), &BTreeSet::new()).is_empty());
        }
    }
}
