//! The skip helpers the integration tests share: a missing prerequisite
//! skips quietly on a developer machine and fails where CI forbids skipping.

mod common;

use common::{skip_if_host_limit, skip_unless_with, skips_denied, tool_runs};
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
