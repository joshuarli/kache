#![cfg(unix)]

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use deser_value::Value;
use filetime::FileTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    PerUnit,
    Legacy,
}

struct Project {
    _daemon: common::DaemonGuard,
    temp: tempfile::TempDir,
    kache: PathBuf,
    layout: Layout,
    mtime: std::cell::Cell<i64>,
}

impl Project {
    fn new(layout: Layout) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("cache")).unwrap();
        let kache = common::kache_binary();
        let future = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64 + 3_600;
        let project = Self { _daemon: common::DaemonGuard::new(&kache, root.join("cache")), temp, kache, layout, mtime: std::cell::Cell::new(future) };
        project.write("kache.toml", "");
        project.write("ws/Cargo.toml", "[workspace]\nmembers = [\"app\", \"dep\"]\nresolver = \"2\"\n");
        project.write("ws/app/Cargo.toml", "[package]\nname = \"gc-app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ngc-dep = { path = \"../dep\" }\n\n[features]\nextra = [\"gc-dep/extra\"]\nmore = [\"gc-dep/more\"]\n");
        project.write("ws/app/src/main.rs", "fn main() {\n    println!(\"{}\", gc_dep::value());\n}\n");
        project.write("ws/dep/Cargo.toml", "[package]\nname = \"gc-dep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[features]\nextra = []\nmore = []\n");
        project.write("ws/dep/src/lib.rs", &dep_source(1));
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

    fn edit_dep(&self, answer: u32) {
        let source = self.root().join("ws/dep/src/lib.rs");
        fs::write(&source, dep_source(answer)).unwrap();
        let mtime = self.mtime.get() + 1;
        self.mtime.set(mtime);
        filetime::set_file_mtime(&source, FileTime::from_unix_time(mtime, 0)).unwrap();
        common::settle_writes(&[&self.root().join("ws")]);
    }

    fn restamp_dep_now(&self) {
        filetime::set_file_mtime(self.root().join("ws/dep/src/lib.rs"), FileTime::now()).unwrap();
        common::settle_writes(&[&self.root().join("ws")]);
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
            .env_remove("CARGO_PRIMARY_PACKAGE")
            .env_remove("RUSTC_WORKSPACE_WRAPPER")
            .env_remove("KACHE_DISABLED");
        match self.layout {
            Layout::PerUnit => command.env_remove("CARGO_UNSTABLE_BUILD_DIR_NEW_LAYOUT"),
            Layout::Legacy => command.env("CARGO_UNSTABLE_BUILD_DIR_NEW_LAYOUT", "false"),
        };
        command
    }

    fn run(&self, flags: &[&str], cargo: &[&str]) -> Run {
        let mut command = self.command(&self.kache);
        command.args(["cargo-gc", "run"]).args(flags).arg("--").args(cargo).arg("--offline");
        Run(command.output().unwrap()).ok()
    }

    fn cargo(&self, args: &[&str]) -> Run {
        Run(self.command(env!("CARGO")).args(args).arg("--offline").output().unwrap()).ok()
    }

    fn collect(&self, flags: &[&str]) -> Run {
        let target = self.target();
        Run(self.command(&self.kache).args(["cargo-gc", "collect", "--target-dir", target.to_str().unwrap()]).args(flags).output().unwrap()).ok()
    }

    fn collect_json(&self, flags: &[&str]) -> Value {
        let target = self.target();
        let run = Run(self.command(&self.kache).args(["--json", "cargo-gc", "collect", "--target-dir", target.to_str().unwrap()]).args(flags).output().unwrap()).ok();
        let document: Value = deser_json::from_slice(&run.0.stdout).unwrap();
        let profiles = document["profiles"].as_seq().unwrap();
        assert_eq!(profiles.len(), 1, "{document:?}");
        profiles.iter().next().unwrap().clone()
    }

    fn units(&self, package: &str) -> BTreeSet<String> {
        let mut units = BTreeSet::new();
        for entry in fs::read_dir(self.profile().join("build").join(package)).into_iter().flatten().flatten() {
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

    fn only_unit(&self, package: &str) -> String {
        let units = self.units(package);
        assert_eq!(units.len(), 1, "{package}: {units:?}");
        units.into_iter().next().unwrap()
    }

    fn fingerprint_dir(&self, package: &str, hash: &str) -> String {
        match self.layout {
            Layout::PerUnit => format!("build/{package}/{hash}/fingerprint"),
            Layout::Legacy => format!(".fingerprint/{package}-{hash}"),
        }
    }

    fn unit_key(&self, package: &str, hash: &str) -> String {
        match self.layout {
            Layout::PerUnit => format!("build/{package}/{hash}"),
            Layout::Legacy => format!(".fingerprint/{package}-{hash}"),
        }
    }

    fn states(&self) -> BTreeMap<PathBuf, Option<String>> {
        let mut states = BTreeMap::new();
        for entry in fs::read_dir(self.profile().join("incremental.kache-auto/v3")).into_iter().flatten().flatten() {
            let marker = fs::read(entry.path().join("cargo-unit.json")).ok().and_then(|bytes| deser_json::from_slice::<Value>(&bytes).ok());
            states.insert(entry.path(), marker.and_then(|marker| marker["fingerprint"].as_str().map(str::to_owned)));
        }
        states
    }

    fn state_of(&self, package: &str, hash: &str) -> PathBuf {
        let fingerprint = self.fingerprint_dir(package, hash);
        let found: Vec<PathBuf> = self.states().into_iter().filter(|(_, marker)| marker.as_deref() == Some(fingerprint.as_str())).map(|(dir, _)| dir).collect();
        assert_eq!(found.len(), 1, "no single kache-auto state names {fingerprint}: {:?}", self.states());
        found.into_iter().next().unwrap()
    }

    fn events(&self, crate_name: &str) -> Vec<Value> {
        let events = fs::read_to_string(self.cache().join("events.jsonl")).unwrap_or_default();
        events.lines().filter_map(|line| deser_json::from_str::<Value>(line).ok()).filter(|event| event["crate_name"] == crate_name).collect()
    }

    fn last_event(&self, crate_name: &str) -> Value {
        self.events(crate_name).pop().unwrap_or_else(|| panic!("no event for {crate_name}"))
    }

    fn assert_layout(&self) {
        let legacy = self.profile().join(".fingerprint").is_dir();
        assert_eq!(legacy, self.layout == Layout::Legacy, "Cargo did not use the {:?} layout", self.layout);
    }

    fn app_prints(&self) -> String {
        let output = Command::new(self.profile().join("gc-app")).output().unwrap();
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }
}

fn dep_source(answer: u32) -> String {
    format!("pub fn value() -> u32 {{\n    {answer} + if cfg!(feature = \"extra\") {{ 100 }} else {{ 0 }} + if cfg!(feature = \"more\") {{ 1000 }} else {{ 0 }}\n}}\n")
}

fn is_hash(name: &str) -> bool {
    name.len() == 16 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

struct Run(Output);

impl Run {
    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.0.stderr).into_owned()
    }

    fn ok(self) -> Self {
        assert!(self.0.status.success(), "failed: {}\n{}\n{}", self.0.status, String::from_utf8_lossy(&self.0.stdout), self.stderr());
        self
    }
}

