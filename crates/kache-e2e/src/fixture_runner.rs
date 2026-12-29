//! Fixture scenario runner entrypoint.

use anyhow::{Context, Result};
use std::path::PathBuf;
use std::process::Command;

use crate::fixture;
use crate::result::{FixtureResult, RunResults, SkipReason, Status};
use crate::runner;
use crate::scenario::Selectors;

#[derive(Debug, Clone)]
pub struct FixtureRunConfig {
    pub kache: PathBuf,
    pub scenarios: PathBuf,
    pub out: PathBuf,
    pub only: Option<String>,
    pub select: Vec<String>,
    pub negative_control: bool,
    pub deny_missing_tools: bool,
}

pub fn run(config: FixtureRunConfig) -> Result<()> {
    let kache_path = config
        .kache
        .canonicalize()
        .with_context(|| format!("kache binary not found at {}", config.kache.display()))?;

    let kache_version_out = Command::new(&kache_path)
        .arg("--version")
        .output()
        .context("running `kache --version`")?;
    let kache_version = String::from_utf8_lossy(&kache_version_out.stdout)
        .trim()
        .to_string();

    eprintln!("=== kache fixture scenarios ===");
    eprintln!("Binary:  {}", kache_path.display());
    eprintln!("Version: {kache_version}");

    let scenarios_dir = config
        .scenarios
        .canonicalize()
        .with_context(|| format!("scenarios dir not found at {}", config.scenarios.display()))?;

    let fallback_path = {
        let exe = std::env::current_exe().context("locating the scenario runner binary")?;
        let dir = exe
            .parent()
            .context("scenario runner binary has no parent directory")?;
        dir.join("e2e-fallback")
    };

    let selectors = Selectors::parse_many(&config.select)?;
    let mut fixtures = fixture::discover(&scenarios_dir, &selectors, &kache_path, &fallback_path)?;

    if let Some(filter) = &config.only {
        fixtures.retain(|name, _| name.contains(filter.as_str()));
    }
    if fixtures.is_empty() {
        let only_filter = config
            .only
            .as_ref()
            .map(|f| format!(" (after --only `{f}` filter)"))
            .unwrap_or_default();
        let select_filter = if selectors.is_empty() {
            String::new()
        } else {
            format!(" (after --select {})", selectors.describe())
        };
        anyhow::bail!(
            "no fixture scenarios discovered under {}{}{}",
            scenarios_dir.display(),
            only_filter,
            select_filter
        );
    }
    eprintln!(
        "Fixtures: {}",
        fixtures.keys().cloned().collect::<Vec<_>>().join(", ")
    );
    eprintln!("Select:   {}", selectors.describe());
    if config.negative_control {
        // SAFETY: set once here, before the sequential fixture loop. The
        // harness is single-threaded at this point.
        unsafe { std::env::set_var("KACHE_DISABLED", "1") };
        eprintln!("Mode:     negative-control (KACHE_DISABLED=1 — non-exempt fixtures must fail)");
    }
    eprintln!();

    let mut fixture_results = Vec::new();
    let mut any_failed = false;
    let mut denied_missing_tools = false;
    for fixture in fixtures.values() {
        if !fixture.os.is_empty() && !os_supported(&fixture.os) {
            eprintln!(
                "=> {}: skipped — not supported on {} (os = {:?})",
                fixture.name,
                std::env::consts::OS,
                fixture.os
            );
            eprintln!();
            fixture_results.push(FixtureResult {
                name: fixture.name.clone(),
                status: Status::Skip,
                skip_reason: Some(SkipReason::UnsupportedOs {
                    current_os: std::env::consts::OS.to_string(),
                    supported_os: fixture.os.clone(),
                }),
                phases: Vec::new(),
            });
            continue;
        }
        let missing = missing_tools(&fixture.requires);
        if !missing.is_empty() {
            eprintln!(
                "=> {}: skipped — {} not on PATH",
                fixture.name,
                missing.join(", ")
            );
            eprintln!();
            fixture_results.push(FixtureResult {
                name: fixture.name.clone(),
                status: Status::Skip,
                skip_reason: Some(SkipReason::MissingTools {
                    tools: missing.clone(),
                }),
                phases: Vec::new(),
            });
            if config.deny_missing_tools {
                denied_missing_tools = true;
            }
            continue;
        }
        let result = runner::run_fixture(fixture, &kache_path)?;
        let passed = result.status == Status::Pass;
        if config.negative_control {
            let verdict = NegativeControl::judge(fixture.negative_control_exempt, passed);
            if !verdict.holds() {
                any_failed = true;
            }
            eprintln!(
                "=> {}: kache-disabled run {} [{}]",
                result.name,
                if passed { "PASSED" } else { "failed" },
                verdict.label(),
            );
        } else {
            if !passed {
                any_failed = true;
            }
            eprintln!("=> {}: {}", result.name, result.status);
        }
        eprintln!();
        fixture_results.push(result);
    }

    let results = RunResults {
        kache_binary: kache_path.display().to_string(),
        kache_version,
        platform: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        fixtures: fixture_results,
    };

    if let Some(parent) = config.out.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let json = deser_json::SerializerConfig::builder().pretty(deser_json::Indent::Spaces(2)).build().to_string(&results)?;
    std::fs::write(&config.out, &json)
        .with_context(|| format!("writing {}", config.out.display()))?;
    eprintln!("Results written to {}", config.out.display());

    let counts = SelectionCounts::of(&results.fixtures);
    let outcome = RunOutcome::decide(denied_missing_tools, any_failed, &counts);
    match outcome {
        RunOutcome::MissingTools => {
            eprintln!("FAIL: one or more supported fixtures are missing required tools");
        }
        RunOutcome::Failed => {
            eprintln!(
                "{}",
                if config.negative_control {
                    "FAIL: negative-control — a non-exempt fixture is vacuous or an exempt fixture broke (see above)"
                } else {
                    "FAIL: one or more fixtures failed"
                }
            );
        }
        RunOutcome::NothingVerified => {
            eprintln!(
                "FAIL: every selected fixture was skipped ({} skipped); nothing was verified",
                counts.skipped
            );
        }
        RunOutcome::Passed => {}
    }
    if let Some(code) = outcome.exit_code() {
        std::process::exit(code);
    }
    let SelectionCounts { executed, skipped } = counts;
    if config.negative_control {
        eprintln!(
            "PASS: negative-control — every executed non-exempt fixture is falsifiable ({executed} executed, {skipped} skipped)"
        );
    } else {
        eprintln!("PASS: all executed fixtures green ({executed} executed, {skipped} skipped)");
    }
    Ok(())
}

