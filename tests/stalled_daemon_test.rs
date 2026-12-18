#![cfg(unix)]

//! A daemon that accepts a connection and stops answering costs the first
//! wrapper one handoff wait, not every wrapper a fresh one (KACH-104).
//!
//! Before the fix each wrapper waited 5 s for the daemon's Ready in the thin
//! frontend, 5 s again in the engine, and about 8 s for `daemon::start`: 18 s
//! to compile a one-line crate locally. The wrapper that finds the daemon
//! silent now records that beside the socket and later wrappers inside the
//! window compile locally without connecting.

use std::io::Read;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

mod common;

/// The memory window the wrappers under test use.
const WINDOW: Duration = Duration::from_secs(8);
/// A wrapper that waits for the daemon at all needs at least 5 s; the failure
/// this test guards against needs 18 s.
const FIRST_WRAPPER_BOUND: Duration = Duration::from_secs(12);
/// A wrapper that skips the daemon only compiles a one-line crate.
const SKIPPING_WRAPPER_BOUND: Duration = Duration::from_secs(4);

struct Fixture {
    root: tempfile::TempDir,
    cache: PathBuf,
    runtime: PathBuf,
    /// How long the wrappers under test remember a silent daemon.
    window: Duration,
}

impl Fixture {
    fn new() -> Self {
        Self::remembering_for(WINDOW)
    }

    fn remembering_for(window: Duration) -> Self {
        let root = tempfile::Builder::new().prefix("kd").tempdir().unwrap();
        let cache = root.path().join("cache");
        let runtime = root.path().join("rt");
        std::fs::create_dir_all(&runtime).unwrap();
        std::fs::write(
            root.path().join("config.toml"),
            "[cache]\nlocal_only=true\nauto_gc=false\nscheduler=false\nprefetch_enabled=false\ntrust_daemon_execution=true\n",
        )
        .unwrap();
        std::fs::write(
            root.path().join("lib.rs"),
            "pub fn answer() -> u8 { 42 }\n",
        )
        .unwrap();
        std::fs::write(root.path().join("unit.c"), "int answer(void) { return 42; }\n").unwrap();
        Self {
            root,
            cache,
            runtime,
            window,
        }
    }

    fn socket(&self) -> PathBuf {
        self.runtime.join("daemon.sock")
    }

    fn marker(&self) -> PathBuf {
        self.runtime.join("daemon.stalled")
    }

    fn command(&self) -> Command {
        let mut command = common::hermetic_command(
            common::kache_binary(),
            &self.cache,
            Some(&self.root.path().join("config.toml")),
        );
        command
            .env("KACHE_RUNTIME_DIR", &self.runtime)
            .env_remove("KACHE_DISABLED")
            .env("KACHE_LOG", "off")
            .env("KACHE_DAEMON_IDLE_TIMEOUT", "0")
            .env("KACHE_TEST_STALL_WINDOW_MS", self.window.as_millis().to_string())
            .env("HOME", self.root.path())
            .current_dir(self.root.path());
        command
    }

    fn rustc() -> PathBuf {
        let output = Command::new("rustc")
            .args(["--print", "sysroot"])
            .output()
            .unwrap();
        PathBuf::from(String::from_utf8(output.stdout).unwrap().trim()).join("bin/rustc")
    }

    fn rustc_args(&self, out: &Path) -> Vec<std::ffi::OsString> {
        std::fs::create_dir_all(out).unwrap();
        let mut args = vec![self.root.path().join("lib.rs").into_os_string()];
        args.extend(
            [
                "--crate-name",
                "stalled_probe",
                "--crate-type=rlib",
                "--emit=link",
                "--out-dir",
            ]
            .map(Into::into),
        );
        args.push(out.into());
        args
    }

    /// One wrapper invocation: its wall time and its output.
    fn rustc_through_kache(&self, out: &str) -> (Duration, Output) {
        let out = self.root.path().join(out);
        let started = Instant::now();
        let output = self
            .command()
            .arg(Self::rustc())
            .args(self.rustc_args(&out))
            .output()
            .unwrap();
        (started.elapsed(), output)
    }