#[track_caller]
fn assert_passthrough(event: &Value, reason: &str) {
    assert_eq!(event["result"], "passthrough", "{event:#?}");
    assert!(event["passthrough_reason"].as_str().is_some_and(|value| value.contains(reason)), "expected {reason:?}: {event:#?}");
}

fn nonempty_dir(path: &Path) -> bool {
    fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_some())
}

fn kache_auto_removals(profile: &Value) -> BTreeMap<String, Value> {
    profile["removals"].as_seq().unwrap().iter().filter(|removal| removal["kind"] == "kache_auto").map(|removal| (removal["artifact"].as_str().unwrap().to_owned(), removal.clone())).collect()
}

fn artifact_key(state: &Path) -> String {
    let name = state.file_name().unwrap().to_str().unwrap();
    format!("incremental.kache-auto/v3/{name}")
}

fn listing(root: &Path) -> BTreeMap<PathBuf, (u64, SystemTime)> {
    fn visit(root: &Path, dir: &Path, result: &mut BTreeMap<PathBuf, (u64, SystemTime)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let metadata = fs::symlink_metadata(&path).unwrap();
            result.insert(path.strip_prefix(root).unwrap().to_path_buf(), (metadata.len(), metadata.modified().unwrap()));
            if metadata.is_dir() {
                visit(root, &path, result);
            }
        }
    }
    let mut result = BTreeMap::new();
    visit(root, root, &mut result);
    result
}