/// What a fixture's kache-disabled run says about it: a fixture that is
/// not exempt must fail without kache, or it asserts nothing about kache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NegativeControl {
    Exempt,
    Broken,
    Vacuous,
    Falsifiable,
}

impl NegativeControl {
    fn judge(exempt: bool, passed: bool) -> Self {
        match (exempt, passed) {
            (true, true) => NegativeControl::Exempt,
            (true, false) => NegativeControl::Broken,
            (false, true) => NegativeControl::Vacuous,
            (false, false) => NegativeControl::Falsifiable,
        }
    }

    fn holds(self) -> bool {
        matches!(self, NegativeControl::Exempt | NegativeControl::Falsifiable)
    }

    fn label(self) -> &'static str {
        match self {
            NegativeControl::Exempt => "exempt — cache-independent fixture may pass",
            NegativeControl::Broken => "BROKEN — exempt fixture should still pass",
            NegativeControl::Vacuous => "VACUOUS — test passes even with kache disabled",
            NegativeControl::Falsifiable => "falsifiable",
        }
    }
}

/// How a whole run ends, in the order the checks apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunOutcome {
    MissingTools,
    Failed,
    NothingVerified,
    Passed,
}

impl RunOutcome {
    fn decide(denied_missing_tools: bool, any_failed: bool, counts: &SelectionCounts) -> Self {
        if denied_missing_tools {
            RunOutcome::MissingTools
        } else if any_failed {
            RunOutcome::Failed
        } else if counts.executed == 0 {
            RunOutcome::NothingVerified
        } else {
            RunOutcome::Passed
        }
    }