    fn cc_through_kache(&self, object: &str) -> CcRun {
        let traces = self.root.path().join(format!("phases-{object}"));
        let started = Instant::now();
        let output = self
            .command()
            .args(["cc", "-c", "unit.c", "-o", object])
            .env("KACHE_PHASE_TRACE_DIR", &traces)
            .output()
            .unwrap();
        let total = started.elapsed();
        let mut phases = String::new();
        for entry in std::fs::read_dir(&traces).into_iter().flatten().flatten() {
            phases.push_str(&std::fs::read_to_string(entry.path()).unwrap_or_default());
        }
        CcRun {
            total,
            output,
            phases,
        }
    }

    /// Run the C compiler without kache, to warm it and to time it.
    fn plain_cc_time(&self) -> Duration {
        let started = Instant::now();
        let status = Command::new("cc")
            .current_dir(self.root.path())
            .args(["-c", "unit.c", "-o", "plain.o"])
            .status()
            .unwrap();
        assert!(status.success(), "plain cc failed");
        started.elapsed()
    }

    /// The rlib a wrapper wrote is the crate: a program that links it runs.
    fn assert_rlib_works(&self, out: &str) {
        let main = self.root.path().join("main.rs");
        std::fs::write(&main, "fn main() { print!(\"{}\", stalled_probe::answer()); }\n").unwrap();
        let program = self.root.path().join(format!("program-{out}"));
        let status = Command::new(Self::rustc())
            .arg(&main)
            .arg("--extern")
            .arg({
                let mut extern_ = std::ffi::OsString::from("stalled_probe=");
                extern_.push(self.root.path().join(out).join("libstalled_probe.rlib"));
                extern_
            })
            .arg("-o")
            .arg(&program)
            .env_remove("RUSTC_WRAPPER")
            .env_remove("CARGO_BUILD_RUSTC_WRAPPER")
            .status()
            .unwrap();
        assert!(status.success(), "{out}: linking the crate failed");
        let output = Command::new(&program).output().unwrap();
        assert_eq!(output.stdout, b"42", "{out}");
    }
}

/// One C wrapper: how long it took and what it traced.
struct CcRun {
    total: Duration,
    output: Output,
    /// The engine's phase trace. It starts when the engine begins the compile,
    /// after any wait on the daemon.
    phases: String,
}

