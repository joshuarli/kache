#![cfg(unix)]

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::SystemTime;

struct Project {
    _daemon: common::DaemonGuard,
    temp: tempfile::TempDir,
    kache: PathBuf,
}

impl Project {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("cache")).unwrap();
        let kache = common::kache_binary();
        let project = Self { _daemon: common::DaemonGuard::new(&kache, root.join("cache")), temp, kache };
        project.write("kache.toml", "");
        project.write("ws/Cargo.toml", "[workspace]\nmembers = [\"app\", \"dep\"]\nresolver = \"2\"\n");
        project.write("ws/app/Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ndep = { path = \"../dep\" }\n\n[features]\nextra = [\"dep/extra\"]\n");
        project.write("ws/app/src/main.rs", "fn main() {\n    println!(\"{}\", dep::value());\n}\n");
        project.write("ws/dep/Cargo.toml", &dep_manifest("0.1.0"));
        project.write("ws/dep/src/lib.rs", "pub fn value() -> u32 {\n    if cfg!(feature = \"extra\") { 2 } else { 1 }\n}\n");
        common::settle_writes(&[&project.root().join("ws")]);
        project
    }

    fn root(&self) -> PathBuf {
        self.temp.path().canonicalize().unwrap()
    }

    fn write(&self, relative: &str, content: &str) {
        let path = self.root().join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn target(&self) -> PathBuf {
        self.root().join("target")
    }

    fn profile(&self) -> PathBuf {
        self.target().join("debug")
    }

    fn cache(&self) -> PathBuf {
        self.root().join("cache")
    }

    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = common::hermetic_command(program, &self.cache(), Some(&self.root().join("kache.toml")));
        command
            .current_dir(self.root().join("ws"))
            .env("RUSTC_WRAPPER", &self.kache)
            .env("CARGO", env!("CARGO"))
            .env("CARGO_TARGET_DIR", self.target())
            .env("CARGO_TERM_COLOR", "never")
            .env("CARGO_INCREMENTAL", "1")
            .env_remove("CARGO_BUILD_BUILD_DIR")
            .env_remove("CARGO_LOG")
            .env_remove(KACHE_FAULT);
        command
    }

    fn kache(&self, args: &[&str]) -> Run {
        Run(self.command(&self.kache).args(args).output().unwrap())
    }

    fn run(&self, flags: &[&str], cargo: &[&str]) -> Run {
        let mut command = self.command(&self.kache);
        command.args(["cargo-gc", "run"]).args(flags).arg("--").args(cargo).arg("--offline");
        Run(command.output().unwrap())
    }

    fn collect_json(&self, flags: &[&str]) -> deser_value::Value {
        let target = self.target();
        let run = self.kache(&[&["--json", "cargo-gc", "collect", "--target-dir", target.to_str().unwrap()], flags].concat()).ok();
        deser_json::from_slice(&run.0.stdout).unwrap()
    }

    fn cargo(&self, args: &[&str]) -> Run {
        Run(self.command(env!("CARGO")).args(args).arg("--offline").output().unwrap())
    }

    fn units(&self, package: &str) -> BTreeSet<String> {
        let mut units = BTreeSet::new();
        let package_dir = self.profile().join("build").join(package);
        for entry in fs::read_dir(&package_dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_hash(&name) && entry.path().join("fingerprint").is_dir() {
                units.insert(name);
            }
        }
        for entry in fs::read_dir(self.profile().join(".fingerprint")).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(hash) = name.strip_prefix(package).and_then(|rest| rest.strip_prefix('-')).filter(|hash| is_hash(hash)) {
                units.insert(hash.to_owned());
            }
        }
        units
    }

    fn incremental_caches(&self) -> BTreeSet<String> {
        fs::read_dir(self.profile().join("incremental")).into_iter().flatten().flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect()
    }

    fn dep_hits(&self) -> usize {
        let events = fs::read_to_string(self.cache().join("events.jsonl")).unwrap_or_default();
        events.lines().filter_map(|line| deser_json::from_str::<deser_value::Value>(line).ok()).filter(|event| event["crate_name"] == "dep" && event["result"] == "local_hit").count()
    }
}