    fn exit_code(self) -> Option<i32> {
        match self {
            RunOutcome::MissingTools => Some(2),
            RunOutcome::Failed | RunOutcome::NothingVerified => Some(1),
            RunOutcome::Passed => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct SelectionCounts {
    executed: usize,
    skipped: usize,
}

impl SelectionCounts {
    fn of(results: &[FixtureResult]) -> Self {
        let skipped = results.iter().filter(|r| r.status == Status::Skip).count();
        Self {
            executed: results.len() - skipped,
            skipped,
        }
    }
}

fn os_supported(tokens: &[String]) -> bool {
    let linux_libc = if cfg!(target_os = "linux") {
        Some(if cfg!(target_env = "musl") { "musl" } else { "gnu" })
    } else {
        None
    };
    tokens
        .iter()
        .any(|token| os_token_matches(token, std::env::consts::OS, linux_libc))
}

fn os_token_matches(token: &str, os: &str, linux_libc: Option<&str>) -> bool {
    match token {
        "glibc" => linux_libc == Some("gnu"),
        "musl" => linux_libc == Some("musl"),
        _ => token == os,
    }
}

fn missing_tools(tools: &[String]) -> Vec<String> {
    tools
        .iter()
        .filter(|tool| crate::bench_profile::native_executable_on_path(tool).is_none())
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{NegativeControl, RunOutcome, SelectionCounts, missing_tools, os_token_matches};
    use crate::result::{FixtureResult, Status};

    #[test]
    fn os_tokens_match_host_and_linux_libc() {
        assert!(os_token_matches("linux", "linux", Some("musl")));
        assert!(os_token_matches("macos", "macos", None));
        assert!(os_token_matches("glibc", "linux", Some("gnu")));
        assert!(os_token_matches("musl", "linux", Some("musl")));
        assert!(!os_token_matches("glibc", "linux", Some("musl")));
        assert!(!os_token_matches("musl", "linux", Some("gnu")));
        assert!(!os_token_matches("glibc", "macos", None));
        assert!(!os_token_matches("musl", "macos", None));
        assert!(!os_token_matches("macos", "linux", Some("gnu")));
    }

    fn result(status: Status) -> FixtureResult {
        FixtureResult {
            name: status.to_string(),
            status,
            skip_reason: None,
            phases: Vec::new(),
        }
    }

    #[test]
    fn selection_counts_separate_skips_from_executed_fixtures() {
        let all_skipped = SelectionCounts::of(&[result(Status::Skip), result(Status::Skip)]);
        assert_eq!(all_skipped, SelectionCounts { executed: 0, skipped: 2 });
        let mixed = SelectionCounts::of(&[result(Status::Pass), result(Status::Skip), result(Status::Fail)]);
        assert_eq!(mixed, SelectionCounts { executed: 2, skipped: 1 });
    }

    #[test]
    fn negative_control_truth_table() {
        let table = [
            (false, false, NegativeControl::Falsifiable, true),
            (false, true, NegativeControl::Vacuous, false),
            (true, true, NegativeControl::Exempt, true),
            (true, false, NegativeControl::Broken, false),
        ];
        for (exempt, passed, verdict, holds) in table {
            let judged = NegativeControl::judge(exempt, passed);
            assert_eq!(judged, verdict, "exempt={exempt} passed={passed}");
            assert_eq!(judged.holds(), holds, "{judged:?}");
        }
        assert!(NegativeControl::Vacuous.label().starts_with("VACUOUS"));
        assert!(NegativeControl::Broken.label().starts_with("BROKEN"));
    }

    #[test]
    fn run_outcome_orders_missing_tools_over_failures_over_nothing_verified() {
        let ran = SelectionCounts { executed: 1, skipped: 0 };
        let none = SelectionCounts { executed: 0, skipped: 3 };
        let cases = [
            (true, true, &none, RunOutcome::MissingTools, Some(2)),
            (true, false, &ran, RunOutcome::MissingTools, Some(2)),
            (false, true, &none, RunOutcome::Failed, Some(1)),
            (false, true, &ran, RunOutcome::Failed, Some(1)),
            (false, false, &none, RunOutcome::NothingVerified, Some(1)),
            (false, false, &ran, RunOutcome::Passed, None),
        ];
        for (denied, failed, counts, outcome, code) in cases {
            let decided = RunOutcome::decide(denied, failed, counts);
            assert_eq!(decided, outcome, "denied={denied} failed={failed} {counts:?}");
            assert_eq!(decided.exit_code(), code);
        }
    }

    #[test]
    fn cargo_requirement_is_detected_on_path() {
        let missing = missing_tools(&["cargo".to_string()]);

        assert!(
            missing.is_empty(),
            "cargo must be available during cargo test"
        );
    }
}
