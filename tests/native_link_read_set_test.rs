//! A native Linux link whose libc the host probe cannot name is keyed by
//! the files the link reads (KACH-84).
//!
//! Chromium links its host Rust through `rust-host-linker`, a shell script
//! that runs clang with `--sysroot` and `-L` for a glibc sysroot, on a musl
//! builder whose `getconf`/`ldd` cannot identify a gnu libc. Each test here
//! builds such a sysroot from the host's own C library: its library
//! directory mirrored by symlinks, with `libc.so` replaced by the GNU ld
//! script `GROUP ( libfoo_real.so kache_host_libc.so )`, where
//! `libfoo_real.so` is a shared object built by the test and
//! `kache_host_libc.so` is the host libc. A wrapper linker adds `--sysroot`
//! and `-L` for it, and `getconf`/`ldd` shims fail the probe the way a musl
//! host fails it for a gnu target.

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

mod common;
use common::{hermetic_command, isolated_config_path, kache_binary};

fn rustc_path() -> String {
    std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string())
}

fn program_on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
}

fn write_executable(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn quoted(path: &Path) -> String {
    let text = path.to_str().expect("fixture paths are UTF-8");
    assert!(!text.contains('\''), "fixture path {text} needs no shell quoting");
    format!("'{text}'")
}

/// The C driver and linker a fixture links through.
#[derive(Clone, Copy, Debug)]
enum Toolchain {
    /// `cc`, or else `gcc`, as the host has it, with its default linker.
    HostCc,
    /// clang with lld, as Chromium links.
    ClangLld,
}

impl Toolchain {
    fn drivers(self) -> Vec<PathBuf> {
        let names: &[&str] = match self {
            Self::HostCc => &["cc", "gcc"],
            Self::ClangLld => &["clang"],
        };
        names.iter().filter_map(|name| program_on_path(name)).collect()
    }

    fn driver_flags(self) -> &'static [&'static str] {
        match self {
            Self::HostCc => &[],
            Self::ClangLld => &["-fuse-ld=lld"],
        }
    }
}

/// The host's own `libc.so`, as `driver` places it, in its resolved
/// directory.
fn host_libc(driver: &Path) -> Option<PathBuf> {
    let output = Command::new(driver)
        .arg("-print-file-name=libc.so")
        .output()
        .ok()?;
    let placed = PathBuf::from(String::from_utf8(output.stdout).ok()?.trim());
    if !output.status.success() || !placed.is_absolute() {
        return None;
    }
    let dir = std::fs::canonicalize(placed.parent()?).ok()?;
    let libc = dir.join("libc.so");
    libc.is_file().then_some(libc)
}

/// Mirror `dir` at the same path under `sysroot`, one symlink per entry,
/// without the names in `except`.
fn mirror(dir: &Path, sysroot: &Path, except: &[&str]) -> PathBuf {
    let mirrored = sysroot.join(dir.strip_prefix("/").unwrap());
    std::fs::create_dir_all(&mirrored).unwrap();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let name = entry.file_name();
        if except.iter().any(|skipped| name == *skipped) {
            continue;
        }
        let link = mirrored.join(&name);
        if std::fs::symlink_metadata(&link).is_err() {
            std::os::unix::fs::symlink(entry.path(), link).unwrap();
        }
    }
    mirrored
}

/// The host libc for the fixture script to name relative to its own
/// directory: a link to it when it is an ELF object, or its GNU ld script
/// with every absolute path replaced by a link beside it. An absolute name
/// in a script under the sysroot would be looked up inside the sysroot.
fn place_host_libc(host_libc: &Path, libdir: &Path) {
    let bytes = std::fs::read(host_libc).unwrap();
    let placed = libdir.join("kache_host_libc.so");
    if bytes.starts_with(b"\x7fELF") {
        std::os::unix::fs::symlink(std::fs::canonicalize(host_libc).unwrap(), placed).unwrap();
        return;
    }
    let script = String::from_utf8(bytes).expect("the host libc.so script is text");
    let mut rewritten = String::new();
    let mut rest = script.as_str();
    let mut links = 0;
    while let Some(start) = rest.find('/') {
        let (mut before, from) = rest.split_at(start);
        if let Some(unprefixed) = before.strip_suffix('=')
            && unprefixed.chars().next_back().is_none_or(|c| c.is_whitespace() || c == '(')
        {
            before = unprefixed;
        }
        rewritten.push_str(before);
        let starts_word = before
            .chars()
            .next_back()
            .is_none_or(|c| c.is_whitespace() || c == '(');
        if !starts_word || from.starts_with("/*") {
            let end = if from.starts_with("/*") { 2 } else { 1 };
            rewritten.push_str(&from[..end]);
            rest = &from[end..];
            continue;
        }
        let end = from
            .find(|c: char| c.is_whitespace() || c == ')')
            .unwrap_or(from.len());
        let target = Path::new(&from[..end]);
        let name = format!(
            "kache_host_{links}_{}",
            target.file_name().unwrap().to_str().unwrap()
        );
        std::os::unix::fs::symlink(target, libdir.join(&name)).unwrap();
        links += 1;
        rewritten.push_str(&name);
        rest = &from[end..];
    }
    rewritten.push_str(rest);
    std::fs::write(placed, rewritten).unwrap();
}

