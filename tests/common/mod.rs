//! Shared bootstrap for the integration tests that drive the real `kache`
//! binary as a compiler wrapper.
//!
//! These tests can't use `CARGO_BIN_EXE_kache`: the binary under test has to be
//! built with no configured `rustc-wrapper`, so a developer dogfooding kache
//! (or a broken wrapper being debugged) can't influence it. That means a second
//! cargo build into its own target dir.
//!
//! That target dir is ~2 GB, so it is **one stable directory shared by every
//! test binary**, not one per process (#599). Keying it on the PID meant every
//! `cargo test` run left another 2 GB behind per suite, which filled a 926 GB
//! disk twice; the resulting ENOSPC then surfaced as `kache build failed` and
//! `Once instance has previously been poisoned`, reading like a cache-key
//! regression rather than an infrastructure problem.
//!
//! It lives under the workspace target dir so `cargo clean` reclaims it, it is
//! already gitignored, and concurrent suites reuse the same build instead of
//! each doing their own (cargo's build-dir lock serializes them).

// Every test binary compiles its own copy of this module and uses a subset of it.
#![allow(dead_code)]

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// `<target>/kache-test-bootstrap`, derived from the running test binary.
///
/// Cargo 1.99 and earlier place it at `<target>/<profile>/deps/<test-bin>`.
/// Cargo 1.100 places it at `<target>/<profile>/build/<pkg>/<hash>/out/<test-bin>`.
/// The profile directory is the nearest ancestor that holds `deps` or `build`.
fn bootstrap_target_dir() -> PathBuf {
    let exe = std::env::current_exe().expect("test binary path");
    let profile = exe
        .ancestors()
        .skip(1)
        .find(|dir| dir.join("deps").is_dir() || dir.join("build").is_dir())
        .expect("test binary is not under a Cargo profile directory");
    profile
        .parent()
        .expect("Cargo profile directory has a parent")
        .join("kache-test-bootstrap")
}

/// Files and `.dSYM` bundles Cargo wrote for units in `profile`
/// (`<target>/debug`): legacy `deps` and `examples`, each per-unit `out`,
/// and bundles sitting next to an uplifted binary.
pub fn profile_artifacts(profile: &Path) -> Vec<PathBuf> {
    let mut artifacts = Vec::new();
    push_artifacts(profile, &mut artifacts);
    for name in ["deps", "examples"] {
        push_artifacts(&profile.join(name), &mut artifacts);
    }
    let Ok(packages) = std::fs::read_dir(profile.join("build")) else {
        return artifacts;
    };
    for package in packages.flatten() {
        let path = package.path();
        if !path.is_dir() {
            continue;
        }
        let Ok(children) = std::fs::read_dir(&path) else {
            continue;
        };
        for child in children.flatten() {
            let name = child.file_name();
            let name = name.to_string_lossy();
            if is_cargo_unit_hash(&name) {
                push_artifacts(&child.path().join("out"), &mut artifacts);
            }
        }
    }
    artifacts
}

