#![cfg(unix)]

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

fn write(root: &Path, name: &str, data: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

fn listing(root: &Path) -> BTreeMap<PathBuf, (u64, SystemTime)> {
    fn visit(root: &Path, dir: &Path, result: &mut BTreeMap<PathBuf, (u64, SystemTime)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).unwrap();
            result.insert(path.strip_prefix(root).unwrap().to_path_buf(), (metadata.len(), metadata.modified().unwrap()));
            if metadata.is_dir() { visit(root, &path, result); }
        }
    }
    let mut result = BTreeMap::new();
    visit(root, root, &mut result);
    result
}

fn sync_tree(dir: &Path) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        if kind.is_dir() { sync_tree(&entry.path()); }
        else if kind.is_file() { fs::File::open(entry.path()).unwrap().sync_all().unwrap(); }
    }
}

fn copy_tree(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let destination = destination.join(entry.file_name());
        let kind = entry.file_type().unwrap();
        if kind.is_dir() { copy_tree(&path, &destination); }
        else if kind.is_file() { fs::copy(path, destination).unwrap(); }
    }
}

fn run(command: &mut Command) -> std::process::Output {
    let output = command.output().unwrap();
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    output
}

#[test]
fn reports_restored_dependency_and_incremental_without_modifying_target() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let project = root.join("project");
    let cache = root.join("cache");
    let second_cache = root.join("cache-copy");
    fs::create_dir_all(&cache).unwrap();
    write(&root, "kache.toml", "[cache]\nbypass_crates = [\"gc_app\"]\n");
    write(&project, "Cargo.toml", "[workspace]\nmembers = [\"app\", \"dep\"]\nresolver = \"2\"\n");
    write(&project, "dep/Cargo.toml", "[package]\nname = \"gc-dep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    write(&project, "dep/src/lib.rs", "pub fn value() -> u64 { 42 }\n");
    write(&project, "app/Cargo.toml", "[package]\nname = \"gc-app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ngc-dep = { path = \"../dep\" }\n");
    write(&project, "app/src/main.rs", "fn main() { println!(\"{}\", gc_dep::value()); }\n");
    common::settle_writes(&[&project]);
    let binary = common::kache_binary();
    for (target, current_cache) in [(root.join("first"), &cache), (root.join("second"), &second_cache)] {
        if current_cache == &second_cache { copy_tree(&cache, &second_cache); }
        let mut cargo = common::hermetic_command(env!("CARGO"), current_cache, Some(&root.join("kache.toml")));
        cargo.current_dir(&project).args(["build", "--offline", "-p", "gc-app"]).env("RUSTC_WRAPPER", &binary).env("CARGO_TARGET_DIR", target).env("CARGO_INCREMENTAL", "1");
        run(&mut cargo);
    }
    let events = fs::read_to_string(second_cache.join("events.jsonl")).unwrap();
    let hits: Vec<deser_value::Value> = events.lines().filter_map(|line| deser_json::from_str(line).ok()).filter(|event: &deser_value::Value| event["crate_name"] == "gc_dep" && event["result"] == "local_hit").collect();
    assert!(!hits.is_empty(), "dependency did not restore from the cache: {events}");
    let target = root.join("second");
    sync_tree(&target);
    let profile = target.join("debug");
    let artifact = common::profile_artifacts(&profile).into_iter().find(|path| path.file_name().unwrap().to_string_lossy().starts_with("libgc_dep-") && path.extension().is_some_and(|ext| ext == "rlib")).expect("restored rlib");
    let size = kache_fs::measure_file(&artifact).unwrap();
    let log = target.join("must-not-create.log");
    let before = listing(&target);
    let output = run(Command::new(&binary).args(["cargo-gc", "--dry-run", "--json", "--target-dir"]).arg(&target).env("KACHE_LOG_FILE_PATH", &log));
    let profiles_of = |stdout: &[u8]| deser_json::from_slice::<deser_value::Value>(stdout).unwrap()["profiles"].clone();
    assert_eq!(before, listing(&target), "measurement changed target files");
    let report: deser_value::Value = deser_json::from_slice(&output.stdout).unwrap();
    let profiles = report["profiles"].as_seq().unwrap();
    let debug = profiles.iter().find(|value| value["path"] == "debug").unwrap();
    let bytes = &debug["bytes"];
    assert!(bytes["private_by_category"]["incremental"].as_u64().unwrap_or(0) > 0, "workspace incremental not private: {debug:?}");
    if size.nlink > 1 || size.shared().is_some_and(|s| s > 0) {
        let shared = if size.nlink > 1 { size.allocated } else { size.shared().unwrap() };
        assert!(bytes["unit_kind_shared_bytes"]["lib"].as_u64().unwrap() >= shared, "restored rlib not counted shared: {debug:?}");
    } else if size.unique.is_none() {
        eprintln!("filesystem cannot measure sharing for {}", artifact.display());
        assert!(bytes["unit_kind_unknown_bytes"]["lib"].as_u64().unwrap() >= size.allocated);
    } else {
        panic!("restored dependency is not shared: {artifact:?} {size:?}");
    }
    let defaulted = run(Command::new(&binary).args(["--json", "cargo-gc", "--dry-run"]).env("CARGO_TARGET_DIR", &target).env("KACHE_LOG_FILE_PATH", &log));
    let defaulted: deser_value::Value = deser_json::from_slice(&defaulted.stdout).unwrap();
    assert_eq!(defaulted["target_dir"], target.to_string_lossy().as_ref());
    let report = run(Command::new(&binary).args(["cargo-gc", "report", "--json", "--target-dir"]).arg(&target).env("KACHE_LOG_FILE_PATH", &log));
    let report: deser_value::Value = deser_json::from_slice(&report.stdout).unwrap();
    assert_eq!(report["profiles"], profiles_of(&output.stdout));
    let output = Command::new(&binary).arg("cargo-gc").arg("--target-dir").arg(&target).env("KACHE_LOG_FILE_PATH", &log).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("kache cargo-gc needs a subcommand"));
    let help = run(Command::new(&binary).arg("cargo-gc").env("KACHE_LOG_FILE_PATH", &log));
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage: kache cargo-gc report"));
    assert_eq!(before, listing(&target));
    assert!(!log.exists());
}