struct Fixture {
    _daemon: common::DaemonGuard,
    root: TempDir,
    cache: PathBuf,
    toolchain: Toolchain,
    driver: PathBuf,
    sysroot: PathBuf,
    libdir: PathBuf,
    wrapper: PathBuf,
    shims: PathBuf,
    rustc: PathBuf,
}

impl Fixture {
    /// `None` when the host has no such toolchain, or it cannot link a
    /// shared object against the fixture.
    fn new(toolchain: Toolchain) -> Option<Self> {
        toolchain
            .drivers()
            .into_iter()
            .find_map(|driver| Self::with_driver(toolchain, driver))
    }

    fn with_driver(toolchain: Toolchain, driver: PathBuf) -> Option<Self> {
        let Some(host_libc) = host_libc(&driver) else {
            eprintln!("skipping {toolchain:?}: {} places no libc.so", driver.display());
            return None;
        };
        let root = TempDir::new().unwrap();
        let cache = root.path().join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::create_dir_all(root.path().join("out")).unwrap();
        let sysroot = root.path().join("sysroot");
        let host_dir = host_libc.parent().unwrap();
        let libdir = mirror(host_dir, &sysroot, &["libc.so", "libc.so.6"]);
        for gcc in ["/usr/lib/gcc", "/usr/lib64/gcc"] {
            let gcc = Path::new(gcc);
            let mirrored = sysroot.join(gcc.strip_prefix("/").unwrap());
            if gcc.is_dir() && std::fs::symlink_metadata(&mirrored).is_err() {
                std::fs::create_dir_all(mirrored.parent().unwrap()).unwrap();
                std::os::unix::fs::symlink(gcc, mirrored).unwrap();
            }
        }
        place_host_libc(&host_libc, &libdir);
        std::fs::write(libdir.join("libc.so"), "GROUP ( libfoo_real.so kache_host_libc.so )\n")
            .unwrap();
        let wrapper = root.path().join("rust-host-linker");
        write_executable(
            &wrapper,
            &format!(
                "#!/bin/sh\nexec {} {}--sysroot={} -L{} \"$@\"\n",
                quoted(&driver),
                toolchain
                    .driver_flags()
                    .iter()
                    .map(|flag| format!("{flag} "))
                    .collect::<String>(),
                quoted(&sysroot),
                quoted(&libdir),
            ),
        );
        let shims = root.path().join("shims");
        std::fs::create_dir_all(&shims).unwrap();
        for probe in ["getconf", "ldd"] {
            write_executable(&shims.join(probe), "#!/bin/sh\nexit 1\n");
        }
        std::fs::write(
            root.path().join("main.rs"),
            "fn main() { println!(\"linked through the fixture\"); }\n",
        )
        .unwrap();
        std::fs::write(
            isolated_config_path(&cache),
            format!(
                "[cache]\nlocal_only = true\nignore_env = true\ncache_executables = true\nlocal_store = {}\nruntime_dir = {}\n",
                common::toml_basic(&cache.to_string_lossy()),
                common::toml_basic(&cache.to_string_lossy()),
            ),
        )
        .unwrap();
        let fixture = Self {
            _daemon: common::DaemonGuard::new(kache_binary(), &cache),
            root,
            cache,
            toolchain,
            driver,
            sysroot,
            libdir,
            wrapper,
            shims,
            rustc: PathBuf::from(rustc_path()),
        };
        fixture.write_decoy("decoy one");
        if let Err(error) = fixture.rebuild_real_libc("first") {
            eprintln!("skipping {toolchain:?}: {error}");
            return None;
        }
        if let Err(error) = fixture.links_through_fixture_libc() {
            eprintln!("skipping {} for {toolchain:?}: {error}", fixture.driver.display());
            return None;
        }
        Some(fixture)
    }

