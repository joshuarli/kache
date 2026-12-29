//! Build the launcher against the personality name emitted by this compiler.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;
use std::process::{Command, Output};

const PROBE: &str = r#"#![no_std]
#[unsafe(no_mangle)]
pub extern "C" fn kache_personality_probe(callback: extern "C-unwind" fn()) {
    callback();
}
"#;

/// Compile for the same target and link settings as the containing Kache.
pub(crate) fn build(
    rustc: &OsStr,
    target: &str,
    source: &Path,
    out: &Path,
    link_options: &[OsString],
) -> io::Result<Output> {
    let directory = out.parent().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "launcher output has no parent")
    })?;
    let probe = directory.join("launcher-personality-probe.rs");
    let ir = directory.join("launcher-personality-probe.ll");
    std::fs::write(&probe, PROBE)?;
    // An unwind-capable callback crossing a non-unwinding C boundary makes
    // rustc name its personality in the IR. No probe executable is linked or
    // run, so this also works when HOST and TARGET differ.
    let output = Command::new(rustc)
        .args(["--edition", "2024", "--crate-type", "lib"])
        .args(["--crate-name", "kache_personality_probe"])
        .args(["--target", target, "--emit=llvm-ir", "-Cpanic=unwind"])
        .args(link_options)
        .arg("-o")
        .arg(&ir)
        .arg(&probe)
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "probing the launcher personality for {target}: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    let ir = std::fs::read_to_string(ir)?;
    let symbol = personality_symbol(&ir).map_err(io::Error::other)?;
    let mut command = Command::new(rustc);
    command
        .args(["--edition", "2024", "--crate-type", "bin"])
        .args(["--crate-name", "kache_build_script_launcher"])
        .args(["--target", target])
        .args(["-Copt-level=s", "-Cpanic=abort", "-Ccodegen-units=1"])
        .args(["-Cdebuginfo=0", "-Cstrip=symbols"])
        .arg("--check-cfg=cfg(kache_mangled_personality)")
        .env("KACHE_LAUNCHER_PERSONALITY", symbol)
        .args(link_options)
        .arg("-o")
        .arg(out)
        .arg(source);
    if symbol != "rust_eh_personality" {
        command.arg("--cfg=kache_mangled_personality");
    }
    command.output()
}

/// The link options for the launcher: the target's linker, the `-C` options
/// of its rustflags that decide how a binary links, and, on glibc Linux, an
/// explicit libc.
///
/// The launcher's own `link(name = "c")` puts libc before the standard rlibs
/// on the link line. nixpkgs builds compiler_builtins' C code with a stack
/// protector, and on aarch64 glibc exports `__stack_chk_guard` from ld.so,
/// which the linker then cannot reach (NixOS/nixpkgs#561411). A std binary gets
/// libc again after its rlibs; this one needs it asked for.
/// `encoded_rustflags` is Cargo's `CARGO_ENCODED_RUSTFLAGS`.
pub(crate) fn link_options(
    linker: Option<OsString>,
    encoded_rustflags: &str,
    glibc_linux: bool,
) -> Vec<OsString> {
    let mut options = Vec::new();
    if let Some(linker) = linker {
        let mut flag = OsString::from("linker=");
        flag.push(linker);
        options.push("-C".into());
        options.push(flag);
    }
    options.extend(
        link_flags(encoded_rustflags.split('\x1f').filter(|flag| !flag.is_empty()))
            .into_iter()
            .map(OsString::from),
    );
    if glibc_linux {
        options.extend(["-C".into(), "link-arg=-lc".into()]);
    }
    options
}

/// The `-C` options from the target's rustflags that decide how a binary
/// links. Everything else (coverage instrumentation, lints, cfgs) is kache's
/// own business, not the launcher's.
fn link_flags<'a>(mut flags: impl Iterator<Item = &'a str>) -> Vec<String> {
    const LINK_OPTIONS: &[&str] = &[
        "linker",
        "linker-flavor",
        "link-arg",
        "link-args",
        "link-self-contained",
        "target-feature",
    ];
    let mut kept = Vec::new();
    while let Some(flag) = flags.next() {
        let option = match flag.strip_prefix("-C") {
            Some("") => match flags.next() {
                Some(option) => option,
                None => break,
            },
            Some(option) => option,
            None => continue,
        };
        let name = option.split_once('=').map_or(option, |(name, _)| name);
        if LINK_OPTIONS.contains(&name) {
            kept.push(format!("-C{option}"));
        }
    }
    kept
}