impl CcRun {
    /// How long the engine itself worked, from its phase trace; zero when it
    /// left none.
    fn engine_work(&self) -> Duration {
        let Some(event) = self.phases.find(r#""name":"cc","cat":"cc","ph":"X""#) else {
            return Duration::ZERO;
        };
        let rest = &self.phases[event..];
        let Some(dur) = rest.find(r#""dur":"#) else {
            return Duration::ZERO;
        };
        let micros: String = rest[dur + 6..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        Duration::from_micros(micros.parse().unwrap_or(0))
    }

    /// What the engine spends keying and compiling is not a wait on the
    /// daemon, and a slow runner spends seconds hashing the compiler. The
    /// waits the fix removes (5 s, 5 s and 8 s) all come before that work.
    fn waited(&self) -> Duration {
        self.total.saturating_sub(self.engine_work())
    }

    fn describe(&self) -> String {
        format!(
            "took {:?}, {:?} of it in the engine, so it waited {:?}; stderr: {}; phases: {}",
            self.total,
            self.engine_work(),
            self.waited(),
            String::from_utf8_lossy(&self.output.stderr),
            self.phases
        )
    }
}

/// The wrapper compiled, and said nothing beyond the `warnings` kache
/// warnings about the daemon: its stderr is otherwise what rustc prints.
fn assert_compiled_like_rustc(output: &Output, label: &str, warnings: usize) {
    assert!(output.status.success(), "{label}: {output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let (ours, rest): (Vec<_>, Vec<_>) = stderr
        .lines()
        .partition(|line| line.starts_with("kache: warning: daemon handoff failed"));
    assert_eq!(ours.len(), warnings, "{label}: {stderr}");
    assert!(rest.is_empty(), "{label} must print what rustc prints: {stderr}");
}

/// A daemon that accepts every connection, reads what a client sends and never
/// replies, as a stopped daemon does while its socket is still in the listen
/// queue.
struct SilentDaemon {
    requests: Arc<AtomicUsize>,
    hashes: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl SilentDaemon {
    fn bind(socket: &Path) -> Self {
        let listener = UnixListener::bind(socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let requests = Arc::new(AtomicUsize::new(0));
        let hashes = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = std::thread::spawn({
            let (requests, hashes, stop) = (
                Arc::clone(&requests),
                Arc::clone(&hashes),
                Arc::clone(&stop),
            );
            move || {
                std::thread::scope(|connections| {
                    while !stop.load(Ordering::Relaxed) {
                        match listener.accept() {
                            Ok((stream, _)) => {
                                let (requests, hashes, stop) = (&requests, &hashes, &stop);
                                connections.spawn(move || hold(stream, requests, hashes, stop));
                            }
                            Err(_) => std::thread::sleep(Duration::from_millis(10)),
                        }
                    }
                });
            }
        });
        Self {
            requests,
            hashes,
            stop,
            thread: Some(thread),
        }
    }

    /// Connections on which a client asked the daemon to hash files, each of
    /// which would wait out its own timeout.
    fn hash_requests(&self) -> usize {
        self.hashes.load(Ordering::SeqCst)
    }

    /// Connections on which a client asked for compiler execution.
    fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }
}

/// Read the client's request, count it, then hold the connection silently.
fn hold(
    mut stream: std::os::unix::net::UnixStream,
    requests: &AtomicUsize,
    hashes: &AtomicUsize,
    stop: &AtomicBool,
) {
    // macOS refuses to configure a socket whose peer has already closed,
    // as a probe that only connects does.
    if stream.set_nonblocking(false).is_err()
        || stream
            .set_read_timeout(Some(Duration::from_millis(50)))
            .is_err()
    {
        return;
    }
    let mut counted = false;
    let mut buffer = [0; 4096];
    while !stop.load(Ordering::Relaxed) {
        match stream.read(&mut buffer) {
            Ok(0) => return,
            Ok(read) if !counted => {
                // Wrappers also send compile notifications and probe the socket.
                if buffer[..read].starts_with(b"{\"execute_v1\"") {
                    requests.fetch_add(1, Ordering::SeqCst);
                } else if buffer[..read].starts_with(b"{\"hash_files\"") {
                    hashes.fetch_add(1, Ordering::SeqCst);
                }
                counted = true;
            }
            Ok(_) | Err(_) => {}
        }
    }
}

impl Drop for SilentDaemon {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn signal(pid: u32, signal: libc::c_int) {
    let pid = libc::pid_t::try_from(pid).unwrap();
    // SAFETY: a signal to a process this test started.
    assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
}

/// Continues a stopped daemon even when an assertion unwinds, so cleanup can
/// ask it to stop.
struct Stopped(u32);

impl Stopped {
    fn new(pid: u32) -> Self {
        signal(pid, libc::SIGSTOP);
        Self(pid)
    }

    fn resume(&self) {
        signal(self.0, libc::SIGCONT);
    }
}

impl Drop for Stopped {
    fn drop(&mut self) {
        self.resume();
    }
}

struct DaemonCleanup<'a>(&'a Fixture);

impl Drop for DaemonCleanup<'_> {
    fn drop(&mut self) {
        common::stop_daemon(self.0.command().args(["daemon", "stop"]), &self.0.runtime);
    }
}

#[test]
fn a_listener_that_never_replies_costs_one_wait_for_rustc_and_is_asked_again_after_the_window() {
    let fixture = Fixture::new();
    let _cleanup = DaemonCleanup(&fixture);
    let daemon = SilentDaemon::bind(&fixture.socket());

    let (first, output) = fixture.rustc_through_kache("first");
    assert!(
        first < FIRST_WRAPPER_BOUND,
        "the wrapper that finds the daemon silent waited {first:?}"
    );
    assert_eq!(
        daemon.requests(),
        1,
        "the engine must not ask the daemon the frontend found silent"
    );
    assert!(fixture.marker().exists(), "the silent daemon is remembered");
    assert_compiled_like_rustc(&output, "first wrapper", 1);

    let (second, output) = fixture.rustc_through_kache("second");
    assert!(
        second < SKIPPING_WRAPPER_BOUND,
        "a wrapper inside the window waited {second:?}"
    );
    assert_eq!(daemon.requests(), 1, "no handoff request inside the window");
    assert_compiled_like_rustc(&output, "second wrapper", 0);
    for out in ["first", "second"] {
        fixture.assert_rlib_works(out);
    }

    std::thread::sleep(WINDOW);
    let (third, output) = fixture.rustc_through_kache("third");
    assert!(third < FIRST_WRAPPER_BOUND, "{third:?}");
    assert_eq!(
        daemon.requests(),
        2,
        "the daemon is asked again once the window ends"
    );
    assert_compiled_like_rustc(&output, "wrapper after the window", 1);
}

#[test]
fn a_listener_that_never_replies_costs_one_wait_for_cc() {
    // A slow runner can spend longer compiling the first wrapper's unit than
    // the window the other tests use, which would make the second wrapper
    // ask the daemon again. This test never waits for the window to end.
    let fixture = Fixture::remembering_for(Duration::from_secs(300));
    let _cleanup = DaemonCleanup(&fixture);
    let daemon = SilentDaemon::bind(&fixture.socket());

    // The wrapper's bound is for what it waits on the daemon, not for a C
    // compiler's first start on a cold machine, so start it once unwrapped.
    fixture.plain_cc_time();

    let first = fixture.cc_through_kache("first.o");
    assert_eq!(
        daemon.requests(),
        1,
        "the cc wrapper asks the silent daemon once: {}",
        first.describe()
    );
    assert!(fixture.marker().exists(), "the silent daemon is remembered");
    assert_eq!(
        daemon.hash_requests(),
        0,
        "a daemon found silent is not asked to hash the compiler's inputs"
    );
    assert!(
        first.waited() < FIRST_WRAPPER_BOUND,
        "the first cc wrapper {}",
        first.describe()
    );
    assert_compiled_like_rustc(&first.output, "first cc wrapper", 1);

    let second = fixture.cc_through_kache("second.o");
    assert!(
        second.waited() < SKIPPING_WRAPPER_BOUND,
        "a cc wrapper inside the window {}",
        second.describe()
    );
    assert_eq!(daemon.requests(), 1);
    assert_compiled_like_rustc(&second.output, "second cc wrapper", 0);
    let first = std::fs::read(fixture.root.path().join("first.o")).unwrap();
    assert!(!first.is_empty());
    assert_eq!(first, std::fs::read(fixture.root.path().join("second.o")).unwrap());
}

#[test]
fn a_stopped_daemon_costs_one_wait_and_serves_again_once_the_window_ends() {
    let fixture = Fixture::new();
    let _cleanup = DaemonCleanup(&fixture);
    let started = fixture.command().args(["daemon", "start"]).output().unwrap();
    assert!(started.status.success(), "{started:?}");
    let state: deser_value::Value =
        deser_json::from_slice(&std::fs::read(fixture.runtime.join("daemon.state.json")).unwrap())
            .unwrap();
    let pid = u32::try_from(state["pid"].as_u64().unwrap()).unwrap();

    let (warm, output) = fixture.rustc_through_kache("warm");
    assert!(warm < SKIPPING_WRAPPER_BOUND, "{warm:?}");
    assert!(!fixture.marker().exists());
    assert_compiled_like_rustc(&output, "wrapper with a live daemon", 0);

    let stopped = Stopped::new(pid);
    let (first, output) = fixture.rustc_through_kache("first");
    assert!(
        first < FIRST_WRAPPER_BOUND,
        "the wrapper that finds the daemon stopped waited {first:?}"
    );
    assert!(fixture.marker().exists(), "the stopped daemon is remembered");
    assert_compiled_like_rustc(&output, "first wrapper", 1);

    let (second, output) = fixture.rustc_through_kache("second");
    assert!(
        second < SKIPPING_WRAPPER_BOUND,
        "a wrapper inside the window waited {second:?}"
    );
    assert_compiled_like_rustc(&output, "second wrapper", 0);

    stopped.resume();
    let (inside, output) = fixture.rustc_through_kache("inside");
    assert!(inside < SKIPPING_WRAPPER_BOUND, "{inside:?}");
    assert!(
        fixture.marker().exists(),
        "the window ends by age, not by the daemon's recovery"
    );
    assert_compiled_like_rustc(&output, "wrapper inside the window after resume", 0);

    std::thread::sleep(WINDOW);
    let (after, output) = fixture.rustc_through_kache("after");
    assert!(after < SKIPPING_WRAPPER_BOUND, "{after:?}");
    assert!(
        !fixture.marker().exists(),
        "the recovered daemon answered the wrapper and is no longer remembered"
    );
    assert_compiled_like_rustc(&output, "wrapper after the window", 0);
    for out in ["warm", "first", "second", "inside", "after"] {
        fixture.assert_rlib_works(out);
    }
}