    /// Does a C link through the wrapper read the fixture `libc.so`? A
    /// driver that searches its own library directories ahead of `-L`, as
    /// a clang with a bundled musl does, never reads it.
    fn links_through_fixture_libc(&self) -> Result<(), String> {
        let source = self.root.path().join("probe_main.c");
        std::fs::write(&source, "int main(void) { return 0; }\n").unwrap();
        let output = Command::new(&self.wrapper)
            .arg("-Wl,-t")
            .arg("-o")
            .arg(self.root.path().join("probe_main"))
            .arg(&source)
            .output()
            .unwrap();
        let trace = String::from_utf8_lossy(&output.stdout);
        let expected = self.libdir.join("libfoo_real.so");
        if output.status.success()
            && trace.lines().any(|line| {
                std::fs::canonicalize(line.trim()).ok() == std::fs::canonicalize(&expected).ok()
            })
        {
            Ok(())
        } else {
            Err(format!(
                "a link through the wrapper does not read {}:\n{trace}{}",
                expected.display(),
                String::from_utf8_lossy(&output.stderr)
            ))
        }
    }

    /// Build `libfoo_real.so`, the file the fixture `libc.so` names, with
    /// `marker` in its bytes.
    fn rebuild_real_libc(&self, marker: &str) -> Result<(), String> {
        let source = self.root.path().join("foo_real.c");
        std::fs::write(
            &source,
            format!("const char *kache_fixture_libc(void) {{ return \"{marker}\"; }}\n"),
        )
        .unwrap();
        let output = Command::new(&self.driver)
            .args(self.toolchain.driver_flags())
            .args(["-shared", "-fPIC", "-o"])
            .arg(self.libdir.join("libfoo_real.so"))
            .arg(&source)
            .output()
            .unwrap();
        if output.status.success() {
            Ok(())
        } else {
            Err(format!(
                "{} cannot build a shared object: {}",
                self.driver.display(),
                String::from_utf8_lossy(&output.stderr)
            ))
        }
    }

    /// A `libc.so.6` in the sysroot that the fixture script does not name.
    fn write_decoy(&self, text: &str) {
        std::fs::write(self.libdir.join("libc.so.6"), text).unwrap();
    }

    fn rustc(&self) -> Output {
        self.rustc_with(&self.wrapper)
    }