const KACHE_FAULT: &str = "KACHE_CARGO_GC_TEST_FAULT";

fn dep_manifest(version: &str) -> String {
    format!("[package]\nname = \"dep\"\nversion = \"{version}\"\nedition = \"2021\"\n\n[features]\nextra = []\n")
}

fn is_hash(name: &str) -> bool {
    name.len() == 16 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

struct Run(Output);

impl Run {
    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.0.stderr).into_owned()
    }

    fn stdout(&self) -> String {
        String::from_utf8_lossy(&self.0.stdout).into_owned()
    }

    fn ok(self) -> Self {
        assert!(self.0.status.success(), "failed: {}\n{}\n{}", self.0.status, self.stdout(), self.stderr());
        self
    }
}

fn listing(root: &Path, skip: Option<&Path>) -> BTreeMap<PathBuf, (u64, SystemTime)> {
    fn visit(root: &Path, dir: &Path, skip: Option<&Path>, result: &mut BTreeMap<PathBuf, (u64, SystemTime)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if Some(path.as_path()) == skip {
                continue;
            }
            let metadata = fs::symlink_metadata(&path).unwrap();
            result.insert(path.strip_prefix(root).unwrap().to_path_buf(), (metadata.len(), metadata.modified().unwrap()));
            if metadata.is_dir() {
                visit(root, &path, skip, result);
            }
        }
    }
    let mut result = BTreeMap::new();
    visit(root, root, skip, &mut result);
    result
}

fn removal_keys(document: &deser_value::Value) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    for profile in document["profiles"].as_seq().unwrap().iter() {
        for removal in profile["removals"].as_seq().unwrap().iter() {
            keys.insert(removal["artifact"].as_str().unwrap().to_owned());
        }
    }
    keys
}

fn outcome(document: &deser_value::Value) -> String {
    let profiles = document["profiles"].as_seq().unwrap();
    assert_eq!(profiles.len(), 1, "{document:?}");
    profiles.iter().next().unwrap()["outcome"].as_str().unwrap().to_owned()
}

#[test]
fn a_dependency_bump_removes_the_old_version_and_reverting_restores_it_from_the_cache() {
    let project = Project::new();
    project.run(&[], &["build"]).ok();
    let old_dep = project.units("dep");
    let old_app = project.units("app");
    assert_eq!((old_dep.len(), old_app.len()), (1, 1), "{old_dep:?} {old_app:?}");

    let had_auto = project.profile().join("incremental.kache-auto").is_dir();
    project.write("ws/dep/Cargo.toml", &dep_manifest("0.2.0"));
    let bumped = project.run(&[], &["build"]).ok();
    assert!(bumped.stderr().contains("Compiling dep v0.2.0"), "{}", bumped.stderr());
    assert!(bumped.stderr().contains("Collected 2 stale units"), "{}", bumped.stderr());
    let new_dep = project.units("dep");
    let new_app = project.units("app");
    assert_eq!(new_dep.len(), 1, "{new_dep:?}");
    assert!(new_dep.is_disjoint(&old_dep), "the 0.1.0 unit of dep is still there: {new_dep:?}");
    assert_eq!(new_app.len(), 1, "{new_app:?}");
    assert!(new_app.is_disjoint(&old_app), "the app unit built on dep 0.1.0 is still there: {new_app:?}");
    assert!(project.profile().join("app").is_file(), "the uplifted binary was removed");
    assert_eq!(project.profile().join("incremental.kache-auto").is_dir(), had_auto, "incremental.kache-auto was removed");
    assert_eq!(project.cargo(&["run", "-q"]).ok().stdout(), "1\n");

    let hits = project.dep_hits();
    project.write("ws/dep/Cargo.toml", &dep_manifest("0.1.0"));
    let reverted = project.run(&[], &["build"]).ok();
    assert!(reverted.stderr().contains("Compiling dep v0.1.0"), "{}", reverted.stderr());
    assert_eq!(project.units("dep"), old_dep, "{}", reverted.stderr());
    assert_eq!(project.units("app"), old_app, "{}", reverted.stderr());
    assert!(project.dep_hits() > hits, "dep 0.1.0 was not restored from the kache cache: {}", fs::read_to_string(project.cache().join("events.jsonl")).unwrap_or_default());
}

