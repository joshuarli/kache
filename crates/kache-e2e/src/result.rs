//! Result records — the JSON shape the harness writes to disk.
//!
//! The output file (`results.json`) is the harness's contract with the
//! outside world: CI artifacts, dashboards, and PR diff tooling all read
//! this. Field shapes are intentionally stable; new optional fields are
//! preferred over breaking renames.

use deser::Serialize;
use std::collections::HashMap;

use crate::assertions::AssertionCheck;
use crate::phase::Phase;

/// A phase or fixture outcome. The wire strings are `"pass"`, `"fail"` and
/// `"skip"`; a phase is only ever pass or fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[deser(rename_all = "lowercase")]
pub enum Status {
    Pass,
    Fail,
    Skip,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Pass => "pass",
            Status::Fail => "fail",
            Status::Skip => "skip",
        }
    }
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a [`PhaseResult`] reports on: a lifecycle [`Phase`], or the
/// kache-disabled reference build that precedes them. Serialized as the
/// phase's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhaseName {
    Lifecycle(Phase),
    Reference,
}

impl PhaseName {
    pub fn as_str(self) -> &'static str {
        match self {
            PhaseName::Lifecycle(phase) => phase.name(),
            PhaseName::Reference => "reference",
        }
    }
}

impl From<Phase> for PhaseName {
    fn from(phase: Phase) -> Self {
        PhaseName::Lifecycle(phase)
    }
}

impl Serialize for PhaseName {
    fn serialize<'a>(
        value: &'a Self,
        _state: &mut deser::State,
    ) -> Result<deser::ser::Emit<'a>, deser::Error> {
        Ok(deser::ser::Emit::Atom(deser::Atom::Str(
            value.as_str().into(),
        )))
    }
}

/// Top-level results document written to `--out`.
#[derive(Debug, Serialize)]
pub struct RunResults {
    /// Absolute path to the kache binary that was tested.
    pub kache_binary: String,
    /// `kache --version` output, captured once at startup.
    pub kache_version: String,
    /// Platform string, formatted as `Os-Arch` (e.g. `Darwin-arm64`).
    pub platform: String,
    /// Per-fixture results, in discovery order (alphabetical by name).
    pub fixtures: Vec<FixtureResult>,
}

#[derive(Debug, Serialize)]
pub struct FixtureResult {
    pub name: String,
    /// `pass` if every phase passed, `fail` otherwise, `skip` for a
    /// fixture that did not execute.
    pub status: Status,
    /// Why a fixture did not execute. Absent for pass/fail results.
    #[deser(skip_serializing_if = Option::is_none)]
    pub skip_reason: Option<SkipReason>,
    pub phases: Vec<PhaseResult>,
}

#[derive(Debug, Serialize)]
#[deser(tag = "kind", rename_all = "snake_case")]
pub enum SkipReason {
    UnsupportedOs {
        current_os: String,
        supported_os: Vec<String>,
    },
    MissingTools {
        tools: Vec<String>,
    },
}

#[derive(Debug, Serialize)]
pub struct PhaseResult {
    /// `"cold" | "warm" | "noop" | "relocate" | "relocate-noop" | "relocate-modified"`,
    /// or `"reference"` for the kache-disabled baseline build.
    pub phase: PhaseName,
    pub status: Status,
    /// Wall-clock seconds for the build step (last step in the phase).
    pub build_wall_s: u64,
    /// Build's exit code. Non-zero short-circuits the rest of the phase.
    pub build_exit_code: i32,
    /// Verify result, if `[verify]` was declared on the fixture.
    pub verify: Option<VerifyResult>,
    /// Full `kache report --format json` output for the fixture's
    /// isolated cache dir. Forwarded raw so downstream consumers can
    /// read fields the harness doesn't currently assert on.
    pub kache_report: deser_value::Value,
    /// Advisory numbers captured for trend/debugging. Warnings here do
    /// not affect `status`; only blocking assertions can fail a phase.
    pub measurements: Vec<Measurement>,
    /// One entry per assertion that was evaluated. Empty if the fixture
    /// declared no assertions for this phase.
    pub assertions: Vec<AssertionCheck>,
}