fn edited_in_two_configurations(project: &Project) {
    project.run(&[], &["build"]);
    project.assert_layout();
    project.edit_dep(2);
    project.run(&[], &["build"]);
    assert_passthrough(&project.last_event("gc_dep"), "adaptive seed");
    project.edit_dep(3);
    project.run(&[], &["build"]);
    assert_passthrough(&project.last_event("gc_dep"), "adaptive active");
    assert_eq!(project.app_prints(), "3");

    project.restamp_dep_now();
    project.run(&[], &["build", "--features", "extra"]);
    project.edit_dep(4);
    project.run(&[], &["build", "--features", "extra"]);
    assert_passthrough(&project.last_event("gc_dep"), "adaptive seed");
    project.edit_dep(5);
    project.run(&[], &["build", "--features", "extra"]);
    assert_passthrough(&project.last_event("gc_dep"), "adaptive active");
    assert_eq!(project.app_prints(), "105");
}

fn the_old_units_state_goes_and_the_current_units_stays_and_is_reused(layout: Layout) {
    let project = Project::new(layout);
    project.run(&[], &["build"]);
    let (old_dep, old_app) = (project.only_unit("gc-dep"), project.only_unit("gc-app"));
    edited_in_two_configurations(&project);
    let units = project.units("gc-dep");
    let new_dep = units.iter().find(|hash| **hash != old_dep).unwrap().clone();
    let new_app = project.units("gc-app").into_iter().find(|hash| *hash != old_app).unwrap();
    let old_states = [project.state_of("gc-dep", &old_dep), project.state_of("gc-app", &old_app)];
    let new_states = [project.state_of("gc-dep", &new_dep), project.state_of("gc-app", &new_app)];
    for state in old_states.iter().chain(&new_states) {
        assert!(nonempty_dir(&state.join("rustc")), "{} holds no rustc incremental state", state.display());
    }

    let collected = project.collect_json(&["--keep", "1"]);
    assert_eq!(collected["outcome"], "removed", "{collected:?}");
    let removals = kache_auto_removals(&collected);
    let expected: BTreeMap<String, String> = [(&old_states[0], project.unit_key("gc-dep", &old_dep)), (&old_states[1], project.unit_key("gc-app", &old_app))].into_iter().map(|(state, unit)| (artifact_key(state), unit)).collect();
    assert_eq!(removals.keys().cloned().collect::<BTreeSet<_>>(), expected.keys().cloned().collect(), "{collected:?}");
    let mut bytes = 0;
    for (artifact, removal) in &removals {
        assert_eq!(removal["unit"].as_str(), Some(expected[artifact].as_str()), "{removal:?}");
        assert_eq!(removal["reason"], "aged", "{removal:?}");
        assert_eq!(removal["last_used_generations_ago"], 1, "{removal:?}");
        bytes += removal["bytes"].as_u64().unwrap();
    }
    assert!(bytes > 0, "{collected:?}");
    assert_eq!(collected["kache_auto_bytes"].as_u64(), Some(bytes), "{collected:?}");
    for state in &old_states {
        assert!(fs::symlink_metadata(state).is_err(), "{} is still there", state.display());
    }
    for state in &new_states {
        assert!(nonempty_dir(&state.join("rustc")), "{} lost its rustc incremental state", state.display());
    }
    assert_eq!(project.units("gc-dep"), BTreeSet::from([new_dep]));
    assert!(fs::read_dir(project.profile().join(".kache-gc/trash")).into_iter().flatten().next().is_none(), "the trash was not emptied");

    project.edit_dep(6);
    project.cargo(&["build", "--features", "extra"]);
    let reused = project.last_event("gc_dep");
    assert_passthrough(&reused, "adaptive active");
    assert_eq!(reused["key_ms"], 0, "{reused:#?}");
    assert_eq!(project.app_prints(), "106");
}

#[test]
fn the_old_units_state_goes_and_the_current_units_stays_and_is_reused_per_unit_layout() {
    the_old_units_state_goes_and_the_current_units_stays_and_is_reused(Layout::PerUnit);
}

