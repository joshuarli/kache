//! What `kache cargo-gc run` and `collect` report, on stderr in Cargo's style, adapted from
//! cargo-gc, MIT.

use std::io;
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::time::Duration;

use crate::target_gc::collect::{LastUsed, Outcome, Report, Why};
use crate::target_gc::command::Collected;
use crate::target_gc::layout::ArtifactId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verbosity {
    Quiet,
    Summary,
    Verbose,
}

pub(crate) struct Printer {
    color: bool,
    verbosity: Verbosity,
    lock_timeout: Duration,
}

impl Printer {
    pub(crate) fn new(verbosity: Verbosity, lock_timeout: Duration) -> Self {
        Self { color: use_color(), verbosity, lock_timeout }
    }

    pub(crate) fn collected(&self, collected: &Collected) {
        for warning in &collected.warnings {
            self.warn(warning);
        }
        for report in &collected.reports {
            self.report(report);
        }
        for failure in &collected.failures {
            self.warn(&format!("could not collect {}: {}", display(&failure.profile), failure.error));
        }
        if collected.interrupted.is_some() {
            self.status("Interrupted", "what was removed is gone and the rest is kept; run again to continue");
        }
    }

    pub(crate) fn briefly(&self, collected: &Collected, problems: &[String]) {
        let (removed, warning) = brief(collected, problems);
        if let Some(removed) = removed {
            self.status("Collected", &removed);
        }
        if let Some(warning) = warning {
            self.warn(&warning);
        }
    }

    fn report(&self, report: &Report) {
        let profile = display(&report.profile);
        for warning in &report.warnings {
            self.warn(&format!("{profile}: {warning}"));
        }
        let what = Tally::of(report).describe();
        let planned = matches!(report.outcome, Outcome::Planned | Outcome::CargoBusy | Outcome::InUse | Outcome::NoCargoLock);
        let listed = planned || (self.verbosity == Verbosity::Verbose && matches!(report.outcome, Outcome::Removed | Outcome::Interrupted));
        if listed {
            let label = if planned { "Would remove" } else { "Removed" };
            for removal in &report.removals {
                let served = removal.serves.as_ref().map(|unit| format!(" of {unit}")).unwrap_or_default();
                self.status(label, &format!("{}{served} ({}, {})", removal.artifact, size(removal.bytes), reason(removal.why)));
            }
            for set in &report.superseded {
                let files = set.files.len();
                let noun = if files == 1 { "object file" } else { "object files" };
                self.status(label, &format!("{files} superseded {noun} of {} ({})", set.unit, human_bytes(set.bytes)));
            }
        }
        let generation = report.generation.get();
        let kept = report.kept;
        match report.outcome {
            Outcome::NothingDue if self.verbosity != Verbosity::Quiet => self.status("Clean", &format!("{profile}: nothing to collect ({kept} artifacts, generation {generation})")),
            Outcome::NothingDue => {}
            Outcome::Adopting => self.status("Adopted", &format!("{} artifacts in {profile}; nothing is removed until a build through `kache cargo-gc run` starts a generation", report.adopted)),
            Outcome::CargoBusy => self.status("Skipped", &format!("collecting {what} in {profile}: Cargo held its build-directory lock for {}s", self.lock_timeout.as_secs_f64())),
            Outcome::InUse => self.status("Skipped", &format!("collecting {what} in {profile}: a cargo test, bench or run that kache started is still running there")),
            Outcome::CollectorBusy => self.status("Skipped", &format!("{profile}: another kache collection held it for {}s", self.lock_timeout.as_secs_f64())),
            Outcome::NoCargoLock => self.status("Skipped", &format!("collecting {what} in {profile}: it has no Cargo lock file to hold")),
            Outcome::Planned => self.status("Would collect", &format!("{what} in {profile} (keeping {kept}, generation {generation})")),
            Outcome::Removed => self.status("Collected", &format!("{what} in {profile}")),
            Outcome::Interrupted if report.removals.is_empty() && report.superseded.is_empty() => self.status("Interrupted", &format!("nothing removed in {profile}")),
            Outcome::Interrupted => self.status("Interrupted", &format!("collected {what} in {profile}")),
            Outcome::UnnamedUnits => {
                let names: Vec<String> = report.unnamed.iter().take(3).map(ToString::to_string).collect();
                self.warn(&format!("Cargo built {} units in {profile} that its log did not name ({}), so nothing was removed there", report.unnamed.len(), names.join(", ")));
            }
        }
    }