#[test]
fn nothing_is_removed_while_cargo_holds_the_build_directory_lock() {
    let project = Project::new();
    project.run(&[], &["build"]).ok();
    project.run(&[], &["build", "--features", "extra"]).ok();
    let units = project.units("dep");
    assert_eq!(units.len(), 2);
    let before = listing(&project.target(), Some(&project.profile().join(".kache-gc")));
    let open = |name: &str| File::options().read(true).write(true).open(project.profile().join(name)).unwrap();
    for (name, shared) in [(".cargo-build-lock", false), (".cargo-lock", true)] {
        let lock = open(name);
        if shared { lock.lock_shared().unwrap() } else { lock.lock().unwrap() }
        let document = project.collect_json(&["--keep", "1", "--lock-timeout", "1"]);
        assert_eq!(outcome(&document), "skipped_cargo_lock_held", "{name}: {document:?}");
        assert!(!removal_keys(&document).is_empty(), "{document:?}");
        let target = project.target();
        let human = project.kache(&["cargo-gc", "collect", "--keep", "1", "--lock-timeout", "0", "--target-dir", target.to_str().unwrap()]).ok();
        assert!(human.stderr().contains("Skipped") && human.stderr().contains("Cargo held its build-directory lock"), "{}", human.stderr());
        assert_eq!(project.units("dep"), units);
        assert_eq!(listing(&project.target(), Some(&project.profile().join(".kache-gc"))), before, "{name} held, but files changed");
        drop(lock);
    }
    let document = project.collect_json(&["--keep", "1", "--lock-timeout", "1"]);
    assert_eq!(outcome(&document), "removed", "{document:?}");
    assert_eq!(project.units("dep").len(), 1);
}

#[test]
fn a_cargo_whose_log_names_no_units_is_warned_about_and_nothing_is_removed() {
    use std::os::unix::fs::PermissionsExt;
    let project = Project::new();
    project.run(&[], &["build"]).ok();
    project.run(&[], &["build", "--features", "app/extra"]).ok();
    let units = project.units("dep");
    assert_eq!(units.len(), 2);
    let silent = project.root().join("silent-cargo");
    fs::write(&silent, format!("#!/bin/sh\nunset CARGO_LOG\nexec '{}' \"$@\"\n", env!("CARGO"))).unwrap();
    fs::set_permissions(&silent, fs::Permissions::from_mode(0o755)).unwrap();
    project.write("ws/dep/src/lib.rs", "pub fn value() -> u32 {\n    3\n}\n");
    common::settle_writes(&[&project.root().join("ws")]);
    let caches = project.incremental_caches();
    let mut command = project.command(&project.kache);
    command.env("CARGO", &silent).args(["cargo-gc", "run", "--keep", "1", "--", "build", "--offline"]);
    let run = Run(command.output().unwrap()).ok();
    assert!(run.stderr().contains("warning: kache cargo-gc: Cargo built units its log did not name"), "{}", run.stderr());
    assert!(run.stderr().contains("Compiling dep"), "{}", run.stderr());
    assert_eq!(project.units("dep"), units, "nothing removed");
    assert_eq!(project.units("app").len(), 2);
    assert_eq!(project.incremental_caches(), caches);

    let partial = project.root().join("partial-cargo");
    fs::write(&partial, format!("#!/bin/sh\nexec 3>&1\n'{}' \"$@\" 2>&1 >&3 3>&- | grep -v '/build/dep/' >&2\n", env!("CARGO"))).unwrap();
    fs::set_permissions(&partial, fs::Permissions::from_mode(0o755)).unwrap();
    project.write("ws/dep/src/lib.rs", "pub fn value() -> u32 {\n    4\n}\n");
    common::settle_writes(&[&project.root().join("ws")]);
    let mut command = project.command(&project.kache);
    command.env("CARGO", &partial).args(["cargo-gc", "run", "--keep", "1", "--", "build", "--offline"]);
    let run = Run(command.output().unwrap()).ok();
    assert!(run.stderr().contains("Cargo built 1 units in") && run.stderr().contains("that its log did not name"), "{}", run.stderr());
    assert_eq!(project.units("dep"), units, "nothing removed");
    assert_eq!(project.units("app").len(), 2);
}