#[test]
fn the_old_units_state_goes_and_the_current_units_stays_and_is_reused_legacy_layout() {
    the_old_units_state_goes_and_the_current_units_stays_and_is_reused(Layout::Legacy);
}

#[test]
fn a_dry_run_lists_kache_auto_candidates_and_changes_nothing() {
    let project = Project::new(Layout::PerUnit);
    project.run(&[], &["build"]);
    let old_dep = project.only_unit("gc-dep");
    let old_state = project.state_of("gc-dep", &old_dep);
    edited_in_two_configurations(&project);
    let before = listing(&project.target());

    let planned = project.collect_json(&["--keep", "1", "--dry-run"]);
    assert_eq!(planned["outcome"], "planned", "{planned:?}");
    let removals = kache_auto_removals(&planned);
    let removal = removals.get(&artifact_key(&old_state)).unwrap_or_else(|| panic!("{planned:?}"));
    assert_eq!(removal["unit"].as_str(), Some(format!("build/gc-dep/{old_dep}").as_str()), "{removal:?}");
    assert!(removal["bytes"].as_u64().unwrap() > 0, "{removal:?}");
    assert_eq!(removals.len(), 2, "{planned:?}");
    assert_eq!(planned["kache_auto_bytes"].as_u64(), Some(removals.values().map(|removal| removal["bytes"].as_u64().unwrap()).sum()), "{planned:?}");

    let human = project.collect(&["--keep", "1", "--dry-run"]);
    let line = format!("Would remove {} of gc-dep-{old_dep} (", artifact_key(&old_state));
    assert!(human.stderr().contains(&line), "{}", human.stderr());
    assert!(human.stderr().contains("and 2 kache-auto states, "), "{}", human.stderr());
    assert_eq!(listing(&project.target()), before, "a dry run changed the build directory");
}

#[test]
fn state_without_a_readable_marker_stays_until_generations_age_it() {
    let project = Project::new(Layout::PerUnit);
    project.run(&[], &["build"]);
    let (old_dep, old_app) = (project.only_unit("gc-dep"), project.only_unit("gc-app"));
    let (dep_state, app_state) = (project.state_of("gc-dep", &old_dep), project.state_of("gc-app", &old_app));
    project.run(&[], &["build", "--features", "extra"]);
    fs::remove_file(dep_state.join("cargo-unit.json")).unwrap();
    fs::write(app_state.join("cargo-unit.json"), b"{\"schema\":1,").unwrap();

    let collected = project.collect_json(&["--keep", "1"]);
    assert_eq!(collected["outcome"], "removed", "{collected:?}");
    let units: BTreeSet<&str> = collected["removals"].as_seq().unwrap().iter().filter(|removal| removal["kind"] == "unit").map(|removal| removal["artifact"].as_str().unwrap()).collect();
    assert!(units.contains(format!("build/gc-dep/{old_dep}").as_str()) && units.contains(format!("build/gc-app/{old_app}").as_str()), "{collected:?}");
    assert!(!kache_auto_removals(&collected).contains_key(&artifact_key(&dep_state)), "{collected:?}");
    assert!(!kache_auto_removals(&collected).contains_key(&artifact_key(&app_state)), "{collected:?}");
    assert!(dep_state.is_dir() && app_state.is_dir(), "unmarked state was removed before any generation aged it");
    let again = project.collect_json(&["--keep", "1"]);
    assert!(kache_auto_removals(&again).is_empty(), "{again:?}");

    project.run(&[], &["build", "--features", "more"]);
    let planned = project.collect_json(&["--keep", "1", "--dry-run"]);
    let removals = kache_auto_removals(&planned);
    for state in [&dep_state, &app_state] {
        let removal = removals.get(&artifact_key(state)).unwrap_or_else(|| panic!("{} is not planned: {planned:?}", state.display()));
        assert_eq!((removal["reason"].as_str(), removal["last_used_generations_ago"].as_u64()), (Some("aged"), Some(1)), "{removal:?}");
        assert!(removal.get("unit").is_none(), "{removal:?}");
    }
    project.collect_json(&["--keep", "1"]);
    assert!(fs::symlink_metadata(&dep_state).is_err() && fs::symlink_metadata(&app_state).is_err(), "{:?}", project.states());
}
