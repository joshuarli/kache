//! What `kache cargo-gc run` and `collect` report, on stderr in Cargo's style, adapted from
//! cargo-gc, MIT.

use std::io;
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::time::Duration;

use crate::target_gc::collect::{LastUsed, Outcome, Removal, Report, Why};
use crate::target_gc::command::Collected;
use crate::target_gc::layout::ArtifactId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verbosity {
    Quiet,
    Summary,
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

    fn report(&self, report: &Report) {
        let profile = display(&report.profile);
        for warning in &report.warnings {
            self.warn(&format!("{profile}: {warning}"));
        }
        let (states, cargo): (Vec<_>, Vec<_>) = report.removals.iter().partition(|removal| matches!(removal.artifact, ArtifactId::KacheAuto(_)));
        let (units, caches): (Vec<&&Removal>, Vec<&&Removal>) = cargo.iter().partition(|removal| matches!(removal.artifact, ArtifactId::Unit(_)));
        let objects: usize = report.superseded.iter().map(|set| set.files.len()).sum();
        let bytes: u64 = cargo.iter().map(|removal| removal.bytes).sum::<u64>() + report.superseded.iter().map(|set| set.bytes).sum::<u64>();
        let what = summary(describe(units.len(), caches.len(), objects, bytes), units.len() + caches.len() + objects, states.len(), kache_auto_bytes(report));
        let planned = matches!(report.outcome, Outcome::Planned | Outcome::CargoBusy | Outcome::NoCargoLock);
        if planned {
            for removal in &report.removals {
                let served = removal.serves.as_ref().map(|unit| format!(" of {unit}")).unwrap_or_default();
                self.status("Would remove", &format!("{}{served} ({}, {})", removal.artifact, size(removal.bytes), reason(removal.why)));
            }
            for set in &report.superseded {
                let files = set.files.len();
                let noun = if files == 1 { "object file" } else { "object files" };
                self.status("Would remove", &format!("{files} superseded {noun} of {} ({})", set.unit, human_bytes(set.bytes)));
            }
        }
        let generation = report.generation.get();
        let kept = report.kept;
        match report.outcome {
            Outcome::NothingDue if self.verbosity == Verbosity::Summary => self.status("Clean", &format!("{profile}: nothing to collect ({kept} artifacts, generation {generation})")),
            Outcome::NothingDue => {}
            Outcome::Adopting => self.status("Adopted", &format!("{} artifacts in {profile}; nothing is removed until a build through `kache cargo-gc run` starts a generation", report.adopted)),
            Outcome::CargoBusy => self.status("Skipped", &format!("collecting {what} in {profile}: Cargo held its build-directory lock for {}s", self.lock_timeout.as_secs_f64())),
            Outcome::NoCargoLock => self.status("Skipped", &format!("collecting {what} in {profile}: it has no Cargo lock file to hold")),
            Outcome::Planned => self.status("Would collect", &format!("{what} in {profile} (keeping {kept}, generation {generation})")),
            Outcome::Removed => self.status("Collected", &format!("{what} in {profile}")),
            Outcome::Interrupted if report.removals.is_empty() && report.superseded.is_empty() => self.status("Interrupted", &format!("nothing removed in {profile}")),
            Outcome::Interrupted => self.status("Interrupted", &format!("collected {what} in {profile}")),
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
                Outcome::NoCargoLock => "skipped_no_cargo_lock",
                Outcome::Interrupted => "interrupted",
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

    #[test]
    fn removals_are_described_by_kind() {
        assert_eq!(describe(1, 0, 0, 1024), "1 stale unit, 1.0KiB");
        assert_eq!(describe(3, 2, 0, 0), "3 stale units and 2 incremental caches, 0B");
        assert_eq!(describe(0, 0, 256, 1 << 20), "256 superseded object files, 1.0MiB");
        assert_eq!(describe(3, 1, 1, 0), "3 stale units, 1 incremental cache and 1 superseded object file, 0B");
    }
}
