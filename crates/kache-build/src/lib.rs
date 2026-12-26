//! Which sources a Kache binary was built from.
//!
//! Releases can share a version text, and a rebuilt checkout always does. The
//! daemon and its clients tell each other apart by this instead.
//!
//! It is a crate of its own because its build script runs again after every
//! edit, and the main one compiles a program.

/// A hash of the application's sources, in hex. Empty when the crate was built
/// without the rest of the workspace.
pub const SOURCES: &str = env!("KACHE_BUILD_SOURCES");

#[cfg(test)]
mod tests {
    #[test]
    fn a_workspace_build_knows_its_sources() {
        assert_eq!(super::SOURCES.len(), 16);
        assert!(super::SOURCES.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }
}
