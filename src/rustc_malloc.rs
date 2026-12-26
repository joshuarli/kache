//! Run rustc with jemalloc where the C library is musl.
//!
//! musl's allocator has one lock, and rustc's threads spend most of a large
//! optimized build waiting for it in the kernel. Rust's own rustc for musl
//! hosts brings no other allocator, but it is dynamically linked, so one can be
//! preloaded. On 16 cores, XSH's verification build took 2m38s with jemalloc and
//! was not done after seven minutes without it.
//!
//! What rustc writes does not depend on its allocator, so this is no part of any
//! cache key.

use std::path::Path;

const PRELOAD_VAR: &str = "LD_PRELOAD";

/// Where Alpine's `jemalloc` package puts it.
const LIBRARY: &str = "/usr/lib/libjemalloc.so.2";

#[cfg(target_arch = "x86_64")]
const MUSL_LOADER: &str = "/lib/ld-musl-x86_64.so.1";
#[cfg(not(target_arch = "x86_64"))]
const MUSL_LOADER: &str = "/lib/ld-musl-aarch64.so.1";

/// The variable to set for a rustc that this invocation starts. `None` on a host
/// without musl or jemalloc, and where the caller has set the variable, even to
/// nothing.
pub(crate) fn preload_env_for(
    env: &crate::invocation::InvocationEnv,
) -> Option<(&'static str, &'static str)> {
    preload(
        cfg!(target_os = "linux") && Path::new(MUSL_LOADER).exists(),
        Path::new(LIBRARY).exists(),
        env.var_os(PRELOAD_VAR).is_some(),
    )
}

fn preload(musl: bool, library: bool, chosen: bool) -> Option<(&'static str, &'static str)> {
    (musl && library && !chosen).then_some((PRELOAD_VAR, LIBRARY))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_musl_host_with_jemalloc_preloads_it_and_never_over_the_callers_choice() {
        assert_eq!(
            preload(true, true, false),
            Some(("LD_PRELOAD", "/usr/lib/libjemalloc.so.2"))
        );
        assert_eq!(preload(false, true, false), None);
        assert_eq!(preload(true, false, false), None);
        assert_eq!(preload(true, true, true), None);
    }
}