    fn rustc_with(&self, linker: &Path) -> Output {
        let mut args = vec![
            "--crate-name".to_string(),
            "fixture".to_string(),
            "--crate-type".to_string(),
            "bin".to_string(),
            "--edition".to_string(),
            "2021".to_string(),
            "main.rs".to_string(),
            "-o".to_string(),
            "out/fixture".to_string(),
            format!("-Clinker={}", linker.display()),
        ];
        if host_is_musl() {
            args.push("-Ctarget-feature=-crt-static".to_string());
        }
        let path = std::env::join_paths(
            std::iter::once(self.shims.clone())
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())),
        )
        .unwrap();
        hermetic_command(kache_binary(), &self.cache, Some(&isolated_config_path(&self.cache)))
            .arg(&self.rustc)
            .args(&args)
            .current_dir(self.root.path())
            .env("PATH", path)
            .env("KACHE_LOG", "kache=debug")
            .env_remove("KACHE_DISABLED")
            .env_remove("KACHE_NAMESPACE")
            .env_remove("KACHE_BASE_DIR")
            .env_remove("KACHE_FAMILY_PROBE_ACTIVE")
            .output()
            .expect("running kache rustc")
    }

    fn build(&self) -> Output {
        let output = self.rustc();
        assert!(
            output.status.success(),
            "kache rustc failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let ran = Command::new(self.root.path().join("out/fixture"))
            .output()
            .expect("running the linked fixture");
        assert_eq!(
            String::from_utf8_lossy(&ran.stdout),
            "linked through the fixture\n",
            "the linked output must run"
        );
        output
    }

    /// `(result, skip_reason)` of each event, oldest first.
    fn events(&self) -> Vec<(String, String)> {
        let text = std::fs::read_to_string(self.cache.join("events.jsonl")).unwrap_or_default();
        text.lines()
            .filter_map(|line| deser_json::from_str::<deser_value::Value>(line).ok())
            .map(|event| {
                (
                    event["result"].as_str().unwrap_or_default().to_string(),
                    event["skip_reason"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect()
    }

    fn results(&self) -> Vec<String> {
        self.events().into_iter().map(|(result, _)| result).collect()
    }

    /// Link as Chromium's host Rust does: a rustc whose host is a gnu
    /// target. On a musl host that rustc is a shim reporting the gnu host,
    /// and the real `getconf` and `ldd` answer for musl; on a gnu host the
    /// probe shims stay.
    fn linking_as_gnu_host(mut self) -> Self {
        if host_is_musl() {
            std::fs::remove_dir_all(&self.shims).unwrap();
            std::fs::create_dir_all(&self.shims).unwrap();
            let shim = self.root.path().join("gnu-host").join("rustc");
            std::fs::create_dir_all(shim.parent().unwrap()).unwrap();
            write_executable(
                &shim,
                &format!(
                    "#!/bin/sh\ncase \"$*\" in\n  -vV|'--version --verbose')\n    {} -vV | sed '/^host:/s/musl[a-z0-9]*$/gnu/'\n    exit ;;\nesac\nexec {} \"$@\"\n",
                    quoted(&self.rustc),
                    quoted(&self.rustc)
                ),
            );
            self.rustc = shim;
        }
        self
    }
}

fn host_is_musl() -> bool {
    let output = Command::new(rustc_path()).arg("-vV").output().unwrap();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line| line.starts_with("host:") && line.contains("musl"))
}

fn fixture(toolchain: Toolchain) -> Option<Fixture> {
    let fixture = Fixture::new(toolchain);
    if fixture.is_none() {
        assert!(
            !matches!(toolchain, Toolchain::HostCc),
            "every host that builds kache links through cc"
        );
    }
    fixture
}

/// The acceptance case: the probe fails, the link misses, then it hits.
fn misses_then_hits(fixture: &Fixture) {
    let first = fixture.build();
    assert_eq!(
        fixture.results(),
        ["miss"],
        "the first link must be stored, not passed through:\n{}",
        String::from_utf8_lossy(&first.stderr)
    );
    misses_then_hits_after(fixture, &["miss"]);
}

/// After the links whose results are `earlier`, the next one hits.
fn misses_then_hits_after(fixture: &Fixture, earlier: &[&str]) {
    assert_eq!(fixture.results(), earlier, "the first link must be stored, not passed through");
    let next = fixture.build();
    let mut expected = earlier.to_vec();
    expected.push("local_hit");
    assert_eq!(
        fixture.results(),
        expected,
        "the next link must hit:\n{}",
        String::from_utf8_lossy(&next.stderr)
    );
}

/// The file the `libc.so` script names, and then the script itself, change.
fn a_changed_libc_misses(fixture: &Fixture) {
    misses_then_hits(fixture);
    fixture.rebuild_real_libc("second").unwrap();
    fixture.build();
    assert_eq!(
        fixture.results(),
        ["miss", "local_hit", "miss"],
        "a change to the file the libc.so script names must miss"
    );
    fixture.build();
    assert_eq!(fixture.results().last().map(String::as_str), Some("local_hit"));
    std::fs::write(
        fixture.libdir.join("libc.so"),
        "/* edited */\nGROUP ( libfoo_real.so kache_host_libc.so )\n",
    )
    .unwrap();
    fixture.build();
    assert_eq!(
        fixture.results(),
        ["miss", "local_hit", "miss", "local_hit", "miss"],
        "a change to the libc.so script itself must miss"
    );
}

/// A `libc.so.6` the driver places but the link never opens.
fn an_unread_libc_so_6_changes_nothing(fixture: &Fixture) {
    let placed = Command::new(&fixture.wrapper)
        .arg("-print-file-name=libc.so.6")
        .output()
        .unwrap();
    let placed = PathBuf::from(String::from_utf8_lossy(&placed.stdout).trim());
    if std::fs::canonicalize(&placed).ok() != std::fs::canonicalize(fixture.libdir.join("libc.so.6")).ok() {
        eprintln!(
            "note: {} places libc.so.6 at {}, not the decoy in {}",
            fixture.wrapper.display(),
            placed.display(),
            fixture.sysroot.display()
        );
    }
    misses_then_hits(fixture);
    fixture.write_decoy("decoy two, which no link reads");
    let after = fixture.build();
    assert_eq!(
        fixture.results(),
        ["miss", "local_hit", "local_hit"],
        "a libc.so.6 the link does not read must not change the key or the read set:\n{}",
        String::from_utf8_lossy(&after.stderr)
    );
}

#[test]
fn a_native_link_whose_libc_the_probe_cannot_name_misses_then_hits() {
    misses_then_hits(&fixture(Toolchain::HostCc).unwrap());
}

#[test]
fn a_change_to_the_libc_the_link_read_through_its_script_misses() {
    a_changed_libc_misses(&fixture(Toolchain::HostCc).unwrap());
}

#[test]
fn a_libc_so_6_the_link_does_not_read_does_not_affect_the_key() {
    an_unread_libc_so_6_changes_nothing(&fixture(Toolchain::HostCc).unwrap());
}

#[test]
fn clang_with_lld_keys_the_link_by_what_it_read() {
    let Some(fixture) = fixture(Toolchain::ClangLld) else {
        return;
    };
    a_changed_libc_misses(&fixture);
    let Some(fixture) = self::fixture(Toolchain::ClangLld) else {
        return;
    };
    an_unread_libc_so_6_changes_nothing(&fixture);
}

/// A linker that ignores the dependency file leaves the read set unknown:
/// the compile still succeeds, and nothing is stored.
#[test]
fn a_link_that_writes_no_dependency_file_is_not_stored() {
    let fixture = fixture(Toolchain::HostCc).unwrap();
    let silent = fixture.root.path().join("silent-linker");
    write_executable(
        &silent,
        &format!(
            "#!/bin/sh\nfor arg do\n  shift\n  case \"$arg\" in --dependency-file=*) arg=--dependency-file=/dev/null ;; esac\n  set -- \"$@\" \"$arg\"\ndone\nexec {} \"$@\"\n",
            quoted(&fixture.wrapper)
        ),
    );
    for _ in 0..2 {
        let output = fixture.rustc_with(&silent);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert!(fixture.root.path().join("out/fixture").is_file());
    }
    let events = fixture.events();
    assert_eq!(events.len(), 2, "{events:?}");
    for (result, reason) in &events {
        assert_eq!(result, "skipped", "{events:?}");
        assert!(reason.starts_with("link-read-set: "), "{events:?}");
    }
}

/// A linker that rejects `--dependency-file` fails the first link. The
/// compile runs again without it, succeeds as it would have, and is not
/// stored.
#[test]
fn a_linker_that_rejects_the_dependency_file_still_links() {
    let fixture = fixture(Toolchain::HostCc).unwrap();
    let old = fixture.root.path().join("old-linker");
    write_executable(
        &old,
        &format!(
            "#!/bin/sh\nfor arg do\n  case \"$arg\" in --dependency-file=*) echo \"ld: unrecognized option '$arg'\" >&2; exit 1 ;; esac\ndone\nexec {} \"$@\"\n",
            quoted(&fixture.wrapper)
        ),
    );
    let output = fixture.rustc_with(&old);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let ran = Command::new(fixture.root.path().join("out/fixture")).output().unwrap();
    assert!(ran.status.success());
    assert_eq!(
        fixture.events(),
        [(
            "skipped".to_string(),
            "link-read-set: the link failed with --dependency-file".to_string()
        )]
    );
}

/// The Chromium shape end to end: a gnu host rustc on a musl host, whose
/// probe fails the way CBC-05 recorded it, links through the wrapper and
/// misses, then hits.
#[test]
fn a_gnu_host_link_on_a_musl_host_misses_then_hits() {
    let fixture = fixture(Toolchain::HostCc).unwrap().linking_as_gnu_host();
    let first = fixture.build();
    assert!(
        String::from_utf8_lossy(&first.stderr)
            .contains("unable to identify native Linux gnu-libc (tried getconf/ldd)"),
        "the probe must fail as it does for Chromium:\n{}",
        String::from_utf8_lossy(&first.stderr)
    );
    misses_then_hits_after(&fixture, &["miss"]);
}

/// A file the link read that is rewritten while the compile runs may not be
/// what the link read, so the entry is not stored.
#[test]
fn a_libc_rewritten_during_the_link_is_not_stored() {
    let fixture = fixture(Toolchain::HostCc).unwrap();
    let real = fixture.libdir.join("libfoo_real.so");
    let racing = fixture.root.path().join("racing-linker");
    write_executable(
        &racing,
        &format!(
            "#!/bin/sh\ncp {real} {real}.new && mv {real}.new {real}\nexec {} \"$@\"\n",
            quoted(&fixture.wrapper),
            real = quoted(&real),
        ),
    );
    let output = fixture.rustc_with(&racing);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(
        fixture.events(),
        [(
            "skipped".to_string(),
            "link-read-set: a file the link read changed while it compiled".to_string()
        )]
    );
}