#[test]
fn a_lost_state_directory_removes_nothing_on_the_next_collect() {
    let project = Project::new();
    project.run(&[], &["build"]).ok();
    project.run(&[], &["build", "--features", "extra"]).ok();
    let planned = project.collect_json(&["--keep", "1", "--dry-run"]);
    assert!(removal_keys(&planned).iter().any(|key| key.starts_with("build/dep/")), "{planned:?}");
    fs::remove_dir_all(project.profile().join(".kache-gc")).unwrap();
    let files = || {
        let mut files = listing(&project.target(), Some(&project.profile().join(".kache-gc")));
        files.remove(Path::new("debug"));
        files
    };
    let before = files();
    let document = project.collect_json(&["--keep", "1"]);
    assert!(matches!(outcome(&document).as_str(), "adopting" | "nothing_due"), "{document:?}");
    assert!(removal_keys(&document).is_empty(), "{document:?}");
    assert_eq!(files(), before);
    assert_eq!(project.units("dep").len(), 2);
    let again = project.collect_json(&["--keep", "1"]);
    assert!(removal_keys(&again).is_empty(), "{again:?}");
}

#[test]
fn a_dry_run_lists_candidates_and_changes_nothing() {
    let project = Project::new();
    project.run(&[], &["build"]).ok();
    project.run(&[], &["build", "--features", "extra"]).ok();
    let before = listing(&project.target(), None);
    let document = project.collect_json(&["--keep", "1", "--dry-run"]);
    assert_eq!(outcome(&document), "planned", "{document:?}");
    assert_eq!(document["dry_run"], true);
    let keys = removal_keys(&document);
    let old: BTreeSet<String> = project.units("dep").into_iter().filter(|hash| keys.contains(&format!("build/dep/{hash}"))).collect();
    assert_eq!(old.len(), 1, "{keys:?}");
    let target = project.target();
    let human = project.kache(&["cargo-gc", "collect", "--keep", "1", "--dry-run", "--target-dir", target.to_str().unwrap()]).ok();
    assert!(human.stderr().contains(&format!("Would remove dep-{}", old.iter().next().unwrap())), "{}", human.stderr());
    assert!(human.stderr().contains("Would collect"), "{}", human.stderr());
    assert_eq!(listing(&project.target(), None), before, "a dry run changed the build directory");
}

#[test]
fn units_no_recent_generation_used_are_collected() {
    let project = Project::new();
    project.run(&["--keep", "1"], &["build"]).ok();
    assert_eq!(project.units("dep").len(), 1);
    let run = project.run(&["--keep", "1"], &["build", "--features", "extra"]).ok();
    assert!(run.stderr().contains("Collected"), "{}", run.stderr());
    assert_eq!(project.units("dep").len(), 1);
    assert_eq!(project.units("app").len(), 1);
    let rebuild = project.cargo(&["build", "--features", "extra"]).ok();
    assert!(!rebuild.stderr().contains("Compiling"), "{}", rebuild.stderr());
}

#[test]
fn switching_between_known_configurations_ages_nothing() {
    let project = Project::new();
    project.run(&[], &["build"]).ok();
    project.run(&[], &["build", "--features", "extra"]).ok();
    for _ in 0..3 {
        project.run(&["--keep", "1"], &["build"]).ok();
        project.run(&["--keep", "1"], &["build", "--features", "extra"]).ok();
    }
    assert_eq!(project.units("dep").len(), 2);
    let document = project.collect_json(&["--dry-run", "--keep", "2"]);
    assert_eq!(document["profiles"].as_seq().unwrap().iter().next().unwrap()["generation"], 2, "{document:?}");
    assert!(removal_keys(&document).is_empty(), "{document:?}");
}

#[test]
fn builds_outside_kache_count_as_use_when_they_write_units() {
    let project = Project::new();
    project.run(&[], &["build"]).ok();
    project.cargo(&["build", "--features", "extra"]).ok();
    let target = project.target();
    project.kache(&["cargo-gc", "collect", "--keep", "1", "--target-dir", target.to_str().unwrap()]).ok();
    assert_eq!(project.units("dep").len(), 1);
    let rebuild = project.cargo(&["build", "--features", "extra"]).ok();
    assert!(!rebuild.stderr().contains("Compiling"), "{}", rebuild.stderr());
}