#[derive(Debug, Serialize)]
pub struct Measurement {
    pub name: String,
    pub value: deser_value::Value,
    #[deser(skip_serializing_if = Option::is_none)]
    pub unit: Option<String>,
    #[deser(skip_serializing_if = Option::is_none)]
    pub warning: Option<String>,
}

impl Measurement {
    pub fn number(name: &str, value: impl Into<deser_value::Value>, unit: Option<&str>) -> Self {
        Self {
            name: name.to_string(),
            value: value.into(),
            unit: unit.map(str::to_string),
            warning: None,
        }
    }

    pub fn with_warning(mut self, warning: Option<String>) -> Self {
        self.warning = warning;
        self
    }
}

#[derive(Debug, Serialize)]
pub struct VerifyResult {
    pub exit_code: i32,
    pub stdout: String,
    pub passed: bool,
    /// What failed, if anything (`"exit_code mismatch"`,
    /// `"missing substring: foo"`). Empty when `passed = true`.
    pub failure_reason: Option<String>,
}

/// Aggregate phase statuses into a fixture status.
pub fn fixture_status(phases: &[PhaseResult]) -> Status {
    if phases.iter().all(|p| p.status == Status::Pass) {
        Status::Pass
    } else {
        Status::Fail
    }
}

/// Helper for emitting the per-test-run env / metadata used when
/// constructing [`RunResults`]. Centralized here so the binary can stay
/// focused on orchestration.
pub fn collect_meta(kache_path: &std::path::Path) -> HashMap<&'static str, String> {
    let mut m = HashMap::new();
    m.insert("kache_binary", kache_path.display().to_string());
    m.insert(
        "platform",
        format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
    );
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phase(status: Status) -> PhaseResult {
        PhaseResult {
            phase: Phase::Cold.into(),
            status,
            build_wall_s: 0,
            build_exit_code: 0,
            verify: None,
            kache_report: deser_value::Value::from(0),
            measurements: Vec::new(),
            assertions: Vec::new(),
        }
    }

    #[test]
    fn a_fixture_passes_only_when_every_phase_passed() {
        use Status::{Fail, Pass, Skip};
        assert_eq!(fixture_status(&[phase(Pass), phase(Pass)]), Pass);
        assert_eq!(fixture_status(&[phase(Pass), phase(Fail)]), Fail);
        assert_eq!(fixture_status(&[phase(Fail), phase(Pass)]), Fail);
        assert_eq!(fixture_status(&[phase(Skip)]), Fail);
    }

    #[test]
    fn statuses_and_phase_names_serialize_as_their_documented_strings() {
        for (status, wire) in [
            (Status::Pass, "pass"),
            (Status::Fail, "fail"),
            (Status::Skip, "skip"),
        ] {
            assert_eq!(deser_json::to_string(&status).unwrap(), format!("\"{wire}\""));
            assert_eq!(status.to_string(), wire);
        }
        for phase in [
            Phase::Cold,
            Phase::WarmSameTree,
            Phase::Warm,
            Phase::Pull,
            Phase::Noop,
            Phase::Relocate,
            Phase::RelocateModified,
            Phase::RelocateNoop,
        ] {
            assert_eq!(
                deser_json::to_string(&PhaseName::from(phase)).unwrap(),
                format!("\"{}\"", phase.name())
            );
        }
        assert_eq!(
            deser_json::to_string(&PhaseName::Reference).unwrap(),
            "\"reference\""
        );
        let result = FixtureResult {
            name: "x".into(),
            status: Status::Skip,
            skip_reason: None,
            phases: vec![phase(Status::Pass)],
        };
        let json: deser_value::Value = deser_json::from_str(&deser_json::to_string(&result).unwrap()).unwrap();
        assert_eq!(json["status"], "skip");
        assert_eq!(json["phases"][0]["status"], "pass");
        assert_eq!(json["phases"][0]["phase"], "cold");
    }
}
