//! Build-script launchers must work when kache is installed through a symlink.

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

mod common;
use common::{hermetic_command, stop_daemon};

struct Fixture(tempfile::TempDir);

impl Fixture {
    fn new() -> Self {
        let fixture = Self(tempfile::tempdir().unwrap());
        fs::write(fixture.path().join("empty.toml"), "").unwrap();
        fs::write(fixture.path().join("build.rs"), "fn main() {}\n").unwrap();
        fs::create_dir_all(fixture.unit()).unwrap();
        fixture
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    fn cache(&self) -> PathBuf {
        self.path().join("cache")
    }

    fn profile(&self) -> PathBuf {
        self.path().join("target/debug")
    }

    fn unit(&self) -> PathBuf {
        self.profile().join("build/pkg-1")
    }

    fn command(&self, binary: &Path) -> Command {
        let mut command =
            hermetic_command(binary, &self.cache(), Some(&self.path().join("empty.toml")));
        command
            .current_dir(self.path())
            .env("KACHE_SOCKET_PATH", self.path().join("k.sock"))
            .env("CARGO_MANIFEST_DIR", self.path())
            .env("CARGO_PKG_NAME", "pkg")
            .env("KACHE_DAEMON_PUBLISH", "0");
        command
    }

    fn compile(&self, binary: &Path) -> Output {
        self.command(binary)
            .args([
                "rustc",
                "--crate-name",
                "build_script_build",
                "--crate-type",
                "bin",
                "build.rs",
                "--out-dir",
            ])
            .arg(self.unit())
            .args(["-C", "extra-filename=-1"])
            .output()
            .unwrap()
    }

    fn install_script(&self, source: &str) -> PathBuf {
        fs::write(self.path().join("build.rs"), source).unwrap();
        let output = self.compile(&common::kache_binary());
        assert!(output.status.success(), "{output:?}");
        self.unit().join("build_script_build-1")
    }

    fn run_script(&self, script: &Path, rewrite: &str) -> Output {
        let out_dir = self.path().join("out");
        let _ = fs::remove_dir_all(&out_dir);
        fs::create_dir_all(&out_dir).unwrap();
        self.command(script)
            .env("OUT_DIR", &out_dir)
            .env("RUN_LOG", self.path().join("runs"))
            .env("REWRITE", rewrite)
            .output()
            .unwrap()
    }

    fn script_runs(&self) -> usize {
        fs::read_to_string(self.path().join("runs"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    fn last_script_event(&self) -> deser_value::Value {
        let log = fs::read_to_string(self.cache().join("events.jsonl")).unwrap();
        log.lines()
            .map(|line| deser_json::from_str::<deser_value::Value>(line).unwrap())
            .rfind(|event| event["crate_name"] == "build_script_run")
            .expect("the cached run needs a build-script event")
    }

    fn assert_stopped(self) {
        let state: deser_value::Value =
            deser_json::from_slice(&fs::read(self.path().join("k.state.json")).unwrap()).unwrap();
        let pid = kache_daemon::ProcessId::new(state["pid"].as_u64().unwrap().try_into().unwrap())
            .unwrap();
        let mut process = kache_daemon::local::ProcessHandle::open(pid).unwrap();
        drop(self);
        assert!(
            process
                .wait_until(std::time::Instant::now() + std::time::Duration::from_secs(3))
                .unwrap(),
            "fixture cleanup left its custom-socket daemon running"
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let mut command = self.command(&common::kache_binary());
        command.args(["daemon", "stop"]);
        stop_daemon(&mut command, &self.cache());
    }
}

fn is_native_executable(bytes: &[u8]) -> bool {
    const MAGICS: [&[u8]; 5] = [
        b"\x7fELF",
        &[0xfe, 0xed, 0xfa, 0xce],
        &[0xfe, 0xed, 0xfa, 0xcf],
        &[0xce, 0xfa, 0xed, 0xfe],
        &[0xcf, 0xfa, 0xed, 0xfe],
    ];
    bytes.len() > 1024 && MAGICS.iter().any(|magic| bytes.starts_with(magic))
}

#[test]
fn a_relative_kache_symlink_installs_an_executable_pin() {
    let fixture = Fixture::new();
    let cell = fixture.path().join("Cellar/kache/1/bin");
    let bin = fixture.path().join("bin");
    fs::create_dir_all(&cell).unwrap();
    fs::create_dir(&bin).unwrap();
    fs::copy(common::kache_binary(), cell.join("kache")).unwrap();
    fs::copy(
        common::kache_engine_binary(),
        cell.join("kache-engine"),
    )
    .unwrap();
    let symlink = bin.join("kache");
    std::os::unix::fs::symlink("../Cellar/kache/1/bin/kache", &symlink).unwrap();
    let output = fixture.compile(&symlink);
    assert!(output.status.success(), "{output:?}");
    let launcher = fs::read(fixture.unit().join("build_script_build-1")).unwrap();
    assert!(
        is_native_executable(&launcher),
        "the installed launcher must be a native executable, got {} bytes",
        launcher.len()
    );
    let record = fs::read_to_string(fixture.unit().join(".kache-launch")).unwrap();
    let relative = record.split('\0').nth(1).unwrap();
    let pinned = fixture.profile().join(relative);
    assert!(fs::symlink_metadata(&pinned).unwrap().is_file());
    let output = fixture.command(&pinned).arg("--version").output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.starts_with(b"kache "));
    fixture.assert_stopped();
}

#[test]
fn an_install_failure_records_why_the_script_will_run_uncached() {
    let fixture = Fixture::new();
    fs::write(
        fixture.profile().join(".kache-build-script-shims"),
        "blocked",
    )
    .unwrap();
    let output = fixture.compile(&common::kache_binary());
    assert!(output.status.success(), "{output:?}");
    assert!(!fixture.unit().join(".kache-launch").exists());
    let script = fixture.unit().join("build_script_build-1");
    let output = fixture.command(&script).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let log = fs::read_to_string(fixture.cache().join("events.jsonl")).unwrap();
    let events: Vec<deser_value::Value> = log
        .lines()
        .map(|line| deser_json::from_str(line).unwrap())
        .collect();
    let event = events
        .iter()
        .find(|event| event["crate_name"] == "build_script_run")
        .expect("the install failure needs a build-script event");
    assert_eq!(event["result"], "passthrough");
    assert_eq!(
        event["passthrough_reason"],
        "refused|build-script cache bypassed: installing the build-script launcher"
    );
    fixture.assert_stopped();
}

const GENERATOR: &str = r#"
use std::io::Write;
fn main() {
    let manifest = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let data = manifest.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(std::env::var_os("RUN_LOG").unwrap())
        .unwrap();
    writeln!(log, "run").unwrap();
    if std::env::var("REWRITE").as_deref() == Ok("always") {
        let runs = std::fs::read_to_string(std::env::var_os("RUN_LOG").unwrap()).unwrap();
        std::fs::write(data.join("generated"), runs).unwrap();
    }
    println!("cargo:rerun-if-changed=data");
}
"#;

#[test]
fn a_script_that_creates_its_declared_input_directory_is_rerun_once_and_then_cached() {
    let fixture = Fixture::new();
    let script = fixture.install_script(GENERATOR);

    let output = fixture.run_script(&script, "never");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fixture.script_runs(),
        2,
        "the first run created data/, so a second ran over the settled tree"
    );
    assert_eq!(fixture.last_script_event()["result"], "miss");

    let output = fixture.run_script(&script, "never");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fixture.script_runs(), 2, "the settled run was recorded and replayed");
    assert_eq!(fixture.last_script_event()["result"], "local_hit");
    fixture.assert_stopped();
}

#[test]
fn a_script_that_keeps_rewriting_its_inputs_is_rerun_once_and_then_marked_unsettled() {
    let fixture = Fixture::new();
    let script = fixture.install_script(GENERATOR);

    let output = fixture.run_script(&script, "always");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fixture.script_runs(), 2, "one rerun, not a loop");
    let event = fixture.last_script_event();
    assert_eq!(event["result"], "passthrough");
    assert!(
        event["passthrough_reason"]
            .as_str()
            .unwrap()
            .contains("a declared input changed while the script ran"),
        "{event:?}"
    );

    let output = fixture.run_script(&script, "always");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fixture.script_runs(),
        3,
        "the unsettled marker stops the rerun on later invocations"
    );
    assert_eq!(fixture.last_script_event()["result"], "passthrough");
    fixture.assert_stopped();
}