#[test]
fn cargo_output_and_exit_status_pass_through() {
    let project = Project::new();
    let run = project.run(&[], &["run"]).ok();
    assert_eq!(run.stdout(), "1\n");
    assert!(run.stderr().contains("Compiling dep"), "{}", run.stderr());
    for leak in ["fingerprint", "Caused by", "DEBUG", " INFO "] {
        assert!(!run.stderr().contains(leak), "{leak:?} leaked:\n{}", run.stderr());
    }
    project.write("ws/dep/src/lib.rs", "pub fn value() -> u32 { nope }\n");
    let failed = project.run(&[], &["build"]);
    assert_eq!(failed.0.status.code(), Some(101), "{}", failed.stderr());
    assert!(failed.stderr().contains("error"), "{}", failed.stderr());
}

#[test]
fn in_a_terminal_cargo_still_colors_its_output() {
    use std::io::Read;
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::process::Stdio;
    let project = Project::new();
    let (mut primary, mut secondary) = (-1, -1);
    // SAFETY: both descriptor pointers are valid; openpty accepts a null name, termios and size.
    let opened = unsafe { libc::openpty(&mut primary, &mut secondary, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) };
    assert_eq!(opened, 0, "openpty failed");
    // SAFETY: openpty returned an open descriptor that nothing else owns.
    let primary = unsafe { File::from_raw_fd(primary) };
    // SAFETY: as for the primary.
    let secondary = unsafe { OwnedFd::from_raw_fd(secondary) };
    let mut command = project.command(&project.kache);
    command
        .args(["cargo-gc", "run", "--", "build", "--offline"])
        .env_remove("CARGO_TERM_COLOR")
        .env_remove("NO_COLOR")
        .stderr(Stdio::from(secondary));
    let mut child = command.spawn().unwrap();
    drop(command);
    let reader = std::thread::spawn(move || {
        let mut primary = primary;
        let mut out = Vec::new();
        let mut buffer = [0u8; 4096];
        while let Ok(read @ 1..) = primary.read(&mut buffer) {
            out.extend_from_slice(&buffer[..read]);
        }
        String::from_utf8_lossy(&out).into_owned()
    });
    assert!(child.wait().unwrap().success());
    let stderr = reader.join().unwrap();
    assert!(stderr.contains("\x1b["), "no colors: {stderr:?}");
    assert!(stderr.contains("Compiling"), "{stderr:?}");
    for leak in ["fingerprint", "Caused by", "DEBUG"] {
        assert!(!stderr.contains(leak), "{leak:?} leaked: {stderr:?}");
    }
}

struct LegacyTree {
    root: PathBuf,
    profile: PathBuf,
}

const HASH_A: &str = "0123456789abcdef";
const HASH_B: &str = "fedcba9876543210";

impl LegacyTree {
    fn new(root: &Path) -> Self {
        let profile = root.join("target/debug");
        let tree = Self { root: root.to_path_buf(), profile };
        for file in [".cargo-lock", "demo", "doc/dep/index.html", "tmp/scratch", "incremental.kache-auto/dep/state", "deps/unrelated.d"] {
            tree.write(file);
        }
        for hash in [HASH_A, HASH_B] {
            for file in [format!(".fingerprint/dep-{hash}/invoked.timestamp"), format!(".fingerprint/dep-{hash}/lib-dep"), format!("deps/libdep-{hash}.rlib"), format!("deps/dep-{hash}.d"), format!("build/dep-{hash}/out/generated.rs"), format!("examples/demo-{hash}")] {
                tree.write(&file);
            }
        }
        tree
    }

