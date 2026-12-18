//! The helpers the integration tests share: a missing prerequisite skips
//! quietly on a developer machine and fails where CI forbids skipping, and a
//! process is judged running or gone the same way everywhere.

#![cfg(unix)]

mod common;

use common::{process_is_running, skip_if_host_limit, skip_unless_with, skips_denied, tool_runs};
use std::ffi::OsStr;

#[test]
fn an_available_prerequisite_never_skips() {
    assert!(!skip_unless_with(true, "cc", false));
    assert!(!skip_unless_with(true, "cc", true));
}

#[test]
fn a_missing_prerequisite_skips_unless_skips_are_denied() {
    assert!(skip_unless_with(false, "cc", false));
}

#[test]
fn a_denied_skip_fails_naming_the_prerequisite_and_the_switch() {
    let panic = std::panic::catch_unwind(|| skip_unless_with(false, "a C compiler", true))
        .expect_err("a denied skip must fail the test");
    let message = panic
        .downcast_ref::<String>()
        .cloned()
        .expect("a formatted assertion message");
    assert!(message.contains("a C compiler"), "{message}");
    assert!(message.contains(common::DENY_SKIPS_ENV), "{message}");
}

#[test]
fn only_a_non_empty_non_zero_setting_denies_skips() {
    assert!(!skips_denied(None));
    assert!(!skips_denied(Some(OsStr::new(""))));
    assert!(!skips_denied(Some(OsStr::new("0"))));
    assert!(skips_denied(Some(OsStr::new("1"))));
    assert!(skips_denied(Some(OsStr::new("true"))));
}

#[test]
fn a_host_limit_skips_only_when_limited_and_is_never_denied() {
    assert!(skip_if_host_limit(true, "running as root"));
    assert!(!skip_if_host_limit(false, "running as root"));
}

#[test]
fn tool_runs_distinguishes_a_working_tool_from_a_missing_one() {
    assert!(tool_runs("cargo"));
    assert!(!tool_runs("kache-test-no-such-tool"));
}

fn sleeper() -> std::process::Child {
    std::process::Command::new("sleep").arg("60").spawn().unwrap()
}

#[test]
fn a_live_process_runs_and_an_unreaped_zombie_does_not() {
    let mut child = sleeper();
    assert!(process_is_running(child.id()));
    assert!(process_is_running(std::process::id()));

    child.kill().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while process_is_running(child.id()) {
        assert!(
            std::time::Instant::now() < deadline,
            "a killed child that is not yet reaped must read as exited"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    child.wait().unwrap();
    assert!(!process_is_running(child.id()));
}

#[test]
fn force_kill_ends_a_process() {
    let mut child = sleeper();
    common::force_kill(child.id());
    let status = child.wait().unwrap();
    assert!(!status.success());
    assert!(!process_is_running(child.id()));
}
