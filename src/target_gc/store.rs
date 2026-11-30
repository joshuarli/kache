//! The generational store of the units recent builds used, adapted from cargo-gc, MIT.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Generation(u64);

impl Generation {
    pub(crate) fn new(value: u64) -> Self {
        Self(value)
    }

    pub(crate) fn get(self) -> u64 {
        self.0
    }

    fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }

    fn previous(self) -> Self {
        Self(self.0.saturating_sub(1))
    }

    pub(crate) fn since(self, older: Generation) -> u64 {
        self.0.saturating_sub(older.0)
    }
}

pub(crate) const DEFAULT_KEEP: u64 = crate::config::DEFAULT_CARGO_GC_KEEP;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Retention {
    pub keep: NonZeroU64,
    pub max_bytes: Option<u64>,
}

impl Default for Retention {
    fn default() -> Self {
        Self { keep: NonZeroU64::new(DEFAULT_KEEP).expect("the default keep is not zero"), max_bytes: None }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Observation<K> {
    pub present: BTreeSet<K>,
    pub used: BTreeSet<K>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Observed {
    pub advanced: bool,
    pub adopted: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Store<K> {
    generation: Generation,
    stamps: BTreeMap<K, Generation>,
    unused: BTreeSet<K>,
}

impl<K> Default for Store<K> {
    fn default() -> Self {
        Self { generation: Generation::default(), stamps: BTreeMap::new(), unused: BTreeSet::new() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry<K> {
    pub key: K,
    pub stamp: Generation,
    pub ever_used: bool,
}

impl<K: Ord + Clone> Store<K> {
    pub(crate) fn from_parts(generation: Generation, entries: impl IntoIterator<Item = Entry<K>>) -> Self {
        let mut store = Self { generation, ..Self::default() };
        for Entry { key, stamp, ever_used } in entries {
            if !ever_used {
                store.unused.insert(key.clone());
            }
            store.stamps.insert(key, stamp.min(generation));
        }
        store
    }

    pub(crate) fn entries(&self) -> impl Iterator<Item = Entry<&K>> {
        self.stamps.iter().map(|(key, stamp)| Entry { key, stamp: *stamp, ever_used: !self.unused.contains(key) })
    }

    pub(crate) fn ever_used(&self, key: &K) -> bool {
        self.stamps.contains_key(key) && !self.unused.contains(key)
    }

    pub(crate) fn generation(&self) -> Generation {
        self.generation
    }

    pub(crate) fn stamp(&self, key: &K) -> Option<Generation> {
        self.stamps.get(key).copied()
    }

    pub(crate) fn observe(&mut self, observation: &Observation<K>, advances: impl Fn(&K) -> bool) -> Observed {
        let Observation { present, used } = observation;
        self.stamps.retain(|key, _| present.contains(key));
        self.unused.retain(|key| present.contains(key));
        let used: BTreeSet<&K> = used.intersection(present).collect();
        let advanced = used.iter().any(|key| !self.ever_used(key) && advances(key));
        if advanced {
            self.generation = self.generation.next();
        }
        let current = self.generation;
        let mut adopted = 0;
        for key in present {
            if used.contains(key) {
                self.stamps.insert(key.clone(), current);
                self.unused.remove(key);
            } else if !self.stamps.contains_key(key) {
                self.stamps.insert(key.clone(), current.previous());
                self.unused.insert(key.clone());
                adopted += 1;
            }
        }
        Observed { advanced, adopted }
    }

    pub(crate) fn plan(&self, retention: Retention, size_of: impl Fn(&K) -> u64) -> Vec<K> {
        let current = self.generation;
        let mut by_age: Vec<(&K, Generation)> = self.stamps.iter().map(|(key, stamp)| (key, *stamp)).collect();
        by_age.sort_by_key(|(_, stamp)| *stamp);
        let (mut remove, kept): (Vec<_>, Vec<_>) = by_age.into_iter().partition(|(_, stamp)| current.since(*stamp) >= retention.keep.get());
        if let Some(max_bytes) = retention.max_bytes {
            remove.extend(oldest_generations_over(kept, current, max_bytes, size_of));
        }
        remove.into_iter().map(|(key, _)| key.clone()).collect()
    }

    pub(crate) fn forget<'a>(&mut self, keys: impl IntoIterator<Item = &'a K>)
    where
        K: 'a,
    {
        for key in keys {
            self.stamps.remove(key);
            self.unused.remove(key);
        }
    }
}

fn oldest_generations_over<K>(kept: Vec<(&K, Generation)>, current: Generation, max_bytes: u64, size_of: impl Fn(&K) -> u64) -> Vec<(&K, Generation)> {
    let mut total: u64 = kept.iter().map(|(key, _)| size_of(key)).sum();
    let mut dropped = Vec::new();
    let mut rest = kept.into_iter().peekable();
    while total > max_bytes {
        let Some(&(_, oldest)) = rest.peek() else { break };
        if oldest >= current {
            break;
        }
        while let Some((key, stamp)) = rest.next_if(|(_, stamp)| *stamp == oldest) {
            total = total.saturating_sub(size_of(key));
            dropped.push((key, stamp));
        }
    }
    dropped
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::target_gc::test_rng::Rng;

    fn retention(keep: u64) -> Retention {
        Retention { keep: NonZeroU64::new(keep).unwrap(), ..Retention::default() }
    }

    fn observation(present: &[u8], used: &[u8]) -> Observation<u8> {
        Observation { present: present.iter().copied().collect(), used: used.iter().copied().collect() }
    }

    fn always(_: &u8) -> bool {
        true
    }

    #[test]
    fn a_run_that_uses_new_units_starts_a_generation() {
        let mut store = Store::default();
        assert_eq!(store.observe(&observation(&[1, 2], &[1, 2]), always), Observed { advanced: true, adopted: 0 });
        assert_eq!(store.generation(), Generation(1));
        assert_eq!(store.stamp(&1), Some(Generation(1)));
    }

    #[test]
    fn rebuilding_or_switching_between_known_units_does_not_age_anything() {
        let mut store = Store::default();
        store.observe(&observation(&[1, 2], &[1]), always);
        store.observe(&observation(&[1, 2, 3], &[3]), always);
        assert_eq!(store.generation(), Generation(2));
        for _ in 0..100 {
            store.observe(&observation(&[1, 2, 3], &[1]), always);
            store.observe(&observation(&[1, 2, 3], &[3]), always);
        }
        assert_eq!(store.generation(), Generation(2));
        assert_eq!(store.plan(retention(1), |_| 0), vec![2]);
    }

    #[test]
    fn artifacts_that_do_not_advance_never_start_a_generation() {
        let mut store = Store::default();
        assert!(!store.observe(&observation(&[200], &[200]), |key| *key < 100).advanced);
        assert_eq!(store.generation(), Generation(0));
    }

    #[test]
    fn artifacts_found_on_disk_are_adopted_as_older_than_the_run() {
        let mut store = Store::default();
        assert_eq!(store.observe(&observation(&[1, 2, 3], &[1]), always).adopted, 2);
        assert_eq!(store.plan(retention(1), |_| 0), vec![2, 3]);
        assert!(store.plan(retention(2), |_| 0).is_empty());
        assert!(store.observe(&observation(&[1, 2, 3], &[2]), always).advanced);
        assert!(!store.observe(&observation(&[1, 2, 3], &[1, 2]), always).advanced);
    }

    #[test]
    fn adopting_without_a_run_plans_nothing() {
        let mut store = Store::default();
        store.observe(&observation(&[1, 2, 3], &[]), always);
        assert_eq!(store.generation(), Generation(0));
        assert!(store.plan(retention(1), |_| 0).is_empty());
    }

    #[test]
    fn an_unused_artifact_is_collected_after_keep_generations() {
        let mut store = Store::default();
        store.observe(&observation(&[0], &[0]), always);
        for next in 1..=3u8 {
            assert!(store.plan(retention(3), |_| 0).is_empty(), "kept at generation {next}");
            let present: Vec<u8> = (0..=next).collect();
            store.observe(&observation(&present, &[next]), always);
        }
        assert_eq!(store.plan(retention(3), |_| 0), vec![0]);
    }

    #[test]
    fn artifacts_gone_from_disk_are_forgotten() {
        let mut store = Store::default();
        store.observe(&observation(&[1, 2], &[1, 2]), always);
        store.observe(&observation(&[1], &[]), always);
        assert_eq!(store.stamp(&2), None);
        assert!(store.observe(&observation(&[1, 2], &[2]), always).advanced);
    }

    #[test]
    fn used_but_absent_artifacts_are_ignored() {
        let mut store = Store::default();
        assert!(!store.observe(&observation(&[], &[1]), always).advanced);
        assert_eq!(store.stamp(&1), None);
    }

    #[test]
    fn over_the_cap_drops_whole_oldest_generations_but_never_the_current() {
        let mut store = Store::default();
        store.observe(&observation(&[1, 2], &[1, 2]), always);
        store.observe(&observation(&[1, 2, 3], &[3]), always);
        store.observe(&observation(&[1, 2, 3, 4], &[4]), always);
        let capped = Retention { max_bytes: Some(15), ..retention(100) };
        assert_eq!(store.plan(capped, |_| 10), vec![1, 2, 3]);
        let tiny = Retention { max_bytes: Some(0), ..retention(100) };
        assert_eq!(store.plan(tiny, |_| 10), vec![1, 2, 3]);
        let roomy = Retention { max_bytes: Some(25), ..retention(100) };
        assert_eq!(store.plan(roomy, |_| 10), vec![1, 2]);
    }

    #[test]
    fn stamps_from_the_future_are_clamped_and_parts_round_trip() {
        let store = Store::from_parts(Generation(3), [Entry { key: 1u8, stamp: Generation(9), ever_used: true }, Entry { key: 2u8, stamp: Generation(1), ever_used: false }]);
        assert_eq!(store.stamp(&1), Some(Generation(3)));
        assert!(store.ever_used(&1) && !store.ever_used(&2));
        let restored = Store::from_parts(store.generation(), store.entries().map(|e| Entry { key: *e.key, stamp: e.stamp, ever_used: e.ever_used }));
        assert_eq!(restored, store);
    }

    #[test]
    fn retention_holds_for_any_sequence_of_runs() {
        let mut rng = Rng::new(0x5eed_0001);
        for _ in 0..2000 {
            let mut store = Store::default();
            let mut last_used: BTreeMap<u8, Generation> = BTreeMap::new();
            let mut ever_used: BTreeSet<u8> = BTreeSet::new();
            for _ in 0..rng.below(12) {
                let present: BTreeSet<u8> = (0..rng.below(16)).map(|_| rng.below(24) as u8).collect();
                let mut used = BTreeSet::new();
                for _ in 0..rng.below(8) {
                    let key = rng.below(24) as u8;
                    if present.contains(&key) || rng.below(2) == 0 {
                        used.insert(key);
                    }
                }
                let keep = NonZeroU64::new(1 + rng.below(6)).unwrap();
                let max_bytes = (rng.below(2) == 0).then(|| rng.below(200));
                let unseen_use = used.iter().any(|k| present.contains(k) && !ever_used.contains(k));
                let before = store.generation();
                let observed = store.observe(&Observation { present: present.clone(), used: used.clone() }, always);
                assert_eq!(observed.advanced, unseen_use);
                assert_eq!(store.generation() != before, unseen_use);
                for key in used.iter().filter(|k| present.contains(k)) {
                    last_used.insert(*key, store.generation());
                    ever_used.insert(*key);
                }
                last_used.retain(|key, _| present.contains(key));
                ever_used.retain(|key| present.contains(key));
                let plan = store.plan(Retention { keep, max_bytes }, |key| u64::from(*key) + 1);
                for key in &plan {
                    let stamp = store.stamp(key).expect("only known keys are planned");
                    assert_ne!(stamp, store.generation(), "the current generation is never planned");
                    let recently_used = last_used.get(key).is_some_and(|used| store.generation().since(*used) < keep.get());
                    assert!(!(recently_used && max_bytes.is_none()), "a recently used key was planned without a cap");
                }
                store.forget(&plan);
                for key in &plan {
                    last_used.remove(key);
                    ever_used.remove(key);
                }
            }
        }
    }

    #[test]
    fn the_size_cap_holds_unless_only_the_current_generation_is_left() {
        let mut rng = Rng::new(0x5eed_0002);
        for _ in 0..2000 {
            let mut store = Store::default();
            for _ in 0..rng.below(10) {
                let present: BTreeSet<u8> = (0..rng.below(16)).map(|_| rng.below(24) as u8).collect();
                let mut used = BTreeSet::new();
                for key in &present {
                    if rng.below(3) == 0 {
                        used.insert(*key);
                    }
                }
                store.observe(&Observation { present, used }, always);
            }
            let max_bytes = rng.below(300);
            let size_of = |key: &u8| u64::from(*key) + 1;
            let plan: BTreeSet<u8> = store.plan(Retention { keep: NonZeroU64::new(1000).unwrap(), max_bytes: Some(max_bytes) }, size_of).into_iter().collect();
            let kept: Vec<(u8, Generation)> = store.entries().filter(|entry| !plan.contains(entry.key)).map(|entry| (*entry.key, entry.stamp)).collect();
            let total: u64 = kept.iter().map(|(key, _)| size_of(key)).sum();
            assert!(total <= max_bytes || kept.iter().all(|(_, stamp)| *stamp == store.generation()), "{total} > {max_bytes}: {kept:?}");
        }
    }
}