    fn write(&self, relative: &str) {
        let path = self.profile.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, relative).unwrap();
    }

    fn unit_paths(&self, hash: &str) -> Vec<PathBuf> {
        [format!(".fingerprint/dep-{hash}"), format!("deps/libdep-{hash}.rlib"), format!("deps/dep-{hash}.d"), format!("build/dep-{hash}"), format!("examples/demo-{hash}")].into_iter().map(|path| self.profile.join(path)).collect()
    }

    fn shared(&self) -> Vec<PathBuf> {
        ["deps", "build", "examples", ".fingerprint", "demo", "doc/dep/index.html", "tmp/scratch", "incremental.kache-auto/dep/state", "deps/unrelated.d", ".cargo-lock"].into_iter().map(|path| self.profile.join(path)).collect()
    }

    fn collect(&self, kache: &Path, args: &[&str], fault: bool) -> Run {
        let mut command = common::hermetic_command(kache, &self.root.join("cache"), Some(&self.root.join("kache.toml")));
        command.args(["cargo-gc", "collect", "--target-dir"]).arg(self.root.join("target")).args(args).env_remove(KACHE_FAULT);
        if fault {
            command.env(KACHE_FAULT, "after-legacy-fingerprint");
        }
        Run(command.output().unwrap())
    }

    fn make_b_used_since_the_last_collect(&self) {
        let stamp = self.profile.join(format!(".fingerprint/dep-{HASH_B}/invoked.timestamp"));
        File::options().write(true).open(stamp).unwrap().set_modified(SystemTime::now() + std::time::Duration::from_secs(1)).unwrap();
    }

    fn trash_runs(&self) -> Vec<PathBuf> {
        fs::read_dir(self.profile.join(".kache-gc/trash")).into_iter().flatten().flatten().map(|entry| entry.path()).collect()
    }
}

#[test]
fn a_legacy_unit_goes_fingerprint_first_and_a_stop_after_the_fingerprint_leaves_only_orphans() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::write(root.join("kache.toml"), "").unwrap();
    let kache = common::kache_binary();

    let clean = LegacyTree::new(&root.join("clean"));
    fs::write(clean.root.join("kache.toml"), "").unwrap();
    clean.collect(&kache, &[], false).ok();
    clean.make_b_used_since_the_last_collect();
    let removed = clean.collect(&kache, &["--keep", "1"], false).ok();
    assert!(removed.stderr().contains("Collected 1 stale unit"), "{}", removed.stderr());
    for path in clean.unit_paths(HASH_A) {
        assert!(fs::symlink_metadata(&path).is_err(), "{} is still there", path.display());
    }
    for path in clean.unit_paths(HASH_B).into_iter().chain(clean.shared()) {
        assert!(path.exists(), "{} was removed", path.display());
    }
    assert!(clean.trash_runs().is_empty(), "{:?}", clean.trash_runs());

    let faulted = LegacyTree::new(&root.join("faulted"));
    fs::write(faulted.root.join("kache.toml"), "").unwrap();
    faulted.collect(&kache, &[], false).ok();
    faulted.make_b_used_since_the_last_collect();
    let stopped = faulted.collect(&kache, &["--keep", "1"], true);
    assert_eq!(stopped.0.status.code(), Some(1), "{}", stopped.stderr());
    assert!(stopped.stderr().contains(KACHE_FAULT), "{}", stopped.stderr());
    let paths = faulted.unit_paths(HASH_A);
    assert!(!paths[0].exists(), "the fingerprint, the commit point, was not moved first");
    for path in &paths[1..] {
        assert!(path.exists(), "{} moved after the stop", path.display());
    }
    let runs = faulted.trash_runs();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert!(runs[0].join("0/lib-dep").is_file(), "the trash does not hold the fingerprint: {runs:?}");
    for path in faulted.unit_paths(HASH_B).into_iter().chain(faulted.shared()) {
        assert!(path.exists(), "{} was removed", path.display());
    }

    let planned = faulted.collect(&kache, &["--keep", "1", "--dry-run"], false).ok();
    assert!(!planned.stderr().contains(&format!("dep-{HASH_A}")), "a unit without its fingerprint is still recognized: {}", planned.stderr());
    faulted.collect(&kache, &["--keep", "1"], false).ok();
    assert!(faulted.trash_runs().is_empty(), "the interrupted run's trash was not emptied: {:?}", faulted.trash_runs());
    for path in paths[1..].iter().chain(faulted.unit_paths(HASH_B).iter()).chain(faulted.shared().iter()) {
        assert!(path.exists(), "{} was removed though no unit claims it", path.display());
    }
}