    pub(crate) fn warn(&self, message: &str) {
        let label = if self.color { "\x1b[1m\x1b[33mwarning\x1b[0m" } else { "warning" };
        let _ = writeln!(io::stderr(), "{label}: kache cargo-gc: {message}");
    }

    fn status(&self, status: &str, message: &str) {
        let line = if self.color { format!("\x1b[1m\x1b[92m{status:>12}\x1b[0m {message}") } else { format!("{status:>12} {message}") };
        let _ = writeln!(io::stderr(), "{line}");
    }
}

pub(crate) fn reason(why: Why) -> String {
    match why {
        Why::Aged(LastUsed::GenerationsAgo(1)) => "last used 1 generation ago".to_owned(),
        Why::Aged(LastUsed::GenerationsAgo(n)) => format!("last used {n} generations ago"),
        Why::Aged(LastUsed::Never) => "never used since tracked".to_owned(),
        Why::Outdated => "built from versions no Cargo.lock has, or by another toolchain".to_owned(),
        Why::ExtraCache => "more caches than its crate's units".to_owned(),
        Why::UnitGone => "the unit it served is gone".to_owned(),
    }
}

fn brief(collected: &Collected, problems: &[String]) -> (Option<String>, Option<String>) {
    let mut removed = Tally::default();
    let mut profiles = Vec::new();
    for report in collected.reports.iter().filter(|report| matches!(report.outcome, Outcome::Removed | Outcome::Interrupted)) {
        let tally = Tally::of(report);
        if tally.count() > 0 {
            removed.add(tally);
            profiles.push(display(&report.profile));
        }
    }
    let removed = match profiles.as_slice() {
        [] => None,
        [profile] => Some(format!("{} in {profile}", removed.describe())),
        many => Some(format!("{} in {} profiles", removed.describe(), many.len())),
    };
    let mut warnings: Vec<String> = problems.iter().chain(&collected.warnings).cloned().collect();
    for report in &collected.reports {
        warnings.extend(report.warnings.iter().map(|warning| format!("{}: {warning}", display(&report.profile))));
    }
    warnings.extend(collected.failures.iter().map(|failure| format!("could not collect {}: {}", display(&failure.profile), failure.error)));
    let warning = warnings.split_first().map(|(first, rest)| if rest.is_empty() { first.clone() } else { format!("{first} (and {} more)", rest.len()) });
    (removed, warning)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Tally {
    units: usize,
    caches: usize,
    objects: usize,
    bytes: u64,
    states: usize,
    state_bytes: u64,
}

impl Tally {
    fn of(report: &Report) -> Self {
        let mut tally = Self { objects: report.superseded.iter().map(|set| set.files.len()).sum(), bytes: report.superseded.iter().map(|set| set.bytes).sum(), ..Self::default() };
        for removal in &report.removals {
            match removal.artifact {
                ArtifactId::Unit(_) => tally.units += 1,
                ArtifactId::Incremental(_) => tally.caches += 1,
                ArtifactId::KacheAuto(_) => {
                    tally.states += 1;
                    tally.state_bytes += removal.bytes;
                    continue;
                }
            }
            tally.bytes += removal.bytes;
        }
        tally
    }

    fn add(&mut self, other: Self) {
        self.units += other.units;
        self.caches += other.caches;
        self.objects += other.objects;
        self.bytes += other.bytes;
        self.states += other.states;
        self.state_bytes += other.state_bytes;
    }

    fn count(&self) -> usize {
        self.units + self.caches + self.objects + self.states
    }

    fn describe(&self) -> String {
        summary(describe(self.units, self.caches, self.objects, self.bytes), self.units + self.caches + self.objects, self.states, self.state_bytes)
    }
}

fn describe(units: usize, caches: usize, objects: usize, bytes: u64) -> String {
    let plural = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut parts = Vec::new();
    if units > 0 {
        parts.push(plural(units, "stale unit", "stale units"));
    }
    if caches > 0 {
        parts.push(plural(caches, "incremental cache", "incremental caches"));
    }
    if objects > 0 {
        parts.push(plural(objects, "superseded object file", "superseded object files"));
    }
    let listed = match parts.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
        None => "nothing".to_owned(),
    };
    format!("{listed}, {}", human_bytes(bytes))
}

fn summary(described: String, described_count: usize, states: usize, state_bytes: u64) -> String {
    if states == 0 {
        return described;
    }
    let noun = if states == 1 { "kache-auto state" } else { "kache-auto states" };
    let states = format!("{states} {noun}, {}", human_bytes(state_bytes));
    if described_count == 0 { states } else { format!("{described} and {states}") }
}

