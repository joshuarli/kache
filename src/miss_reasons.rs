use crate::events::{BuildEvent, EventResult};
use crate::miss_chain::{is_keyed, own_groups, unit_of};
use deser::{Deserialize, Serialize};
use rustc_hash::{FxHashMap, FxHashSet};

const STORE_FAILURE: &str = "store failure";
const REJECTED_ENTRY: &str = "rejected entry";
const SAME_KEY_BEFORE: &str = "same key compiled before";
const FIRST_COMPILE: &str = "first compile";
const NOTHING_RECORDED: &str = "nothing recorded";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClassifiedMiss {
    pub index: usize,
    pub reason: String,
    pub compile_time_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct MissReasonTotal {
    pub reason: String,
    pub count: usize,
    pub compile_time_ms: u64,
    pub share_pct: f64,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct CandidateKey {
    unit_id: String,
    profile: Option<String>,
    target: Option<String>,
    crate_type: Option<&'static str>,
    signature: String,
}

struct CandidateSlot {
    index: usize,
    profile: Option<String>,
    target: Option<String>,
    crate_type: Option<&'static str>,
}

#[derive(Default)]
struct UnitHistory {
    has_any: bool,
    has_fields: bool,
    candidates: Vec<CandidateSlot>,
    positions: FxHashMap<CandidateKey, usize>,
    signature_slots: FxHashMap<String, Vec<usize>>,
    args_counts: FxHashMap<String, usize>,
    latest_slot: Option<usize>,
}

impl UnitHistory {
    fn insert(&mut self, event: &BuildEvent, index: usize) {
        self.has_any = true;
        if event.key_fields.is_empty() {
            return;
        }
        self.has_fields = true;
        let info = ArtifactInfo::of(event);
        let field_signature = field_signature(&event.key_fields);
        let key = CandidateKey {
            unit_id: unit_of(event).unwrap_or_default().to_string(),
            profile: info.profile.clone(),
            target: info.target.clone(),
            crate_type: info.crate_type,
            signature: field_signature.clone(),
        };
        let position = match self.positions.get(&key) {
            Some(&position) => {
                self.candidates[position].index = index;
                position
            }
            None => {
                let position = self.candidates.len();
                if let Some(args) = event.key_fields.get("args").filter(|value| !value.is_empty()) {
                    *self.args_counts.entry(args.clone()).or_default() += 1;
                }
                self.candidates.push(CandidateSlot {
                    index,
                    profile: info.profile,
                    target: info.target,
                    crate_type: info.crate_type,
                });
                self.signature_slots
                    .entry(field_signature)
                    .or_default()
                    .push(position);
                self.positions.insert(key, position);
                position
            }
        };
        self.latest_slot = Some(position);
    }

    fn closest(&self, events: &[BuildEvent], current: &BuildEvent) -> Option<Vec<String>> {
        if !self.has_fields {
            return None;
        }
        let current_info = ArtifactInfo::of(current);
        let current_args = current
            .key_fields
            .get("args")
            .filter(|value| !value.is_empty());
        let same_args_count = current_args
            .and_then(|args| self.args_counts.get(args))
            .copied()
            .unwrap_or(0);
        let allowed = |slot: &CandidateSlot| {
            let candidate = &events[slot.index];
            if !same_unit(current, &current_info, candidate, slot) {
                return false;
            }
            if unrelated_profile_or_target(&current_info, slot) {
                let candidate_args = candidate
                    .key_fields
                    .get("args")
                    .filter(|value| !value.is_empty());
                let candidate_shares_args =
                    current_args.is_some() && candidate_args == current_args;
                let another_same_args = if candidate_shares_args {
                    same_args_count > 1
                } else {
                    same_args_count > 0
                };
                if another_same_args {
                    return false;
                }
            }
            true
        };

        let current_signature = field_signature(&current.key_fields);
        let mut exact = None;
        for &position in self
            .signature_slots
            .get(&current_signature)
            .map(Vec::as_slice)
            .unwrap_or(&[])
        {
            let slot = &self.candidates[position];
            if allowed(slot) && exact.is_none_or(|best: usize| slot.index > best) {
                exact = Some(slot.index);
            }
        }
        if let Some(index) = exact {
            return Some(diff_groups(
                &events[index].key_fields,
                &current.key_fields,
            ));
        }

        if let Some(position) = self.latest_slot {
            let slot = &self.candidates[position];
            if allowed(slot) {
                let groups = diff_groups(&events[slot.index].key_fields, &current.key_fields);
                if groups.len() <= 1 {
                    return Some(groups);
                }
            }
        }

        let mut best: Option<(usize, usize, Vec<String>)> = None;
        for slot in &self.candidates {
            if !allowed(slot) {
                continue;
            }
            let groups = diff_groups(&events[slot.index].key_fields, &current.key_fields);
            let len = groups.len();
            let replace = match &best {
                None => true,
                Some((best_len, best_index, _)) => {
                    len < *best_len || (len == *best_len && slot.index > *best_index)
                }
            };
            if replace {
                best = Some((len, slot.index, groups));
            }
        }
        best.map(|(_, _, groups)| groups)
    }
}

struct ArtifactInfo {
    profile: Option<String>,
    target: Option<String>,
    crate_type: Option<&'static str>,
}

impl ArtifactInfo {
    fn of(event: &BuildEvent) -> Self {
        let paths = event
            .rebuilt_path
            .as_deref()
            .filter(|path| !path.is_empty())
            .into_iter()
            .chain(
                event
                    .rebuilt_paths
                    .iter()
                    .map(String::as_str)
                    .filter(|path| !path.is_empty()),
            );
        let mut info = ArtifactInfo {
            profile: None,
            target: None,
            crate_type: None,
        };
        for path in paths {
            if info.profile.is_none() || info.target.is_none() {
                let parts: Vec<&str> = path.split(['/', '\\']).collect();
                if let Some(profile_index) = parts
                    .iter()
                    .rposition(|part| matches!(*part, "deps" | "build" | "examples"))
                    .filter(|&index| index > 0)
                {
                    if info.profile.is_none() {
                        info.profile = Some(parts[profile_index - 1].to_string());
                    }
                    if info.target.is_none()
                        && profile_index >= 2
                        && looks_like_target(parts[profile_index - 2])
                    {
                        info.target = Some(parts[profile_index - 2].to_string());
                    }
                }
            }
            if info.crate_type.is_none() {
                info.crate_type = artifact_crate_type(path);
            }
            if info.profile.is_some() && info.target.is_some() && info.crate_type.is_some() {
                break;
            }
        }
        info
    }
}

fn looks_like_target(component: &str) -> bool {
    !component.is_empty()
        && !component.starts_with('.')
        && component.bytes().any(|byte| byte.is_ascii_alphabetic())
        && component.split('-').count() >= 3
}

fn artifact_crate_type(path: &str) -> Option<&'static str> {
    let name = path.rsplit(['/', '\\']).next()?;
    let extension = name.rsplit_once('.').map(|(_, extension)| extension);
    match extension {
        Some("rlib" | "rmeta") => Some("lib"),
        Some("so" | "dylib" | "dll") => Some("dylib"),
        Some("a") => Some("staticlib"),
        Some("o" | "obj") => Some("object"),
        _ if name.starts_with("lib") => Some("lib"),
        _ => None,
    }
}

fn same_unit(
    current: &BuildEvent,
    current_info: &ArtifactInfo,
    candidate: &BuildEvent,
    candidate_slot: &CandidateSlot,
) -> bool {
    match (unit_of(current), unit_of(candidate)) {
        (Some(wanted), Some(found)) => wanted == found,
        _ => {
            if current.crate_name != candidate.crate_name {
                return false;
            }
            if let (Some(current_type), Some(candidate_type)) =
                (current_info.crate_type, candidate_slot.crate_type)
                && current_type != candidate_type
            {
                return false;
            }
            if let (Some(current_target), Some(candidate_target)) = (
                current_info.target.as_deref(),
                candidate_slot.target.as_deref(),
            ) && current_target != candidate_target
            {
                return false;
            }
            true
        }
    }
}

fn unrelated_profile_or_target(current: &ArtifactInfo, candidate: &CandidateSlot) -> bool {
    if let (Some(current_profile), Some(candidate_profile)) = (
        current.profile.as_deref(),
        candidate.profile.as_deref(),
    ) && current_profile != candidate_profile
    {
        return true;
    }
    if let (Some(current_target), Some(candidate_target)) = (
        current.target.as_deref(),
        candidate.target.as_deref(),
    ) && current_target != candidate_target
    {
        return true;
    }
    false
}

fn field_signature(fields: &FxHashMap<String, String>) -> String {
    let mut entries: Vec<(&str, &str)> = fields
        .iter()
        .map(|(group, digest)| (group.as_str(), digest.as_str()))
        .collect();
    entries.sort_unstable();
    let mut out = String::new();
    for (group, digest) in entries {
        out.push_str(&group.len().to_string());
        out.push(':');
        out.push_str(group);
        out.push('=');
        out.push_str(&digest.len().to_string());
        out.push(':');
        out.push_str(digest);
        out.push(';');
    }
    out
}

fn diff_groups(
    before: &FxHashMap<String, String>,
    after: &FxHashMap<String, String>,
) -> Vec<String> {
    let mut groups = own_groups(before, after);
    let before_externs = before.get("externs");
    let after_externs = after.get("externs");
    if before_externs != after_externs && (before_externs.is_some() || after_externs.is_some()) {
        groups.push("externs".to_string());
        groups.sort_unstable();
    }
    groups
}

fn compile_time_ms(event: &BuildEvent) -> u64 {
    if event.compile_time_ms > 0 {
        event.compile_time_ms
    } else {
        event.elapsed_ms
    }
}

fn reason_for(
    events: &[BuildEvent],
    event: &BuildEvent,
    seen_keys: &FxHashSet<String>,
    histories: &FxHashMap<String, UnitHistory>,
) -> String {
    if !event.store_error.is_empty() {
        return STORE_FAILURE.to_string();
    }
    if !event.lookup_rejection.is_empty() {
        return REJECTED_ENTRY.to_string();
    }
    if !event.cache_key.is_empty() && seen_keys.contains(&event.cache_key) {
        return SAME_KEY_BEFORE.to_string();
    }
    if event.key_fields.is_empty() {
        return NOTHING_RECORDED.to_string();
    }
    let Some(history) = histories.get(&event.crate_name) else {
        return FIRST_COMPILE.to_string();
    };
    if !history.has_any {
        return FIRST_COMPILE.to_string();
    }
    if !history.has_fields {
        return NOTHING_RECORDED.to_string();
    }
    match history.closest(events, event) {
        Some(groups) if groups.is_empty() => NOTHING_RECORDED.to_string(),
        Some(groups) => groups.join(" + "),
        None => FIRST_COMPILE.to_string(),
    }
}

pub(crate) fn classify_misses(events: &[BuildEvent]) -> Vec<ClassifiedMiss> {
    let mut histories: FxHashMap<String, UnitHistory> = FxHashMap::default();
    let mut seen_keys: FxHashSet<String> = FxHashSet::default();
    let mut classified = Vec::new();
    for (index, event) in events.iter().enumerate() {
        if matches!(event.result, EventResult::Miss | EventResult::Dup) {
            classified.push(ClassifiedMiss {
                index,
                reason: reason_for(events, event, &seen_keys, &histories),
                compile_time_ms: compile_time_ms(event),
            });
        }
        if is_keyed(event) {
            histories
                .entry(event.crate_name.clone())
                .or_default()
                .insert(event, index);
        }
        if !event.cache_key.is_empty() {
            seen_keys.insert(event.cache_key.clone());
        }
    }
    classified
}

pub(crate) fn summarize_miss_reasons(
    classified: &[ClassifiedMiss],
    included: &FxHashSet<usize>,
) -> Vec<MissReasonTotal> {
    let mut totals: FxHashMap<&str, (usize, u64)> = FxHashMap::default();
    let mut total_ms = 0u64;
    for miss in classified {
        if !included.contains(&miss.index) {
            continue;
        }
        total_ms += miss.compile_time_ms;
        let entry = totals.entry(miss.reason.as_str()).or_insert((0, 0));
        entry.0 += 1;
        entry.1 += miss.compile_time_ms;
    }
    let mut out: Vec<MissReasonTotal> = totals
        .into_iter()
        .map(|(reason, (count, compile_time_ms))| MissReasonTotal {
            reason: reason.to_string(),
            count,
            compile_time_ms,
            share_pct: if total_ms == 0 {
                0.0
            } else {
                (compile_time_ms as f64 / total_ms as f64 * 1000.0).round() / 10.0
            },
        })
        .collect();
    out.sort_by(|a, b| {
        b.compile_time_ms
            .cmp(&a.compile_time_ms)
            .then_with(|| a.reason.cmp(&b.reason))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use kache_core::time::UtcTime;

    fn event(
        crate_name: &str,
        result: EventResult,
        cache_key: &str,
        fields: &[(&str, &str)],
        compile_time_ms: u64,
    ) -> BuildEvent {
        let mut event = BuildEvent::new_for_test(crate_name, result);
        event.ts = UtcTime::now();
        event.cache_key = cache_key.to_string();
        event.key_fields = fields
            .iter()
            .map(|(group, digest)| ((*group).to_string(), (*digest).to_string()))
            .collect();
        event.compile_time_ms = compile_time_ms;
        event
    }

    fn last_reason(events: &[BuildEvent]) -> String {
        let index = events.len() - 1;
        classify_misses(events)
            .into_iter()
            .find(|miss| miss.index == index)
            .expect("last event is a miss")
            .reason
    }

    fn reason_at(events: &[BuildEvent], index: usize) -> String {
        classify_misses(events)
            .into_iter()
            .find(|miss| miss.index == index)
            .expect("event is a miss")
            .reason
    }

    #[test]
    fn store_failure_takes_precedence_over_rejection_same_key_and_groups() {
        let mut failed = event(
            "foo",
            EventResult::Miss,
            "earlier-key",
            &[("args", "a1"), ("sources", "s1")],
            10,
        );
        failed.store_error = "disk full".into();
        failed.lookup_rejection = "bad metadata".into();
        let events = vec![
            event(
                "foo",
                EventResult::LocalHit,
                "earlier-key",
                &[("args", "a1"), ("sources", "s1")],
                10,
            ),
            failed,
        ];
        assert_eq!(last_reason(&events), "store failure");
    }

    #[test]
    fn rejected_entry_takes_precedence_over_same_key_and_groups() {
        let mut rejected = event(
            "foo",
            EventResult::Miss,
            "earlier-key",
            &[("args", "a1"), ("sources", "s2")],
            10,
        );
        rejected.lookup_rejection = "bad metadata".into();
        let events = vec![
            event(
                "foo",
                EventResult::LocalHit,
                "earlier-key",
                &[("args", "a1"), ("sources", "s1")],
                10,
            ),
            rejected,
        ];
        assert_eq!(last_reason(&events), "rejected entry");
    }

    #[test]
    fn a_key_seen_in_an_earlier_event_is_same_key_compiled_before() {
        let events = vec![
            event(
                "foo",
                EventResult::LocalHit,
                "same-key",
                &[("sources", "s1")],
                10,
            ),
            event(
                "foo",
                EventResult::Miss,
                "same-key",
                &[("sources", "s2")],
                10,
            ),
        ];
        assert_eq!(last_reason(&events), "same key compiled before");

        let mut skipped = event("foo", EventResult::Skipped, "skipped-key", &[], 0);
        skipped.store_error.clear();
        let events = vec![
            skipped,
            event(
                "foo",
                EventResult::Miss,
                "skipped-key",
                &[("sources", "s2")],
                10,
            ),
        ];
        assert_eq!(last_reason(&events), "same key compiled before");
    }

    #[test]
    fn no_earlier_keyed_compile_of_the_unit_is_first_compile() {
        let events = vec![
            event(
                "other",
                EventResult::LocalHit,
                "other-key",
                &[("sources", "s1")],
                10,
            ),
            event(
                "foo",
                EventResult::Miss,
                "foo-key",
                &[("sources", "s2")],
                10,
            ),
        ];
        assert_eq!(last_reason(&events), "first compile");
    }

    #[test]
    fn changed_groups_against_the_closest_earlier_compile_are_named_sorted() {
        let events = vec![
            event(
                "foo",
                EventResult::LocalHit,
                "k1",
                &[
                    ("args", "a1"),
                    ("crate", "c"),
                    ("compiler", "co"),
                    ("externs", "e1"),
                    ("sources", "s1"),
                ],
                10,
            ),
            event(
                "foo",
                EventResult::Miss,
                "k2",
                &[
                    ("args", "a2"),
                    ("crate", "c"),
                    ("compiler", "co"),
                    ("externs", "e2"),
                    ("sources", "s1"),
                ],
                10,
            ),
        ];
        assert_eq!(last_reason(&events), "args + externs");
    }

    #[test]
    fn keyed_events_without_key_fields_are_nothing_recorded() {
        let events = vec![
            event("foo", EventResult::Miss, "k1", &[], 10),
        ];
        assert_eq!(last_reason(&events), "nothing recorded");

        let events = vec![
            event("foo", EventResult::LocalHit, "k1", &[("sources", "s1")], 10),
            event("foo", EventResult::Miss, "k2", &[], 10),
        ];
        assert_eq!(last_reason(&events), "nothing recorded");

        let events = vec![
            event("foo", EventResult::LocalHit, "k1", &[], 10),
            event(
                "foo",
                EventResult::Miss,
                "k2",
                &[("sources", "s1")],
                10,
            ),
        ];
        assert_eq!(last_reason(&events), "nothing recorded");
    }

    #[test]
    fn closest_compile_has_the_fewest_differing_groups() {
        let events = vec![
            event(
                "foo",
                EventResult::LocalHit,
                "older-closer",
                &[("args", "a1"), ("externs", "e3"), ("sources", "s3")],
                10,
            ),
            event(
                "foo",
                EventResult::LocalHit,
                "newer-farther",
                &[("args", "a2"), ("externs", "e3"), ("sources", "s2")],
                10,
            ),
            event(
                "foo",
                EventResult::Miss,
                "current",
                &[("args", "a3"), ("externs", "e3"), ("sources", "s3")],
                10,
            ),
        ];
        assert_eq!(last_reason(&events), "args");
    }

    #[test]
    fn equal_differing_group_counts_choose_the_most_recent_compile() {
        let events = vec![
            event(
                "foo",
                EventResult::LocalHit,
                "older-args",
                &[("args", "a1"), ("externs", "e3"), ("sources", "s3")],
                10,
            ),
            event(
                "foo",
                EventResult::LocalHit,
                "newer-sources",
                &[("args", "a3"), ("externs", "e3"), ("sources", "s1")],
                10,
            ),
            event(
                "foo",
                EventResult::Miss,
                "current",
                &[("args", "a3"), ("externs", "e3"), ("sources", "s3")],
                10,
            ),
        ];
        assert_eq!(last_reason(&events), "sources");
    }

    #[test]
    fn units_pair_by_unit_id_when_both_carry_one_else_by_name() {
        let mut first = event(
            "foo",
            EventResult::LocalHit,
            "u1-a",
            &[("externs", "e1"), ("sources", "s1")],
            10,
        );
        first.unit_id = "u1".into();
        let mut second = event(
            "foo",
            EventResult::Miss,
            "u2-a",
            &[("externs", "e2"), ("sources", "s2")],
            10,
        );
        second.unit_id = "u2".into();
        let mut third = event(
            "foo",
            EventResult::Miss,
            "u2-b",
            &[("externs", "e2"), ("sources", "s3")],
            10,
        );
        third.unit_id = "u2".into();
        let events = vec![first, second, third];
        assert_eq!(reason_at(&events, 1), "first compile");
        assert_eq!(reason_at(&events, 2), "sources");

        let legacy = event(
            "foo",
            EventResult::LocalHit,
            "legacy",
            &[("externs", "e2"), ("sources", "s1")],
            10,
        );
        let mut current = event(
            "foo",
            EventResult::Miss,
            "current",
            &[("externs", "e2"), ("sources", "s2")],
            10,
        );
        current.unit_id = "u2".into();
        assert_eq!(last_reason(&[legacy, current]), "sources");
    }

    #[test]
    fn crate_type_and_target_split_units_when_both_events_record_them() {
        let mut lib = event(
            "foo",
            EventResult::LocalHit,
            "lib-key",
            &[("externs", "e1"), ("sources", "s1")],
            10,
        );
        lib.rebuilt_path = Some("/w/target/debug/deps/libfoo-1.rlib".into());
        let mut dylib = event(
            "foo",
            EventResult::Miss,
            "dylib-key",
            &[("externs", "e1"), ("sources", "s2")],
            10,
        );
        dylib.rebuilt_path = Some("/w/target/debug/deps/libfoo-2.so".into());
        assert_eq!(last_reason(&[lib, dylib]), "first compile");

        let mut gnu = event(
            "bar",
            EventResult::LocalHit,
            "gnu-key",
            &[("externs", "e1"), ("sources", "s1")],
            10,
        );
        gnu.rebuilt_path = Some(
            "/w/target/x86_64-unknown-linux-gnu/debug/deps/libbar-1.rlib".into(),
        );
        let mut musl = event(
            "bar",
            EventResult::Miss,
            "musl-key",
            &[("externs", "e1"), ("sources", "s2")],
            10,
        );
        musl.rebuilt_path = Some(
            "/w/target/x86_64-unknown-linux-musl/debug/deps/libbar-2.rlib".into(),
        );
        assert_eq!(last_reason(&[gnu, musl]), "first compile");
    }

    #[test]
    fn unrelated_profile_is_not_compared_when_a_same_args_candidate_exists() {
        let mut related = event(
            "foo",
            EventResult::LocalHit,
            "related-key",
            &[("args", "A"), ("externs", "e1"), ("sources", "s1")],
            10,
        );
        related.rebuilt_path = Some("/w/target/debug/deps/libfoo-1.rlib".into());
        let mut unrelated = event(
            "foo",
            EventResult::LocalHit,
            "unrelated-key",
            &[("args", "B"), ("externs", "e3"), ("sources", "s3")],
            10,
        );
        unrelated.rebuilt_path = Some("/w/target/release/deps/libfoo-2.rlib".into());
        let mut current = event(
            "foo",
            EventResult::Miss,
            "current-key",
            &[("args", "A"), ("externs", "e3"), ("sources", "s3")],
            10,
        );
        current.rebuilt_path = Some("/w/target/debug/deps/libfoo-3.rlib".into());
        assert_eq!(
            last_reason(&[related, unrelated, current]),
            "externs + sources"
        );
    }

    #[test]
    fn totals_are_sorted_by_compile_time_with_shares() {
        let events = vec![
            event(
                "a",
                EventResult::Miss,
                "a1",
                &[("sources", "s1")],
                300,
            ),
            event(
                "b",
                EventResult::Miss,
                "b1",
                &[("sources", "s2")],
                100,
            ),
            event(
                "a",
                EventResult::Miss,
                "a2",
                &[("sources", "s3")],
                600,
            ),
        ];
        let classified = classify_misses(&events);
        let included: FxHashSet<usize> = (0..events.len()).collect();
        let totals = summarize_miss_reasons(&classified, &included);
        assert_eq!(
            totals,
            vec![
                MissReasonTotal {
                    reason: "sources".into(),
                    count: 1,
                    compile_time_ms: 600,
                    share_pct: 60.0,
                },
                MissReasonTotal {
                    reason: "first compile".into(),
                    count: 2,
                    compile_time_ms: 400,
                    share_pct: 40.0,
                },
            ]
        );
    }
}
