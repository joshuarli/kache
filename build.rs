//! Compiles the build-script launcher (`launcher/build_script.rs`) for the
//! target kache is being built for. `src/build_script.rs` embeds the binary and
//! installs a copy wherever Cargo expects a build script it caches.

use std::path::{Path, PathBuf};

#[path = "launcher/compile.rs"]
mod launcher;

const SOURCE: &str = "launcher/build_script.rs";

fn main() {
    println!("cargo:rerun-if-changed={SOURCE}");
    println!("cargo:rerun-if-changed=launcher/compile.rs");
    let out =
        PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("build-script-launcher");
    // Launchers are installed on Unix only; elsewhere nothing reads the bytes.
    if std::env::var_os("CARGO_CFG_UNIX").is_none() {
        std::fs::write(&out, b"").expect("writing the empty launcher");
        return;
    }

    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let target = std::env::var("TARGET").expect("TARGET");
    let link_options = launcher::link_options(
        std::env::var_os("RUSTC_LINKER"),
        &std::env::var("CARGO_ENCODED_RUSTFLAGS").unwrap_or_default(),
        target_is_glibc(),
    );

    let result = launcher::build(&rustc, &target, Path::new(SOURCE), &out, &link_options)
        .expect("running rustc for the build-script launcher");
    assert!(
        result.status.success(),
        "compiling {SOURCE} for {target} failed: {}\n{}",
        result.status,
        String::from_utf8_lossy(&result.stderr)
    );
}

/// Whether Cargo is building for a glibc Linux target.
fn target_is_glibc() -> bool {
    let cfg = |name: &str| std::env::var(name).unwrap_or_default();
    cfg("CARGO_CFG_TARGET_OS") == "linux" && cfg("CARGO_CFG_TARGET_ENV") == "gnu"
}