/// Read the actual function personality, ignoring declarations and strings.
/// The name is passed through without decoding or reproducing rustc's hash.
fn personality_symbol(ir: &str) -> Result<&str, &'static str> {
    let mut found = None;
    for line in ir.lines().filter(|line| line.starts_with("define ")) {
        let Some((_, rest)) = line.split_once(" personality ptr @") else {
            continue;
        };
        let symbol = rest.split_ascii_whitespace().next().unwrap_or_default();
        if !symbol.ends_with("rust_eh_personality")
            || !symbol
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return Err("rustc emitted an unsupported launcher personality");
        }
        if found.is_some_and(|previous| previous != symbol) {
            return Err("rustc emitted conflicting launcher personalities");
        }
        found = Some(symbol);
    }
    found.ok_or("rustc emitted no launcher personality; cannot select a safe export")
}

#[cfg(test)]
mod tests {
    use super::{link_options, personality_symbol};
    use std::ffi::OsString;

    fn strings(options: Vec<OsString>) -> Vec<String> {
        options
            .into_iter()
            .map(|option| option.into_string().unwrap())
            .collect()
    }

    #[test]
    fn only_link_deciding_rustflags_reach_the_launcher() {
        let encoded = [
            "-Cinstrument-coverage",
            "-Clinker-flavor=gcc",
            "--cfg=coverage",
            "-C",
            "link-arg=-fuse-ld=lld",
            "-Ccodegen-units=1",
            "-Clink-args=-Wl,--as-needed",
            "-C",
            "target-feature=+crt-static",
            "-Clink-self-contained=yes",
            "-Cembed-bitcode=no",
            "-Dwarnings",
            "-Clinker",
            "-C",
        ]
        .join("\x1f");
        assert_eq!(
            strings(link_options(None, &encoded, false)),
            [
                "-Clinker-flavor=gcc",
                "-Clink-arg=-fuse-ld=lld",
                "-Clink-args=-Wl,--as-needed",
                "-Ctarget-feature=+crt-static",
                "-Clink-self-contained=yes",
                "-Clinker",
            ],
            "split and joined spellings are kept, everything else dropped, a dangling -C ends the list"
        );
    }

    #[test]
    fn an_empty_or_separator_only_rustflags_string_adds_nothing() {
        assert!(link_options(None, "", false).is_empty());
        assert!(link_options(None, "\x1f\x1f", false).is_empty());
    }

    #[test]
    fn the_cargo_linker_comes_first_and_glibc_asks_for_libc_last() {
        assert_eq!(
            strings(link_options(
                Some("/opt/cc".into()),
                "-Clink-arg=-fuse-ld=lld",
                true
            )),
            [
                "-C",
                "linker=/opt/cc",
                "-Clink-arg=-fuse-ld=lld",
                "-C",
                "link-arg=-lc",
            ]
        );
        assert!(
            !strings(link_options(Some("/opt/cc".into()), "", false))
                .iter()
                .any(|option| option.contains("-lc")),
            "only glibc targets name libc explicitly"
        );
    }

    #[test]
    fn reads_legacy_and_distinct_compiler_names() {
        for symbol in [
            "rust_eh_personality",
            "_RNvCsFirstCompiler_7___rustc19rust_eh_personality",
            "_RNvCsAnotherCompiler_7___rustc19rust_eh_personality",
        ] {
            let ir = format!("define void @probe() personality ptr @{symbol} {{\n}}");
            assert_eq!(personality_symbol(&ir).unwrap(), symbol);
        }
    }

    #[test]
    fn declarations_do_not_choose_the_export() {
        assert!(personality_symbol("declare i32 @rust_eh_personality(...)").is_err());
        let ir = "declare i32 @wrong_rust_eh_personality(...)\n\
                  define void @probe() personality ptr @rust_eh_personality {\n}";
        assert_eq!(personality_symbol(ir).unwrap(), "rust_eh_personality");
    }

    #[test]
    fn refuses_missing_unsupported_or_conflicting_personalities() {
        for ir in [
            "define void @probe() {\n}",
            "define void @probe() personality ptr @other_personality {\n}",
            "define void @probe() personality ptr @\"quoted_rust_eh_personality\" {\n}",
            "define void @a() personality ptr @rust_eh_personality {\n}\n\
             define void @b() personality ptr @different_rust_eh_personality {\n}",
        ] {
            assert!(personality_symbol(ir).is_err(), "{ir}");
        }
    }
}
