//! End-to-end test harness for kache.
//!
//! Drives example projects through a fixed lifecycle (cold → warm → noop) and
//! asserts per-fixture contracts against kache's own JSON report. The harness
//! is the single source of truth for "kache works end-to-end" coverage; the
//! per-language bash scripts it replaces shipped per-language assertions in
//! shell, which made the contract opaque and impossible to extend without
//! growing more scripts.
//!
//! Each fixture scenario is self-contained: `scenario.toml` declares source,
//! env, commands, verification, tags, and per-phase assertions. The harness
//! owns the lifecycle; the TOML owns what the fixture is and what it expects.

pub mod assertions;
mod bench_host;
mod bench_otlp;
pub mod bench_profile;
pub mod bench_runner;
#[cfg(unix)]
pub mod cc_oracle;
#[cfg(unix)]
pub mod cc_oracle_cli;
#[cfg(unix)]
pub mod cc_bench;
#[cfg(unix)]
pub mod cc_bench_cli;
pub mod daemon;
mod disk_usage;
pub mod fixture;
pub mod fixture_runner;
pub mod phase;
pub mod report;
pub mod result;
pub mod runner;
pub mod scenario;
pub mod scenario_runner;
pub mod source;

/// `KACHE_LOG_FILE` value that records cache-key traces. kache's file sink
/// takes one level for every `kache` target (the last one named wins), so a
/// per-target filter such as `kache::cache_key=trace,kache=warn` would
/// resolve to `warn` and record no trace at all.
pub const KEY_TRACE_LOG_FILE: &str = "trace";

#[cfg(test)]
mod tests {
    #[test]
    fn the_key_trace_filter_enables_trace_records() {
        assert_eq!(
            kache_log::parse_level_filter(super::KEY_TRACE_LOG_FILE),
            Some(log::LevelFilter::Trace)
        );
    }
}