fn kache_auto_bytes(report: &Report) -> u64 {
    report.removals.iter().filter(|removal| matches!(removal.artifact, ArtifactId::KacheAuto(_))).map(|removal| removal.bytes).sum()
}

pub(crate) fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 { format!("{bytes}B") } else { format!("{value:.1}{}", UNITS[unit]) }
}

fn size(bytes: u64) -> String {
    if bytes == 0 { "empty".to_owned() } else { human_bytes(bytes) }
}

fn display(path: &Path) -> String {
    let relative = std::env::current_dir().ok().and_then(|cwd| {
        let cwd = cwd.canonicalize().unwrap_or(cwd);
        path.strip_prefix(&cwd).ok().map(Path::to_path_buf)
    });
    relative.unwrap_or_else(|| path.to_path_buf()).display().to_string()
}

fn use_color() -> bool {
    match std::env::var("CARGO_TERM_COLOR").as_deref() {
        Ok("always") => true,
        Ok("never") => false,
        _ => io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty()),
    }
}

#[derive(deser::Serialize)]
pub(crate) struct CollectDocument {
    target_dir: String,
    dry_run: bool,
    interrupted: bool,
    profiles: Vec<ProfileDocument>,
    failures: Vec<FailureDocument>,
    warnings: Vec<String>,
}

#[derive(deser::Serialize)]
struct ProfileDocument {
    path: String,
    outcome: &'static str,
    generation: u64,
    kept: usize,
    adopted: usize,
    kache_auto_bytes: u64,
    removals: Vec<RemovalDocument>,
    superseded: Vec<SupersededDocument>,
    warnings: Vec<String>,
}

#[derive(deser::Serialize)]
struct RemovalDocument {
    artifact: String,
    kind: &'static str,
    bytes: u64,
    reason: &'static str,
    #[deser(skip_serializing_if = Option::is_none)]
    last_used_generations_ago: Option<u64>,
    #[deser(skip_serializing_if = Option::is_none)]
    unit: Option<String>,
}

#[derive(deser::Serialize)]
struct SupersededDocument {
    unit: String,
    files: Vec<String>,
    bytes: u64,
}

#[derive(deser::Serialize)]
struct FailureDocument {
    path: String,
    error: String,
}

