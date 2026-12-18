use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};

/// Tell the user, once per process, that the daemon did not answer and later
/// compiles skip it for a while.
pub fn warn_unresponsive_daemon() {
    warn_daemon_fallback("the daemon did not answer; later compiles skip it for a short while");
}

/// Tell the user, once per process, that this compile runs locally because the
/// daemon could not take it.
pub fn warn_daemon_fallback(reason: &str) {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        let _ = writeln!(
            std::io::stderr().lock(),
            "kache: warning: daemon handoff failed; using local compiler execution: {}",
            reason.replace(['\r', '\n'], " ")
        );
    }
}
