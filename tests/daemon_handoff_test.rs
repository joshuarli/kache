#![cfg(unix)]

//! A daemon that has lost its endpoint must stop publishing state for it, so
//! clients keep finding the daemon that owns the socket (KACH-94).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

mod common;

struct Fixture {
    root: tempfile::TempDir,
    cache: PathBuf,
    runtime: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let cache = root.path().join("cache");
        let runtime = root.path().join("rt");
        std::fs::write(
            root.path().join("config.toml"),
            "[cache]\nlocal_only=true\nauto_gc=false\nscheduler=false\nprefetch_enabled=false\ntrust_daemon_execution=true\n",
        )
        .unwrap();
        Self {
            root,
            cache,
            runtime,
        }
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
            .env("HOME", self.root.path())
            .current_dir(self.root.path());
        command
    }

    fn published_pid(&self) -> u32 {
        let state: deser_value::Value = deser_json::from_slice(
            &std::fs::read(self.runtime.join("daemon.state.json")).unwrap(),
        )
        .unwrap();
        u32::try_from(state["pid"].as_u64().unwrap()).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        common::stop_daemon(self.command().args(["daemon", "stop"]), &self.runtime);
    }
}

fn successful(command: &mut Command) -> Output {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{:?}\n{}",
        command,
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Takes the runtime directory away from the running daemon, which is what
/// losing its endpoint looks like to it.
///
/// The daemon keeps writing its coordinator record into the directory (once as
/// it comes up and then on every heartbeat), so deleting the directory in
/// place races those writes: a file created after the listing makes the final
/// `rmdir` fail. A rename is atomic and leaves nothing at the daemon's paths
/// at any instant, and the renamed copy is then deleted as a bystander,
/// retrying while a write that began before the rename lands in it.
fn lose_runtime_dir(fixture: &Fixture) {
    let lost = fixture.root.path().join("rt-lost");
    std::fs::rename(&fixture.runtime, &lost).unwrap();
    wait_until("the lost runtime directory to be deleted", || {
        std::fs::remove_dir_all(&lost).is_ok()
    });
}

fn compile(fixture: &Fixture, rustc: &Path, source: &Path, out: &Path) -> String {
    std::fs::create_dir_all(out).unwrap();
    let output = successful(
        fixture
            .command()
            .arg(rustc)
            .arg(source)
            .args([
                "--crate-name",
                "handoff_probe",
                "--crate-type=rlib",
                "--emit=link,dep-info",
                "--out-dir",
            ])
            .arg(out),
    );
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn a_daemon_that_lost_its_endpoint_stops_publishing_over_its_successor() {
    let fixture = Fixture::new();
    successful(fixture.command().args(["daemon", "start"]));
    let lost = fixture.published_pid();

    lose_runtime_dir(&fixture);

    let sysroot = successful(Command::new("rustc").args(["--print", "sysroot"]));
    let rustc = PathBuf::from(String::from_utf8(sysroot.stdout).unwrap().trim()).join("bin/rustc");
    let source = fixture.root.path().join("lib.rs");
    std::fs::write(&source, "pub fn answer() -> u8 { 42 }\n").unwrap();
    let out = fixture.root.path().join("out");
    let cold = compile(&fixture, &rustc, &source, &out);
    let successor = fixture.published_pid();
    assert_ne!(successor, lost, "a new daemon must take over the endpoint");

    wait_until("the daemon that lost its socket to retire", || {
        !common::process_is_running(lost)
    });
    assert_eq!(
        fixture.published_pid(),
        successor,
        "the retired daemon must not leave its own record behind"
    );

    std::fs::remove_dir_all(&out).unwrap();
    let warm = compile(&fixture, &rustc, &source, &out);
    for stderr in [cold, warm] {
        assert!(!stderr.contains("daemon handoff failed"), "{stderr}");
    }
    let events = std::fs::read_to_string(fixture.runtime.join("events.jsonl")).unwrap();
    assert!(
        events.lines().any(|line| {
            let event: deser_value::Value = deser_json::from_str(line).unwrap();
            event["result"] == "local_hit"
        }),
        "{events}"
    );
    successful(fixture.command().args(["daemon", "stop"]));
}