pub(crate) fn document(target_dir: &Path, dry_run: bool, collected: &Collected) -> CollectDocument {
    let profiles = collected
        .reports
        .iter()
        .map(|report| ProfileDocument {
            path: report.profile.strip_prefix(target_dir).unwrap_or(&report.profile).to_string_lossy().into_owned(),
            outcome: match report.outcome {
                Outcome::Removed => "removed",
                Outcome::Planned => "planned",
                Outcome::NothingDue => "nothing_due",
                Outcome::Adopting => "adopting",
                Outcome::CargoBusy => "skipped_cargo_lock_held",
                Outcome::InUse => "skipped_in_use",
                Outcome::CollectorBusy => "skipped_collector_busy",
                Outcome::NoCargoLock => "skipped_no_cargo_lock",
                Outcome::Interrupted => "interrupted",
                Outcome::UnnamedUnits => "skipped_unnamed_units",
            },
            generation: report.generation.get(),
            kept: report.kept,
            adopted: report.adopted,
            kache_auto_bytes: kache_auto_bytes(report),
            removals: report
                .removals
                .iter()
                .map(|removal| RemovalDocument {
                    artifact: removal.artifact.key(),
                    kind: match removal.artifact {
                        ArtifactId::Unit(_) => "unit",
                        ArtifactId::Incremental(_) => "incremental",
                        ArtifactId::KacheAuto(_) => "kache_auto",
                    },
                    bytes: removal.bytes,
                    reason: match removal.why {
                        Why::Aged(_) => "aged",
                        Why::Outdated => "outdated",
                        Why::ExtraCache => "extra_cache",
                        Why::UnitGone => "unit_gone",
                    },
                    last_used_generations_ago: match removal.why {
                        Why::Aged(LastUsed::GenerationsAgo(n)) => Some(n),
                        _ => None,
                    },
                    unit: removal.serves.clone().map(|unit| ArtifactId::Unit(unit).key()),
                })
                .collect(),
            superseded: report.superseded.iter().map(|set| SupersededDocument { unit: set.unit.to_string(), files: set.files.iter().map(|path| path.to_string_lossy().into_owned()).collect(), bytes: set.bytes }).collect(),
            warnings: report.warnings.clone(),
        })
        .collect();
    let failures = collected.failures.iter().map(|failure| FailureDocument { path: failure.profile.to_string_lossy().into_owned(), error: failure.error.to_string() }).collect();
    CollectDocument { target_dir: target_dir.to_string_lossy().into_owned(), dry_run, interrupted: collected.interrupted.is_some(), profiles, failures, warnings: collected.warnings.clone() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::target_gc::collect::Removal;

    #[test]
    fn bytes_read_like_cargo() {
        assert_eq!(human_bytes(512), "512B");
        assert_eq!(human_bytes(1536), "1.5KiB");
        assert_eq!(human_bytes(3 << 29), "1.5GiB");
        assert_eq!(size(0), "empty");
    }

    #[test]
    fn kache_auto_state_is_counted_with_its_own_bytes() {
        assert_eq!(summary(describe(2, 0, 0, 1024), 2, 0, 0), "2 stale units, 1.0KiB");
        assert_eq!(summary(describe(2, 0, 0, 1024), 2, 1, 2048), "2 stale units, 1.0KiB and 1 kache-auto state, 2.0KiB");
        assert_eq!(summary(describe(0, 0, 0, 0), 0, 3, 3 << 20), "3 kache-auto states, 3.0MiB");
        assert_eq!(reason(Why::UnitGone), "the unit it served is gone");
    }

    fn profile_report(profile: &str, outcome: Outcome, removals: Vec<Removal>, warnings: &[&str]) -> Report {
        Report { profile: profile.into(), generation: crate::target_gc::store::Generation::new(2), kept: 1, adopted: 0, removals, superseded: Vec::new(), outcome, warnings: warnings.iter().map(ToString::to_string).collect(), unnamed: Vec::new() }
    }

    fn unit_removal(hash: &str, bytes: u64) -> Removal {
        let unit = crate::target_gc::layout::UnitId { layout: crate::target_gc::layout::Layout::PerUnit, package: "dep".into(), hash: crate::target_gc::layout::UnitHash::parse(hash).unwrap() };
        Removal { artifact: ArtifactId::Unit(unit), bytes, why: Why::Outdated, serves: None }
    }

    #[test]
    fn a_build_gets_one_line_for_what_was_removed_and_one_for_what_went_wrong() {
        let quiet = Collected { reports: vec![profile_report("/t/debug", Outcome::NothingDue, Vec::new(), &[]), profile_report("/t/release", Outcome::CargoBusy, vec![unit_removal("79e076832f50e6da", 1)], &[]), profile_report("/t/ci", Outcome::InUse, vec![unit_removal("855cbe78cdaa3efc", 1)], &[]), profile_report("/t/x", Outcome::UnnamedUnits, Vec::new(), &[])], ..Collected::default() };
        assert_eq!(brief(&quiet, &[]), (None, None));
        let one = Collected { reports: vec![profile_report("/t/debug", Outcome::Removed, vec![unit_removal("79e076832f50e6da", 1024), unit_removal("855cbe78cdaa3efc", 1024)], &[])], ..Collected::default() };
        assert_eq!(brief(&one, &[]), (Some("2 stale units, 2.0KiB in /t/debug".to_owned()), None));
        let two = Collected {
            reports: vec![profile_report("/t/debug", Outcome::Removed, vec![unit_removal("79e076832f50e6da", 1024)], &["kept x"]), profile_report("/t/release", Outcome::Interrupted, vec![unit_removal("855cbe78cdaa3efc", 1024)], &[])],
            failures: vec![crate::target_gc::command::Failure { profile: "/t/other".into(), error: io::Error::other("denied") }],
            warnings: vec!["first".to_owned()],
            ..Collected::default()
        };
        assert_eq!(brief(&two, &["[cargo_gc] keep must be at least 1".to_owned()]), (Some("2 stale units, 2.0KiB in 2 profiles".to_owned()), Some("[cargo_gc] keep must be at least 1 (and 3 more)".to_owned())));
        let failed = Collected { failures: vec![crate::target_gc::command::Failure { profile: "/t/other".into(), error: io::Error::other("denied") }], ..Collected::default() };
        assert_eq!(brief(&failed, &[]), (None, Some("could not collect /t/other: denied".to_owned())));
    }

    #[test]
    fn removals_are_described_by_kind() {
        assert_eq!(describe(1, 0, 0, 1024), "1 stale unit, 1.0KiB");
        assert_eq!(describe(3, 2, 0, 0), "3 stale units and 2 incremental caches, 0B");
        assert_eq!(describe(0, 0, 256, 1 << 20), "256 superseded object files, 1.0MiB");
        assert_eq!(describe(3, 1, 1, 0), "3 stale units, 1 incremental cache and 1 superseded object file, 0B");
    }
}