fn is_cargo_unit_hash(hash: &str) -> bool {
    hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Drop `package`'s fingerprints so the next build cannot be Fresh.
pub fn clear_package_fingerprints(profile: &Path, package: &str) {
    let legacy = profile.join(".fingerprint");
    if let Ok(entries) = std::fs::read_dir(&legacy) {
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(&format!("{package}-"))
            {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
    let package_dir = profile.join("build").join(package);
    let Ok(units) = std::fs::read_dir(&package_dir) else {
        return;
    };
    for unit in units.flatten() {
        let _ = std::fs::remove_dir_all(unit.path().join("fingerprint"));
    }
}

/// Every unit `out` directory under `profile`, legacy `<pkg>-<hash>/out` and
/// per-unit `<pkg>/<hash>/out`.
pub fn unit_out_dirs(profile: &Path) -> Vec<PathBuf> {
    let mut outs = Vec::new();
    let Ok(entries) = std::fs::read_dir(profile.join("build")) else {
        return outs;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let direct = path.join("out");
        if direct.is_dir() {
            outs.push(direct);
        }
        let Ok(children) = std::fs::read_dir(&path) else {
            continue;
        };
        for child in children.flatten() {
            if is_cargo_unit_hash(&child.file_name().to_string_lossy()) {
                let nested = child.path().join("out");
                if nested.is_dir() {
                    outs.push(nested);
                }
            }
        }
    }
    outs
}

fn push_artifacts(dir: &Path, artifacts: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let bundle = path.extension().is_some_and(|ext| ext == "dSYM");
        if path.is_file() || bundle {
            artifacts.push(path);
        }
    }
}

/// `KACHE_TEST_USE_CARGO_BIN_EXE=1` skips the bootstrap build and uses the
/// `kache` binary the outer cargo already built for these tests. Only a caller
/// that knows the outer build ran with no `rustc-wrapper` may set it (CI does,
/// with `RUSTC_WRAPPER=""`); the second build is otherwise the guarantee.
fn reuse_outer_build() -> bool {
    std::env::var_os("KACHE_TEST_USE_CARGO_BIN_EXE").is_some_and(|value| value == "1")
}

/// The bootstrap result, shared by every test in this binary.
///
/// Holds `Err(message)` rather than panicking inside the initializer: a panic
/// there leaves the lock poisoned, so every later test reports "previously
/// poisoned" instead of the real cause. Here each test gets the actual cargo
/// failure — including its stderr, which is where `No space left on device`
/// shows up.
static KACHE_BIN: OnceLock<Result<PathBuf, String>> = OnceLock::new();
static KACHE_ENGINE_BIN: OnceLock<Result<PathBuf, String>> = OnceLock::new();

/// A TOML basic string, with quotes and backslashes escaped.
pub fn toml_basic(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '\\' | '"' => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Builds the `kache` binary under test if it isn't built yet.
pub fn build_kache() {
    let _ = kache_binary();
}

/// Path to the `kache` binary under test, building it on first call.
pub fn kache_binary() -> PathBuf {
    match KACHE_BIN.get_or_init(bootstrap_kache) {
        Ok(path) => path.clone(),
        Err(message) => panic!("{message}"),
    }
}

pub fn kache_engine_binary() -> PathBuf {
    match KACHE_ENGINE_BIN.get_or_init(bootstrap_kache_engine) {
        Ok(path) => path.clone(),
        Err(message) => panic!("{message}"),
    }
}

pub fn resolve_kache_binary_with(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(path) = explicit {
        if !path.is_file() {
            return Err(format!(
                "KACHE_TEST_BINARY set to {} but file does not exist",
                path.display()
            ));
        }
        return Ok(path.to_path_buf());
    }
    if reuse_outer_build() {
        return Ok(PathBuf::from(env!("CARGO_BIN_EXE_kache")));
    }
    bootstrap_kache_build()
}

pub fn resolve_kache_engine_binary_with(kache: &Path, explicit: bool) -> Result<PathBuf, String> {
    let engine = kache.with_file_name(format!("kache-engine{}", std::env::consts::EXE_SUFFIX));
    if engine.is_file() {
        return Ok(engine);
    }
    if explicit {
        return Err(format!(
            "kache-engine companion at {} does not exist",
            engine.display()
        ));
    }
    Ok(PathBuf::from(env!("CARGO_BIN_EXE_kache-engine")))
}

fn bootstrap_kache() -> Result<PathBuf, String> {
    resolve_kache_binary_with(std::env::var_os("KACHE_TEST_BINARY").as_deref().map(Path::new))
}

fn bootstrap_kache_engine() -> Result<PathBuf, String> {
    resolve_kache_engine_binary_with(
        &kache_binary(),
        std::env::var_os("KACHE_TEST_BINARY").is_some(),
    )
}

fn bootstrap_kache_build() -> Result<PathBuf, String> {
    let target_dir = bootstrap_target_dir();
    let output = std::process::Command::new(env!("CARGO"))
        .env("PATH", path_without_cargo_shims())
        .args([
            "build",
            "--bin",
            "kache",
            "--bin",
            "kache-engine",
            "--target-dir",
            target_dir.to_str().expect("bootstrap target dir is utf-8"),
            "--config",
            "build.rustc-wrapper=\"\"",
        ])
        .env_remove("RUSTC_WRAPPER")
        .env_remove("CARGO_BUILD_RUSTC_WRAPPER")
        .output()
        .map_err(|e| format!("failed to spawn cargo to build kache: {e}"))?;

    if !output.status.success() {
        return Err(format!(
            "kache build failed ({}) in {}\nstdout: {}\nstderr: {}",
            output.status,
            target_dir.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ));
    }

    let bin = target_dir.join("debug").join("kache");
    if !bin.is_file() {
        return Err(format!(
            "kache build reported success but {} is missing",
            bin.display()
        ));
    }
    Ok(bin)
}

/// A proc macro that lists `$CARGO_MANIFEST_DIR/assets`, which may be
/// missing, and includes each file it finds, as `sqlx::migrate!` and
/// `include_dir!` do. rustc reports the files it included, never the
/// directory it listed.
pub const SCAN_MACRO: &str = r#"extern crate proc_macro;
#[proc_macro]
pub fn scan(_input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let assets = std::path::Path::new(&manifest_dir).join("assets");
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(assets)
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default();
    files.sort();
    let mut code = String::from("pub const ASSETS: &[&str] = &[");
    for file in files {
        code.push_str(&format!("include_str!({:?}),", file.display().to_string()));
    }
    code.push_str("];");
    code.parse().unwrap()
}
"#;

/// Keeps tests off the developer's real `~/.config/kache/config.toml`.
pub fn isolated_config_path(cache_dir: &Path) -> PathBuf {
    cache_dir.join("config.toml")
}

/// `PATH` without the directories whose `cargo` is a link to an installed kache. That
/// cargo runs a test's builds through the installed engine, which then starts a daemon
/// on the test's cache directory that nothing stops.
pub fn path_without_cargo_shims() -> std::ffi::OsString {
    without_cargo_shims(&std::env::var_os("PATH").unwrap_or_default())
}

pub fn without_cargo_shims(path: &OsStr) -> std::ffi::OsString {
    std::env::join_paths(std::env::split_paths(path).filter(|dir| !is_cargo_shim_dir(dir)))
        .unwrap_or_else(|_| path.to_owned())
}

fn is_cargo_shim_dir(dir: &Path) -> bool {
    std::fs::read_link(dir.join("cargo")).is_ok_and(|target| {
        target
            .file_name()
            .is_some_and(|name| name == "kache" || name == "kache-engine")
    })
}

/// A child `cargo` or `kache` whose Kache state is pinned to `cache_dir`.
///
/// Tests read `events.jsonl` and reach the daemon socket under the cache dir
/// they created, and Kache resolves both under its runtime dir. The parent
/// environment can point that elsewhere: kache-action exports
/// `KACHE_RUNTIME_DIR`, a build that runs the suite through the wrapper leaves
/// `KACHE_ACTIVE`, `KACHE_SOCKET_PATH`, and `KACHE_EVENT_ROOT` behind, and a
/// developer dogfooding Kache has `RUSTC_WRAPPER` configured. All of those
/// are pinned or cleared here, before the caller adds its own wrapper and
/// overrides; a later `env` call on the same key wins.
/// Remote selectors are cleared so a cold daemon cannot inherit runner settings.
///
/// `config` pins `KACHE_CONFIG`. `None` unsets it so the child discovers its
/// configuration the way a real build would.
///
/// The host config layer is turned off: the self-hosted CI Macs carry a real
/// `/etc/kache/config.toml`, and a test must see only the config it writes.
/// A test that wants a host file calls `.env("KACHE_HOST_CONFIG", path)` on
/// the returned command.
///
/// Not every test binary spawns children, so the rest see it as dead.
pub fn hermetic_command(
    program: impl AsRef<OsStr>,
    cache_dir: &Path,
    config: Option<&Path>,
) -> Command {
    let program = program.as_ref();
    let mut command = Command::new(if program == "cargo" {
        OsStr::new(env!("CARGO"))
    } else {
        program
    });
    command
        .env("PATH", path_without_cargo_shims())
        .env("KACHE_CACHE_DIR", cache_dir)
        .env("KACHE_RUNTIME_DIR", cache_dir)
        .env_remove("KACHE_SOCKET_PATH")
        .env_remove("KACHE_EVENT_ROOT")
        .env_remove("KACHE_ACTIVE")
        .env_remove("KACHE_OUT_DIR_ALIAS_ROOT")
        .env_remove("RUSTC_WRAPPER")
        .env("CARGO_BUILD_RUSTC_WRAPPER", "")
        // Cargo sets kache's own OUT_DIR on the test process (kache has a
        // build script). A child compile would inherit it and look like a
        // unit with an OUT_DIR.
        .env_remove("OUT_DIR")
        // CI strips debuginfo from kache's own dev profile via
        // CARGO_PROFILE_DEV_DEBUG=0. A fixture build must keep its default
        // debuginfo, or backtraces lose their source locations.
        .env_remove("CARGO_PROFILE_DEV_DEBUG")
        .env_remove("CARGO_PROFILE_DEV_STRIP")
        .env("KACHE_HOST_CONFIG", "");
    match config {
        Some(path) => command.env("KACHE_CONFIG", path),
        None => command.env_remove("KACHE_CONFIG"),
    };
    command
}

/// Makes the kache processes `command` starts wait for the event log lock and for a cold
/// daemon as long as a loaded host needs. Both have short budgets with a fallback (an event
/// kept beside the log, a compile without the daemon), which a test that reads the raw log or
/// needs the daemon must not depend on.
pub fn patient_command(command: &mut Command) -> &mut Command {
    command
        .env("KACHE_TEST_EVENT_LOCK_WAIT_MS", "60000")
        .env("KACHE_TEST_DAEMON_START_TIMEOUT_MS", "60000")
}

/// A scratch directory on the *repository's* filesystem, for tests whose
/// subject is how artifacts are materialized.
///
/// `TempDir::new()` lands in `TMPDIR`, so a cache placed there sits on a
/// different filesystem from the build — or on tmpfs, which supports no
/// reflink. Either way the store ingest and the restore take different paths
/// than they would in a real build, and those paths differ in what file mode
/// they leave behind. Anchoring here keeps such tests on whatever filesystem
/// the developer or CI actually builds on, and `cargo clean` reclaims it.
///
/// `KACHE_TEST_SCRATCH_DIR` overrides it. The developer's filesystem is
/// whatever it is, but CI's is ext4 — where `try_reflink` always fails and the
/// `fs::copy` fallback preserves permissions, hiding every mode-losing
/// reflink path (that is how #822 reverted #648 unnoticed). The
/// `cow-filesystem` job points this at a loopback btrfs mount so those paths
/// actually run.
///
/// Only the tests that materialize artifacts need this, and each integration
/// test binary compiles this module separately, so the rest see it as dead.
pub fn scratch_dir() -> PathBuf {
    let dir = match std::env::var_os("KACHE_TEST_SCRATCH_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => bootstrap_target_dir().with_file_name("kache-test-scratch"),
    };
    std::fs::create_dir_all(&dir).expect("creating scratch dir");
    dir
}

/// Wait until a compile started after this returns counts every file the
/// caller has written as written before it.
///
/// Kache counts an input stamped up to one window before an invocation's
/// start as written during it (`kache_store::file_hash::stamp_written_since`),
/// and a compile that ran before its key does not store then. The window is
/// 1 ms on Linux, macOS and Windows and 20 ms elsewhere where stamps keep a fraction
/// of a second, which this always waits, and about two seconds for a
/// whole-second stamp found under `dirs`. A stamp in the future cannot be
/// waited out and is left to the test.
pub fn settle_writes(dirs: &[&Path]) {
    use kache_store::file_hash::{
        FINE_STAMP_WINDOW_NS, metadata_ctime_ns, metadata_mtime_ns, stamp_clock_ns,
        stamp_window_ns, wall_clock_ns,
    };
    fn collect(path: &Path, stamps: &mut Vec<i64>) {
        let Ok(link) = std::fs::symlink_metadata(path) else {
            return;
        };
        if link.is_dir() {
            for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
                collect(&entry.path(), stamps);
            }
        } else if let Ok(metadata) = std::fs::metadata(path) {
            stamps.extend([metadata_mtime_ns(&metadata), metadata_ctime_ns(&metadata)]);
        }
    }
    let now = wall_clock_ns();
    let mut stamps = Vec::new();
    for dir in dirs {
        collect(dir, &mut stamps);
    }
    let settled_at = stamps
        .into_iter()
        .filter(|&stamp| stamp <= now)
        .map(|stamp| stamp.saturating_add(stamp_window_ns(stamp)))
        .fold(
            stamp_clock_ns().saturating_add(FINE_STAMP_WINDOW_NS),
            i64::max,
        );
    // Kache reads its start from the same clock.
    while stamp_clock_ns() <= settled_at {
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The lock a live daemon holds for its whole lifetime, under `runtime_dir`.
/// It is released only after the daemon's shutdown drain, so it is the one
/// signal that works for Unix sockets and Windows named pipes alike.
fn daemon_run_lock_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("daemon.run.lock")
}

/// Whether a daemon currently holds `lock_path`. The probe
/// does not create the file, so a test that never started a daemon stays
/// untouched. An error other than "missing" counts as held: the caller then
/// asks the daemon to stop, which is harmless if there is none.
fn daemon_run_lock_is_held(lock_path: &Path) -> bool {
    let file = match std::fs::OpenOptions::new().write(true).open(lock_path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(_) => true,
    }
}

/// Waits until no daemon holds the run lock under `runtime_dir`.
pub fn wait_for_daemon_exit(runtime_dir: &Path, timeout: Duration) -> Result<(), String> {
    wait_for_daemon_lock_release(&daemon_run_lock_path(runtime_dir), timeout)
}

fn wait_for_daemon_lock_release(lock_path: &Path, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    while daemon_run_lock_is_held(lock_path) {
        if Instant::now() >= deadline {
            return Err(format!(
                "daemon lifetime lock {} remained held after its drain phase",
                lock_path.display()
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// Stops a fixture's daemon before its runtime directory is removed.
/// Declare after the TempDir, or before it in a fixture's field list.
pub struct DaemonGuard {
    program: PathBuf,
    runtime: PathBuf,
}

impl DaemonGuard {
    pub fn new(program: impl AsRef<Path>, runtime: impl AsRef<Path>) -> Self {
        Self {
            program: program.as_ref().to_owned(),
            runtime: runtime.as_ref().to_owned(),
        }
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let mut stop = hermetic_command(
            &self.program,
            &self.runtime,
            Some(&self.runtime.join("daemon-guard-no-config.toml")),
        );
        stop_daemon(stop.args(["daemon", "stop"]), &self.runtime);
    }
}

/// Stops the daemon that owns `runtime_dir`, for a test fixture's `Drop`.
///
/// `stop` is a `kache daemon stop` wired to that runtime dir. Each test has its
/// own runtime dir, so tests running in parallel each stop only their own
/// daemon, and `Drop` also runs when a test panics. This keeps a daemon warm
/// for the whole test and leaves nothing behind.
///
/// Most tests never start a daemon, and a `daemon stop` with nobody to answer
/// it waits several seconds for a connection, so it only runs while a daemon
/// holds the run lock. Auto-start returns once the daemon is ready, so a
/// daemon a test started holds that lock by the time the test ends.
///
/// Cleanup must never be what wedges or fails a test run: the stop runs with
/// null stdio (no pipe for a daemon to hold open) and a deadline, and every
/// failure is ignored.
pub fn stop_daemon(stop: &mut Command, runtime_dir: &Path) {
    let socket = stop.get_envs().find_map(|(name, value)| {
        (name == "KACHE_SOCKET_PATH")
            .then_some(value)
            .flatten()
            .filter(|value| !value.is_empty())
    });
    let lock_path = socket.map_or_else(
        || daemon_run_lock_path(runtime_dir),
        |socket| {
            let socket = Path::new(socket);
            let socket = if socket.is_absolute() {
                socket.to_owned()
            } else {
                stop.get_current_dir()
                    .unwrap_or(Path::new("."))
                    .join(socket)
            };
            socket.with_extension("run.lock")
        },
    );
    if !daemon_run_lock_is_held(&lock_path) {
        return;
    }
    let spawned = stop
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(mut child) = spawned {
        // `daemon stop` itself waits up to 35s for the drain.
        let deadline = Instant::now() + Duration::from_secs(45);
        loop {
            match child.try_wait() {
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Ok(Some(_)) => break,
                Ok(None) | Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
            }
        }
    }
    // On Windows the daemon can keep handles into the runtime dir during
    // teardown; wait for it before the fixture removes that directory.
    let _ = wait_for_daemon_lock_release(&lock_path, Duration::from_secs(45));
}

/// Set to anything but empty or `0` to make a skipped prerequisite fail the
/// test. CI sets it, so a runner that lost its compiler fails instead of
/// passing tests that exercised nothing.
pub const DENY_SKIPS_ENV: &str = "KACHE_TEST_DENY_SKIPS";

/// Whether `tool --version` runs, for tests that need the tool.
pub fn tool_runs(tool: &str) -> bool {
    Command::new(tool)
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Report that the calling test needs `what` and return true when it is
/// missing, for `if skip_unless(..) { return; }`. Fails the test instead
/// under [`DENY_SKIPS_ENV`].
pub fn skip_unless(available: bool, what: &str) -> bool {
    skip_unless_with(
        available,
        what,
        skips_denied(std::env::var_os(DENY_SKIPS_ENV).as_deref()),
    )
}

pub fn skips_denied(setting: Option<&OsStr>) -> bool {
    setting.is_some_and(|value| !value.is_empty() && value != "0")
}

pub fn skip_unless_with(available: bool, what: &str, deny: bool) -> bool {
    if available {
        return false;
    }
    assert!(!deny, "this test needs {what}, and {DENY_SKIPS_ENV} forbids skipping it");
    eprintln!("skipping: needs {what}");
    true
}

/// Report that this host cannot exercise the calling test and return
/// `limited`. Unlike [`skip_unless`] it is never denied: root, for one, ignores
/// the mode bits those tests set, and a runner that is not root proves them.
pub fn skip_if_host_limit(limited: bool, why: &str) -> bool {
    if limited {
        eprintln!("skipping: {why}");
    }
    limited
}

/// Whether the process with this PID exists and has not exited. A zombie its
/// parent has not reaped has exited. The OS answers through the daemon crate's
/// process watch, so a PID that was reused reads as the process that holds it
/// now: callers wait on a child they spawned, or on a PID that stays unused
/// for the test's duration.
pub fn process_is_running(pid: u32) -> bool {
    let pid = kache_daemon::ProcessId::new(pid).expect("a PID under test is not zero");
    kache_daemon::local::process_state(pid) != kache_daemon::local::ProcessState::Exited
}

/// Send SIGKILL to a process a failing test must not leave behind.
#[cfg(unix)]
pub fn force_kill(pid: u32) {
    let pid = libc::pid_t::try_from(pid).expect("a PID fits pid_t");
    // SAFETY: kill takes two integers and dereferences nothing. A stale PID
    // can only fail with ESRCH, which the caller has no use for.
    unsafe {
        libc::kill(pid, libc::SIGKILL);
    }
}

/// Whether this process runs as root, for tests whose mode-bit setup root's
/// writes would bypass.
#[cfg(unix)]
pub fn running_as_root() -> bool {
    // SAFETY: `geteuid` takes no arguments, touches no memory and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

/// Run `command` with its stdout on a terminal `columns` wide, and its stdin
/// too when `stdin_terminal`. Returns the terminal's text, stderr and status.
#[cfg(unix)]
pub fn terminal_session(
    mut command: std::process::Command,
    columns: u16,
    stdin_terminal: bool,
) -> (String, String, std::process::ExitStatus) {
    use std::io::Read;
    use std::os::fd::FromRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    let (mut master, mut slave) = (-1, -1);
    let mut size = libc::winsize {
        ws_row: 24,
        ws_col: columns,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: openpty initializes both descriptors; size points to a valid
    // winsize. Null name and termios request the platform defaults.
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &raw mut size,
            )
        },
        0
    );
    // SAFETY: both descriptors are open and owned by this function. Close on
    // exec prevents fixture children from retaining the master's descriptor.
    unsafe {
        assert_eq!(libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC), 0);
        assert_eq!(libc::fcntl(slave, libc::F_SETFD, libc::FD_CLOEXEC), 0);
    }
    // SAFETY: each descriptor is transferred to exactly one owning File.
    let (mut master, slave) = unsafe {
        (
            std::fs::File::from_raw_fd(master),
            std::fs::File::from_raw_fd(slave),
        )
    };
    // SAFETY: after fork, these system calls attach the child's session to its
    // stdout terminal. No allocation or shared Rust state is accessed here.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1
                || libc::ioctl(libc::STDOUT_FILENO, libc::TIOCSCTTY as _, 0) == -1
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let stdin = if stdin_terminal {
        Stdio::from(slave.try_clone().unwrap())
    } else {
        Stdio::null()
    };
    let child = command
        .stdin(stdin)
        .stdout(slave.try_clone().unwrap())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(command);
    drop(slave);
    // Nobody types at this terminal: a command that waits for input is
    // killed instead of hanging the test.
    let (done, finished) = std::sync::mpsc::channel::<()>();
    let pid = child.id() as libc::pid_t;
    let watchdog = std::thread::spawn(move || {
        if finished
            .recv_timeout(std::time::Duration::from_secs(30))
            .is_err()
        {
            // SAFETY: the child has not been waited on yet, so the pid is
            // still the child's.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    });
    let mut bytes = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        match master.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => bytes.extend_from_slice(&buffer[..n]),
            Err(error) if error.raw_os_error() == Some(libc::EIO) => break,
            Err(error) => panic!("reading terminal output: {error}"),
        }
    }
    let output = child.wait_with_output().unwrap();
    drop(done);
    watchdog.join().unwrap();
    (
        String::from_utf8(bytes).unwrap().replace("\r\n", "\n"),
        String::from_utf8(output.stderr).unwrap(),
        output.status,
    )
}
