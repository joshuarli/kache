#![cfg(unix)]

//! A daemon compiles for its own build alone. An update replaces it once its
//! last compile is done, and two builds in use at once leave each other be.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

mod common;

/// What a compile logs when it finds the daemon of another build.
const LOCALLY: &str = "the daemon is another build";

struct Fixture {
    root: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        std::fs::write(root.path().join("config.toml"), "[cache]\ntrust_daemon_execution=true\n").unwrap();
        // It says that it runs, and waits for a file.
        kache_fs::testutil::write_executable(
            &root.path().join("gcc"),
            "#!/bin/sh\ncase \" $* \" in\n  *\" -E \"*|*-###*) ;;\n  *\" slow.c \"*) : > started; while [ ! -e finish ]; do sleep 0.02; done ;;\nesac\nexec cc \"$@\"\n",
        );
        for unit in ["slow", "one", "two", "three", "four", "five"] {
            std::fs::write(root.path().join(unit).with_extension("c"), format!("int {unit}(void) {{ return 1; }}\n")).unwrap();
        }
        Self { root }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    /// Install both programs in `directory` as an update does: new files take
    /// the names of the old ones. `another` makes them another build.
    fn install(&self, directory: &str, another: bool, written: i64) -> PathBuf {
        let directory = self.path(directory);
        std::fs::create_dir_all(&directory).unwrap();
        for program in [common::kache_binary(), common::kache_engine_binary()] {
            let name = program.file_name().unwrap();
            let next = directory.join("next");
            let mut bytes = std::fs::read(&program).unwrap();
            if another {
                let sources = kache_build::SOURCES.as_bytes();
                let places = memchr::memmem::find_iter(&bytes, sources).collect::<Vec<_>>();
                assert!(!places.is_empty(), "{} does not hold its identity", program.display());
                for place in places {
                    bytes[place..place + sources.len()].copy_from_slice(&[b'0'; 16]);
                }
            }
            kache_fs::testutil::write_executable(&next, "");
            std::fs::write(&next, bytes).unwrap();
            if another && cfg!(target_os = "macos") {
                let signed = Command::new("codesign").args(["--force", "--sign", "-"]).arg(&next).output().unwrap();
                assert!(signed.status.success(), "{}", String::from_utf8_lossy(&signed.stderr));
            }
            filetime::set_file_mtime(&next, filetime::FileTime::from_unix_time(written, 0)).unwrap();
            std::fs::rename(&next, directory.join(name)).unwrap();
        }
        directory.join(common::kache_binary().file_name().unwrap())
    }

    fn command(&self, kache: &Path) -> Command {
        let mut command = common::hermetic_command(kache, &self.path("cache"), Some(&self.path("config.toml")));
        common::patient_command(&mut command)
            .env("KACHE_RUNTIME_DIR", self.path("rt"))
            .env("KACHE_LOG", "kache=debug")
            .env("HOME", self.root.path())
            .env_remove("KACHE_DISABLED")
            .current_dir(self.root.path());
        command
    }

    fn compiling(&self, kache: &Path, unit: &str) -> Child {
        self.command(kache)
            .arg(self.path("gcc"))
            .args(["-c", &format!("{unit}.c"), "-o", &format!("{unit}.o")])
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    /// Whether the compile found the daemon of another build.
    fn compile(&self, kache: &Path, unit: &str) -> bool {
        finished(self.compiling(kache, unit), &self.path(unit).with_extension("o"))
    }

    fn daemon(&self) -> u32 {
        let state: deser_value::Value =
            deser_json::from_slice(&std::fs::read(self.path("rt/daemon.state.json")).unwrap()).unwrap();
        u32::try_from(state["pid"].as_u64().unwrap()).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::write(self.path("finish"), "");
        common::stop_daemon(self.command(&common::kache_binary()).args(["daemon", "stop"]), &self.path("rt"));
    }
}

fn finished(compile: Child, object: &Path) -> bool {
    let output = compile.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{said}");
    assert!(object.exists(), "{said}");
    said.contains(LOCALLY)
}

#[test]
fn an_update_replaces_the_daemon_once_its_last_compile_is_done() {
    common::build_kache();
    let fixture = Fixture::new();
    let kache = fixture.install("bin", true, 1_700_000_000);
    assert!(!fixture.compile(&kache, "one"));
    let old = fixture.daemon();
    let slow = fixture.compiling(&kache, "slow");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !fixture.path("started").exists() {
        assert!(Instant::now() < deadline, "the slow compile did not start");
        std::thread::sleep(Duration::from_millis(5));
    }

    fixture.install("bin", false, 1_700_000_100);
    assert!(fixture.compile(&kache, "two"), "the new build used the old daemon");
    assert_eq!(fixture.daemon(), old, "the old daemon still compiles");
    std::fs::write(fixture.path("finish"), "").unwrap();
    finished(slow, &fixture.path("slow.o"));

    // Its last reply is out before the daemon counts the compile as done.
    let deadline = Instant::now() + Duration::from_secs(60);
    while fixture.compile(&kache, "three") {
        assert!(Instant::now() < deadline, "the idle daemon of the old build stayed");
    }
    let new = fixture.daemon();
    assert_ne!(new, old);
    assert!(!common::process_is_running(old));
    assert!(!fixture.compile(&kache, "four"));
    assert_eq!(fixture.daemon(), new);
}

#[test]
fn two_builds_in_use_leave_the_daemon_to_the_first() {
    common::build_kache();
    let fixture = Fixture::new();
    let first = fixture.install("first", true, 1_700_000_000);
    let second = fixture.install("second", false, 1_700_000_100);
    let copy = fixture.install("copy", true, 1_700_000_200);
    assert!(!fixture.compile(&first, "one"));
    let daemon = fixture.daemon();
    for (kache, unit, locally) in
        [(&second, "two", true), (&first, "three", false), (&copy, "four", false), (&second, "five", true), (&first, "two", false)]
    {
        assert_eq!(fixture.compile(kache, unit), locally, "{} compiles {unit}", kache.display());
        assert_eq!(fixture.daemon(), daemon, "{} compiled {unit}", kache.display());
    }
    let said = fixture.command(&second).args(["daemon", "start"]).output().unwrap();
    let said = String::from_utf8_lossy(&said.stderr).into_owned() + &String::from_utf8_lossy(&said.stdout);
    assert!(said.contains("another kache build"), "{said}");
    assert_eq!(fixture.daemon(), daemon);

    // Asked for by name, it is replaced.
    assert!(fixture.command(&second).args(["daemon", "restart"]).status().unwrap().success());
    assert_ne!(fixture.daemon(), daemon);
    assert!(!fixture.compile(&second, "one"));
}
