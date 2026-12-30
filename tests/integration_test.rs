use assert_cmd::Command;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

mod common;
use common::{
    build_kache, hermetic_command, isolated_config_path, kache_binary, patient_command,
    settle_writes,
};

fn run_kache_cc(project: &Path, cache_dir: &Path, args: &[&str]) {
    run_kache_cc_from(project, cache_dir, args);
}

fn run_kache_cc_from(cwd: &Path, cache_dir: &Path, args: &[&str]) {
    run_kache_cc_with_env(cwd, cache_dir, args, &[]);
}

fn run_kache_cc_with_env(cwd: &Path, cache_dir: &Path, args: &[&str], env: &[(&str, &Path)]) {
    settle_writes(&[cwd]);
    let event_path = cache_dir.join("events.jsonl");
    let read_events = || match std::fs::read_to_string(&event_path) {
        Ok(events) => events,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => panic!("reading {}: {error}", event_path.display()),
    };
    let previous_events = read_events().lines().count();
    let output = hermetic_command(
        kache_binary(),
        cache_dir,
        Some(&isolated_config_path(cache_dir)),
    )
    .args(args)
    .current_dir(cwd)
    .env("KACHE_LOG", "kache=debug")
    .envs(env.iter().copied())
    .output()
    .expect("failed to run kache cc");

    assert!(
        output.status.success(),
        "kache cc failed.\nargs: {args:?}\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let events = read_events();
        if events.ends_with('\n') && events.lines().count() > previous_events {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "event not published for {args:?}");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn test_cc_cache_hit_replays_warning_locations_in_the_receiving_checkout() {
    build_kache();
    let project = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let _cache_daemon = common::DaemonGuard::new(kache_binary(), cache.path());
    let producer = project.path().join("producer");
    let consumer = project.path().join("consumer");
    for root in [&producer, &consumer] {
        std::fs::create_dir_all(root.join("include")).unwrap();
        std::fs::write(
            root.join("include/warning.h"),
            "int header_compare(unsigned a, int b) { return a < b; }\n",
        )
        .unwrap();
        std::fs::write(
            root.join("unit.c"),
            "#include \"warning.h\"\nint compare(unsigned a, int b) { return a < b; }\n",
        )
        .unwrap();
    }
    settle_writes(&[project.path()]);
    let compile = |root: &Path| {
        let mut command = hermetic_command(
            kache_binary(),
            cache.path(),
            Some(&isolated_config_path(cache.path())),
        );
        let output = patient_command(&mut command)
        .arg("cc")
        .args(["-Wsign-compare", "-c"])
        .arg(root.join("unit.c"))
        .arg("-I")
        .arg(root.join("include"))
        .arg("-o")
        .arg(root.join("unit.o"))
        .env("KACHE_BASE_DIR", root)
        .env("KACHE_LOG", "off")
        .current_dir(root)
        .output()
        .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stderr).unwrap()
    };
    let cold = compile(&producer);
    assert!(
        cold.contains(&producer.join("unit.c").display().to_string()),
        "{cold}"
    );
    assert!(
        cold.contains(&producer.join("include/warning.h").display().to_string()),
        "{cold}"
    );
    let warm = compile(&consumer);
    assert!(!warm.contains(&producer.display().to_string()), "{warm}");
    assert_eq!(
        warm,
        cold.replace(producer.to_str().unwrap(), consumer.to_str().unwrap())
    );
    assert_eq!(
        std::fs::read(producer.join("unit.o")).unwrap(),
        std::fs::read(consumer.join("unit.o")).unwrap()
    );
    assert_cc_report_counts(&kache_report(cache.path()), 1, 1);
}

#[test]
fn test_cc_event_is_recorded_while_the_event_log_lock_is_busy() {
    build_kache();
    let project = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let _cache_daemon = common::DaemonGuard::new(kache_binary(), cache.path());
    std::fs::write(project.path().join("unit.c"), "int unit(void) { return 1; }\n").unwrap();
    settle_writes(&[project.path()]);
    let busy = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(cache.path().join("events.jsonl.lock"))
        .unwrap();
    busy.lock().unwrap();
    let mut command = hermetic_command(
        kache_binary(),
        cache.path(),
        Some(&isolated_config_path(cache.path())),
    );
    let mut compile = patient_command(&mut command)
        .args(["cc", "-c", "unit.c", "-o", "unit.o"])
        .current_dir(project.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_secs(3));
    busy.unlock().unwrap();
    assert!(compile.wait().unwrap().success());
    // Where the daemon cannot run the compile (a seccomp or no-new-privs
    // sandbox such as CI's containers) the wrapper hands the finished compile
    // to the daemon and exits, and the daemon owns the event. Its write
    // retries the busy lock on its own thread, so nothing orders it before
    // the wrapper's exit or before this report: a daemon thread starved of CPU
    // for a moment after the unlock writes the event after the report ran.
    // The contract is that the event is recorded once the lock frees, not
    // that it is visible the instant the wrapper returns.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let mut report = kache_report(cache.path());
    while report["summary"]["misses"].as_u64() != Some(1) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
        report = kache_report(cache.path());
    }
    assert_cc_report_counts(&report, 1, 0);
}

/// The production lock budget, with the lock held until after the compile: the
/// writer must give up on the lock, and still record the event.
#[test]
fn test_cc_event_is_kept_when_the_event_log_lock_outlasts_the_compile() {
    build_kache();
    let project = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let _cache_daemon = common::DaemonGuard::new(kache_binary(), cache.path());
    std::fs::write(project.path().join("unit.c"), "int unit(void) { return 1; }\n").unwrap();
    settle_writes(&[project.path()]);
    let busy = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(cache.path().join("events.jsonl.lock"))
        .unwrap();
    busy.lock().unwrap();
    let mut command = hermetic_command(
        kache_binary(),
        cache.path(),
        Some(&isolated_config_path(cache.path())),
    );
    let output = patient_command(&mut command)
        .env_remove("KACHE_TEST_EVENT_LOCK_WAIT_MS")
        .args(["cc", "-c", "unit.c", "-o", "unit.o"])
        .current_dir(project.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(output.stderr.is_empty(), "{}", String::from_utf8_lossy(&output.stderr));
    // The daemon may own the event and write it after the wrapper returned,
    // so wait for it to be kept, with the lock still held.
    let pending = cache.path().join("events.jsonl.pending");
    let kept = || {
        let Ok(entries) = std::fs::read_dir(&pending) else { return 0 };
        entries
            .filter(|entry| {
                let bytes = std::fs::read(entry.as_ref().unwrap().path()).unwrap();
                bytes.ends_with(b"\n")
            })
            .count()
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while kept() == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(kept(), 1, "the writer dropped the event");
    assert!(!cache.path().join("events.jsonl").exists(), "the log was written under a foreign lock");
    busy.unlock().unwrap();
    assert_cc_report_counts(&kache_report(cache.path()), 1, 0);
}

fn run_cargo_build_with_kache(project: &Path, cache_dir: &Path, target_dir: &Path) {
    let output = hermetic_command("cargo", cache_dir, Some(&isolated_config_path(cache_dir)))
        .args(["build", "--lib"])
        .current_dir(project)
        .env("RUSTC_WRAPPER", kache_binary())
        .env("CARGO_TARGET_DIR", target_dir)
        .env("CARGO_INCREMENTAL", "0")
        .env("KACHE_LOG", "kache=debug")
        .output()
        .expect("failed to run cargo build with kache");

    assert!(
        output.status.success(),
        "cargo build failed.\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

fn run_cargo_test_with_kache(project: &Path, cache_dir: &Path, target_dir: &Path, package: &str) {
    let output = hermetic_command("cargo", cache_dir, Some(&isolated_config_path(cache_dir)))
        .args(["test", "-q", "-p", package])
        .current_dir(project)
        .env("RUSTC_WRAPPER", kache_binary())
        .env("CARGO_TARGET_DIR", target_dir)
        .env("CARGO_INCREMENTAL", "0")
        .env("KACHE_LOG", "kache=debug")
        .output()
        .expect("failed to run cargo test with kache");

    assert!(
        output.status.success(),
        "cargo test failed.\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

/// #971: a CoW restore must allow rustc to reuse the output paths after the
/// user removes the wrapper. Real hardlinks retain their read-only contract.
#[cfg(unix)]
#[test]
fn test_rust_restored_outputs_allow_build_without_wrapper() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let project = TempDir::new_in(common::scratch_dir()).unwrap();
    let cache = TempDir::new_in(common::scratch_dir()).unwrap();
    let _cache_daemon = common::DaemonGuard::new(kache_binary(), cache.path());
    let target = project.path().join("target");
    let source = project.path().join("lib.rs");
    fs::write(&source, "pub fn value() -> u32 { 42 }\n").unwrap();
    let probe = project.path().join("clone-probe");
    if let Err(error) = kache_store::link::try_reflink(&source, &probe) {
        eprintln!("reflink unavailable on test filesystem: {error}");
        return;
    }
    fs::remove_file(&probe).unwrap();
    fs::write(
        project.path().join("Cargo.toml"),
        "[package]\nname = \"permission_probe\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
         [lib]\npath = \"lib.rs\"\n[workspace]\n",
    )
    .unwrap();

    run_cargo_build_with_kache(project.path(), cache.path(), &target);
    fs::remove_dir_all(&target).unwrap();
    run_cargo_build_with_kache(project.path(), cache.path(), &target);
    let report = kache_report(cache.path());
    let event = report["all_events"]
        .as_seq()
        .unwrap()
        .iter()
        .rev()
        .find(|event| event["crate_name"] == "permission_probe")
        .unwrap();
    assert_eq!(event["result"], "local_hit");
    assert_eq!(event["compiler_runs"], 0);

    let mut blobs = Vec::new();
    for shard in fs::read_dir(cache.path().join("store/blobs")).unwrap() {
        for entry in fs::read_dir(shard.unwrap().path()).unwrap() {
            let path = entry.unwrap().path();
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o222, 0, "cached blob must be read-only");
            blobs.push((path.clone(), fs::read(&path).unwrap(), mode));
        }
    }
    assert!(!blobs.is_empty());

    // Keep the restored artifacts while forcing Cargo to invoke rustc again.
    common::clear_package_fingerprints(&target.join("debug"), "permission_probe");
    let unwrapped = hermetic_command(
        "cargo",
        cache.path(),
        Some(&isolated_config_path(cache.path())),
    )
    .args([
        "build",
        "--lib",
        "--offline",
        "--config",
        "build.rustc-wrapper=\"\"",
    ])
    .current_dir(project.path())
    .env("RUSTC_WRAPPER", "")
    .env("CARGO_TARGET_DIR", &target)
    .env("CARGO_INCREMENTAL", "0")
    .env("CARGO_TERM_COLOR", "never")
    .output()
    .unwrap();
    assert!(
        unwrapped.status.success(),
        "unwrapped rebuild failed: {}",
        String::from_utf8_lossy(&unwrapped.stderr)
    );
    assert!(String::from_utf8_lossy(&unwrapped.stderr).contains("Compiling permission_probe"));
    for (path, bytes, mode) in blobs {
        assert_eq!(
            fs::read(&path).unwrap(),
            bytes,
            "unwrapped build changed cache bytes"
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode(),
            mode,
            "unwrapped build changed cache permissions"
        );
    }
}

/// A bad entry fails both lookup and claim re-check. The replacement compile
/// must still carry the same path remap, and must not publish without a claim.
#[test]
fn rustc_corrupt_entry_recompiles_with_the_normal_path_remap() {
    let project = TempDir::new_in(common::scratch_dir()).unwrap();
    let cache = TempDir::new_in(common::scratch_dir()).unwrap();
    let _cache_daemon = common::DaemonGuard::new(kache_binary(), cache.path());
    let source = project.path().join("lib.rs");
    let output_dir = project.path().join("out");
    std::fs::create_dir(&output_dir).unwrap();
    std::fs::write(&source, "pub const SOURCE_PATH: &str = file!();\n").unwrap();
    let run = || {
        let output = hermetic_command(
            kache_binary(),
            cache.path(),
            Some(&isolated_config_path(cache.path())),
        )
        // The corrupt entry fails lookup; the replacement compile must
        // still carry the same path remap.
        .args([
            "rustc",
            "--edition",
            "2024",
            "--crate-type",
            "lib",
            "--crate-name",
            "lookup_error",
            "--emit=link",
            "-g",
            "--out-dir",
        ])
        .arg(&output_dir)
        .arg(&source)
        .current_dir(project.path())
        .output()
        .expect("run rustc through kache");
        assert!(
            output.status.success(),
            "compile failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    run();
    let artifact = output_dir.join("liblookup_error.rlib");
    let cold_bytes = std::fs::read(&artifact).unwrap();
    let report = kache_report(cache.path());
    let cold = report["all_events"].as_seq().unwrap().last().unwrap();
    assert_eq!(cold["result"], "miss", "cold compile must publish an entry");
    let key = cold["cache_key"].as_str().unwrap().to_owned();
    let meta = cache.path().join("store").join(&key).join("meta.json");
    std::fs::write(&meta, b"corrupt metadata").unwrap();
    std::fs::remove_file(&artifact).unwrap();

    run();
    assert_eq!(
        std::fs::read(&artifact).unwrap(),
        cold_bytes,
        "a failed claim must compile with the cached path remap"
    );
    // The report omits skipped compiles; inspect the raw event instead.
    let events = std::fs::read_to_string(cache.path().join("events.jsonl")).unwrap();
    let last: deser_value::Value = deser_json::from_str(events.lines().last().unwrap()).unwrap();
    assert_eq!(last["cache_key"], key);
    assert_eq!(last["result"], "skipped");
    assert!(
        last["passthrough_reason"]
            .as_str()
            .is_none_or(str::is_empty)
    );
    assert_eq!(
        std::fs::read(&meta).unwrap(),
        b"corrupt metadata",
        "a compile without a build claim must not publish over the entry"
    );
}

/// Chromium's GN Rust rules name dep-info and metadata destinations beside
/// `-o`: `--emit=dep-info=D/libX.rlib.d,link,metadata=D/libX.rmeta -o
/// D/libX.rlib`, and `--emit=dep-info=D/X.d,link -o D/X` for executables.
#[test]
fn test_gn_style_explicit_emit_destinations_miss_then_hit() {
    use std::fs;

    let project = TempDir::new_in(common::scratch_dir()).unwrap();
    let cache = TempDir::new_in(common::scratch_dir()).unwrap();
    let _cache_daemon = common::DaemonGuard::new(kache_binary(), cache.path());
    let root = project.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("out/obj")).unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn three() -> u32 { 3 }\n").unwrap();
    fs::write(root.join("src/main.rs"), "fn main() { std::process::exit(foo::three() as i32) }\n").unwrap();
    let config = isolated_config_path(cache.path());
    let rustc = |args: &[&str]| {
        let output = hermetic_command(kache_binary(), cache.path(), Some(&config))
            .current_dir(root)
            .arg("rustc")
            .args(["--edition", "2021"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };
    let lib = || {
        rustc(&[
            "--crate-name", "foo", "--crate-type", "rlib", "src/lib.rs",
            "--emit=dep-info=out/obj/libfoo.rlib.d,link,metadata=out/obj/libfoo.rmeta",
            "-o", "out/obj/libfoo.rlib",
        ])
    };
    let exe = || {
        rustc(&[
            "--crate-name", "app", "--crate-type", "bin", "src/main.rs",
            "-L", "out/obj", "--extern", "foo=out/obj/libfoo.rlib",
            "--emit=dep-info=out/obj/app.d,link", "-o", "out/obj/app",
        ])
    };
    let outputs = ["libfoo.rlib", "libfoo.rmeta", "libfoo.rlib.d", "app", "app.d"];
    let read_outputs = || -> Vec<Vec<u8>> {
        outputs.iter().map(|name| fs::read(root.join("out/obj").join(name)).unwrap()).collect()
    };
    let results = |crate_name: &str| -> Vec<String> {
        kache_report(cache.path())["all_events"]
            .as_seq()
            .unwrap()
            .iter()
            .filter(|event| event["crate_name"] == crate_name)
            .map(|event| event["result"].as_str().unwrap().to_string())
            .collect()
    };

    lib();
    exe();
    let cold = read_outputs();
    for name in outputs {
        fs::remove_file(root.join("out/obj").join(name)).unwrap();
    }
    lib();
    exe();
    assert_eq!(results("foo"), ["miss", "local_hit"]);
    assert_eq!(results("app"), ["miss", "local_hit"]);
    assert_eq!(read_outputs(), cold, "restored outputs differ from the compiled ones");
    let status = std::process::Command::new(root.join("out/obj/app")).status().unwrap();
    assert_eq!(status.code(), Some(3));

    fs::write(root.join("src/lib.rs"), "pub fn three() -> u32 { 4 }\n").unwrap();
    lib();
    assert_eq!(results("foo"), ["miss", "local_hit", "miss"]);
}

/// Bun's Rust runner names the dep-info destination inside `--out-dir`:
/// `--emit=dep-info=D/foo-HASH.d,metadata,link --out-dir D`.
#[test]
fn test_out_dir_explicit_dep_info_miss_then_hit() {
    use std::fs;

    let project = TempDir::new_in(common::scratch_dir()).unwrap();
    let cache = TempDir::new_in(common::scratch_dir()).unwrap();
    let _cache_daemon = common::DaemonGuard::new(kache_binary(), cache.path());
    let root = project.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("out/deps")).unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn three() -> u32 { 3 }\n").unwrap();
    let config = isolated_config_path(cache.path());
    let lib = |dep_info: &str| {
        let output = hermetic_command(kache_binary(), cache.path(), Some(&config))
            .current_dir(root)
            .args(["rustc", "--edition", "2021", "--crate-name", "foo", "--crate-type", "lib"])
            .arg("src/lib.rs")
            .arg(format!("--emit=dep-info=out/deps/{dep_info},metadata,link"))
            .args(["-C", "extra-filename=-abc", "--out-dir", "out/deps"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };
    let outputs = ["libfoo-abc.rlib", "libfoo-abc.rmeta", "foo-abc.d"];
    let read_outputs = || -> Vec<Vec<u8>> {
        outputs.iter().map(|name| fs::read(root.join("out/deps").join(name)).unwrap()).collect()
    };
    let results = || -> Vec<String> {
        kache_report(cache.path())["all_events"]
            .as_seq()
            .unwrap()
            .iter()
            .map(|event| event["result"].as_str().unwrap().to_string())
            .collect()
    };
    let clear = || {
        for entry in fs::read_dir(root.join("out/deps")).unwrap() {
            fs::remove_file(entry.unwrap().path()).unwrap();
        }
    };

    lib("foo-abc.d");
    let cold = read_outputs();
    clear();
    lib("foo-abc.d");
    assert_eq!(results(), ["miss", "local_hit"]);
    assert_eq!(read_outputs(), cold, "restored outputs differ from the compiled ones");

    clear();
    lib("renamed.d");
    assert_eq!(results(), ["miss", "local_hit", "miss"]);
    assert!(root.join("out/deps/renamed.d").is_file());
    assert!(!root.join("out/deps/foo-abc.d").exists());
}

fn kache_report(cache_dir: &Path) -> deser_value::Value {
    let output = hermetic_command(
        kache_binary(),
        cache_dir,
        Some(&isolated_config_path(cache_dir)),
    )
    .args(["report", "--format", "json", "--since", "1h"])
    .output()
    .expect("failed to run kache report");

    assert!(
        output.status.success(),
        "kache report failed.\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    deser_json::from_slice(&output.stdout).expect("report should be valid json")
}

fn kache_perfetto_report(cache_dir: &Path, root: &Path) -> deser_value::Value {
    let output = hermetic_command(
        kache_binary(),
        cache_dir,
        Some(&isolated_config_path(cache_dir)),
    )
    .arg("report")
    .args(["--format", "perfetto", "--since", "1h", "--root"])
    .arg(root)
    .output()
    .expect("failed to run kache perfetto report");

    assert!(
        output.status.success(),
        "kache perfetto report failed.\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    deser_json::from_slice(&output.stdout).expect("perfetto report should be valid json")
}

fn assert_cc_report_counts(report: &deser_value::Value, expected_misses: u64, expected_hits: u64) {
    let summary = &report["summary"];
    assert_eq!(summary["misses"].as_u64(), Some(expected_misses));
    assert_eq!(summary["local_hits"].as_u64(), Some(expected_hits));
}

fn assert_last_cc_event(report: &deser_value::Value, result: &str, compiler_runs: u64) {
    let events = report["all_events"]
        .as_seq()
        .expect("report should include all_events");
    let last = events
        .last()
        .expect("report should include at least one event");
    assert_eq!(last["crate_name"].as_str(), Some("foo.c"));
    assert_eq!(last["result"].as_str(), Some(result));
    assert_eq!(last["compiler_runs"].as_u64(), Some(compiler_runs));
}

fn assert_last_cc_preprocessor_runs(report: &deser_value::Value, preprocessor_runs: u64) {
    let last = report["all_events"]
        .as_seq()
        .and_then(|events| events.last())
        .expect("report should include at least one event");
    assert_eq!(last["preprocessor_runs"].as_u64(), Some(preprocessor_runs));
}

fn assert_last_cc_capture_preprocessor_runs(report: &deser_value::Value) {
    let last = report["all_events"]
        .as_seq()
        .and_then(|events| events.last())
        .expect("report should include at least one event");
    // An opaque driver's captured read set can require one timestamp check.
    assert!(matches!(last["preprocessor_runs"].as_u64(), Some(0 | 1)), "{last:?}");
}

fn find_depinfo_containing(root: &Path, needle: &str) -> Option<(PathBuf, String)> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("d") {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&path) else {
                continue;
            };
            if content.contains(needle) {
                return Some((path, content));
            }
        }
    }
    None
}

fn write_manifest_dir_workspace(root: &Path) {
    std::fs::create_dir_all(root.join("helper/src")).unwrap();
    std::fs::create_dir_all(root.join("consumer/src")).unwrap();
    std::fs::create_dir_all(root.join("consumer/tests")).unwrap();

    std::fs::write(
        root.join("Cargo.toml"),
        r#"[workspace]
members = ["helper", "consumer"]
resolver = "3"
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("helper/Cargo.toml"),
        r#"[package]
name = "helper"
version = "0.1.0"
edition = "2024"

[lib]
path = "src/lib.rs"
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("helper/src/lib.rs"),
        r#"#[inline(never)]
pub fn manifest_dir() -> &'static str {
    env!("CARGO_MANIFEST_DIR")
}
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("consumer/Cargo.toml"),
        r#"[package]
name = "consumer"
version = "0.1.0"
edition = "2024"

[dependencies]
helper = { path = "../helper" }
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("consumer/src/lib.rs"),
        r#"pub fn helper_manifest_dir() -> &'static str {
    helper::manifest_dir()
}
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("consumer/tests/manifest.rs"),
        r#"use std::path::Path;

#[test]
fn helper_manifest_dir_matches_this_checkout() {
    let embedded = Path::new(consumer::helper_manifest_dir()).canonicalize().unwrap();
    let expected = std::env::current_dir()
        .unwrap()
        .parent()
        .unwrap()
        .join("helper")
        .canonicalize()
        .unwrap();
    assert_eq!(embedded, expected);
}
"#,
    )
    .unwrap();
}

#[test]
fn test_cli_version_matches_package_version() {
    build_kache();
    assert_ne!(
        env!("CARGO_PKG_VERSION"),
        "0.0.0",
        "release builds must not use the placeholder package version"
    );

    Command::new(kache_binary())
        .arg("--version")
        .assert()
        .success()
        .stdout(predicates::str::contains(format!(
            "kache {}",
            env!("CARGO_PKG_VERSION")
        )));
}

#[test]
fn test_cli_help() {
    build_kache();
    Command::new(kache_binary())
        .arg("--help")
        .assert()
        .success()
        .stdout(predicates::str::contains("kache"));
}

#[test]
fn test_cli_list_empty() {
    build_kache();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());

    Command::from(hermetic_command(
        kache_binary(),
        cache_dir.path(),
        Some(&isolated_config_path(cache_dir.path())),
    ))
    .arg("list")
    .assert()
    .success()
    .stdout(predicates::str::contains("No cached entries"));
}

#[test]
fn test_cli_purge_empty() {
    build_kache();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());

    Command::from(hermetic_command(
        kache_binary(),
        cache_dir.path(),
        Some(&isolated_config_path(cache_dir.path())),
    ))
    .arg("purge")
    .assert()
    .success()
    .stdout(predicates::str::contains("Cleared"));
}

#[test]
fn test_disabled_passthrough() {
    build_kache();

    let test_project = Path::new(env!("CARGO_MANIFEST_DIR")).join("test-projects/hello-world");
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let target_dir = TempDir::new().unwrap();

    // Build with kache disabled — should work just like normal cargo
    let status = hermetic_command(
        "cargo",
        cache_dir.path(),
        Some(&isolated_config_path(cache_dir.path())),
    )
    .args(["build"])
    .current_dir(&test_project)
    .env("RUSTC_WRAPPER", kache_binary())
    .env("KACHE_DISABLED", "1")
    .env("CARGO_TARGET_DIR", target_dir.path())
    .status()
    .expect("failed to run cargo build with kache disabled");

    assert!(
        status.success(),
        "cargo build with KACHE_DISABLED should succeed"
    );
}

#[test]
fn test_wrapper_hello_world() {
    build_kache();

    let test_project = Path::new(env!("CARGO_MANIFEST_DIR")).join("test-projects/hello-world");
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let target_dir = TempDir::new().unwrap();

    // First build (should be all cache misses)
    let status = hermetic_command(
        "cargo",
        cache_dir.path(),
        Some(&isolated_config_path(cache_dir.path())),
    )
    .args(["build"])
    .current_dir(&test_project)
    .env("RUSTC_WRAPPER", kache_binary())
    .env("KACHE_EVENT_ROOT", &test_project)
    .env("CARGO_TARGET_DIR", target_dir.path())
    .env("KACHE_LOG", "kache=debug")
    .status()
    .expect("failed to run cargo build with kache");

    assert!(status.success(), "first build with kache should succeed");

    // Verify the binary was produced (`.exe` on Windows).
    assert!(
        target_dir
            .path()
            .join(format!("debug/hello-world{}", std::env::consts::EXE_SUFFIX))
            .exists(),
        "binary should be produced"
    );

    // Check that the store has entries
    let store_dir = cache_dir.path().join("store");
    if store_dir.exists() {
        let entries: Vec<_> = std::fs::read_dir(&store_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        // Should have at least one cached entry (the hello-world lib)
        println!("Store entries after first build: {}", entries.len());
    }

    // Clean and rebuild (should be cache hits)
    let _ = std::process::Command::new(env!("CARGO"))
        .args(["clean"])
        .current_dir(&test_project)
        .env("CARGO_TARGET_DIR", target_dir.path())
        .status();

    let status = hermetic_command(
        "cargo",
        cache_dir.path(),
        Some(&isolated_config_path(cache_dir.path())),
    )
    .args(["build"])
    .current_dir(&test_project)
    .env("RUSTC_WRAPPER", kache_binary())
    .env("KACHE_EVENT_ROOT", &test_project)
    .env("CARGO_TARGET_DIR", target_dir.path())
    .env("KACHE_LOG", "kache=debug")
    .status()
    .expect("failed to run second cargo build with kache");

    assert!(status.success(), "second build (cache hit) should succeed");

    let trace = kache_perfetto_report(cache_dir.path(), &test_project);
    let trace_obj = trace.as_map().expect("trace report should be an object");
    assert_eq!(trace_obj.len(), 2);
    assert_eq!(trace["displayTimeUnit"].as_str(), Some("ms"));
    let trace_events = trace["traceEvents"]
        .as_seq()
        .expect("trace report should include traceEvents");
    assert!(!trace_events.is_empty());
    // The trace leads with metadata events (ph "M": process_name / thread_name)
    // that name the kache process and worker lanes (#456); the compile slices
    // are ph "X". Assert on the first slice, not blindly on index 0.
    let first_slice = trace_events
        .iter()
        .find(|e| e["ph"].as_str() == Some("X"))
        .expect("trace report should include at least one X slice");
    assert_eq!(
        first_slice["args"]["root"].as_str(),
        Some(
            test_project
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .as_ref()
        )
    );
}

/// rustc only warns when it cannot strip a binary,
/// and the key does not change once the toolchain is repaired. A compile that
/// reports the failure must not be stored, or every later build would restore
/// the unstripped binary.
#[cfg(unix)]
#[test]
fn test_rust_compile_with_failed_strip_is_not_stored() {
    build_kache();

    let sysroot = std::process::Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .expect("failed to run rustc --print sysroot");
    let real_rustc = Path::new(String::from_utf8(sysroot.stdout).unwrap().trim()).join("bin/rustc");

    // The wrapper runs the real rustc and, while `warn` exists, appends the
    // warning rustc prints when `rust-objcopy` cannot load libLLVM.
    let tools = TempDir::new().unwrap();
    let warn = tools.path().join("warn");
    let runs = tools.path().join("runs");
    let fake_rustc = tools.path().join("rustc");
    std::fs::write(
        &fake_rustc,
        format!(
            "#!/bin/sh\n\
             case \" $* \" in\n\
             *\" --crate-name hello_world \"*) echo run >> '{runs}' ;;\n\
             esac\n\
             '{rustc}' \"$@\" || exit $?\n\
             if [ -f '{warn}' ]; then\n\
             echo 'warning: stripping debug info with `rust-objcopy` failed: signal: 6 (SIGABRT)' >&2\n\
             fi\n",
            runs = runs.display(),
            rustc = real_rustc.display(),
            warn = warn.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(
        &fake_rustc,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();

    let test_project = Path::new(env!("CARGO_MANIFEST_DIR")).join("test-projects/hello-world");
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let target_dir = TempDir::new().unwrap();
    let build = || {
        let _ = std::fs::remove_dir_all(target_dir.path());
        let output = hermetic_command(
            "cargo",
            cache_dir.path(),
            Some(&isolated_config_path(cache_dir.path())),
        )
        .args(["build"])
        .current_dir(&test_project)
        .env("RUSTC", &fake_rustc)
        .env("RUSTC_WRAPPER", kache_binary())
        .env("CARGO_TARGET_DIR", target_dir.path())
        .env("CARGO_INCREMENTAL", "0")
        .env("KACHE_MIN_STORE_COMPILE_MS", "0")
        .output()
        .expect("failed to run cargo build with kache");
        assert!(
            output.status.success(),
            "cargo build failed.\nstderr: {}",
            String::from_utf8_lossy(&output.stderr),
        );
        std::fs::read_to_string(&runs).unwrap().lines().count()
    };

    std::fs::write(&warn, "").unwrap();
    assert_eq!(build(), 1);
    std::fs::remove_file(&warn).unwrap();
    assert_eq!(build(), 2, "the degraded compile must not be restored");
    assert_eq!(
        build(),
        2,
        "the clean recompile must be stored and restored"
    );
}

#[test]
fn test_manifest_dir_env_dep_does_not_restore_stale_rlib_across_worktrees() {
    build_kache();

    let root = TempDir::new().unwrap();
    let workspace_a = root.path().join("checkout-a");
    let workspace_b = root.path().join("checkout-b");
    write_manifest_dir_workspace(&workspace_a);
    write_manifest_dir_workspace(&workspace_b);

    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let target_a = TempDir::new().unwrap();
    let target_b = TempDir::new().unwrap();

    run_cargo_test_with_kache(&workspace_a, cache_dir.path(), target_a.path(), "consumer");
    let events_after_a = kache_report(cache_dir.path())["all_events"]
        .as_seq()
        .expect("report should include all_events")
        .len();

    run_cargo_test_with_kache(&workspace_b, cache_dir.path(), target_b.path(), "consumer");
    let report = kache_report(cache_dir.path());
    let all_events = report["all_events"]
        .as_seq()
        .expect("report should include all_events");
    let checkout_b_events = &all_events[events_after_a..];

    assert!(
        checkout_b_events
            .iter()
            .any(|event| event["crate_name"].as_str() == Some("helper")
                && event["result"].as_str() == Some("miss")),
        "helper embeds CARGO_MANIFEST_DIR and must miss in checkout B, not restore checkout A's rlib: {checkout_b_events:?}"
    );
}

/// the classic cross-clone `.rmeta` cascade — an
/// upstream crate's metadata embedding clone-local paths, diverging its
/// bytes, and cascading through every dependent's `extern:` content hash —
/// converges on current rustc with kache's injected `--remap-path-prefix`.
/// This pins that convergence: both the dependency and its dependent must
/// hit when the identical workspace builds at a second absolute path.
#[test]
fn test_rust_extern_cascade_converges_across_clones() {
    build_kache();

    let root = TempDir::new().unwrap();
    let write_ws = |ws: &Path| {
        std::fs::create_dir_all(ws.join("dep/src")).unwrap();
        std::fs::create_dir_all(ws.join("app/src")).unwrap();
        std::fs::write(
            ws.join("Cargo.toml"),
            "[workspace]\nmembers = [\"dep\", \"app\"]\nresolver = \"2\"\n",
        )
        .unwrap();
        std::fs::write(
            ws.join("dep/Cargo.toml"),
            "[package]\nname = \"dep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(ws.join("dep/src/lib.rs"), "pub fn f() -> u32 { 7 }\n").unwrap();
        std::fs::write(
            ws.join("app/Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             [dependencies]\ndep = { path = \"../dep\" }\n",
        )
        .unwrap();
        std::fs::write(
            ws.join("app/src/lib.rs"),
            "pub fn g() -> u32 { dep::f() + 1 }\n",
        )
        .unwrap();
    };
    let clone_a = root.path().join("clone-a");
    let clone_b = root.path().join("clone-b-at-a-much-longer-absolute-path");
    write_ws(&clone_a);
    write_ws(&clone_b);

    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let target_a = TempDir::new().unwrap();
    let target_b = TempDir::new().unwrap();

    run_cargo_build_with_kache(&clone_a, cache_dir.path(), target_a.path());
    let events_after_a = kache_report(cache_dir.path())["all_events"]
        .as_seq()
        .expect("report should include all_events")
        .len();

    run_cargo_build_with_kache(&clone_b, cache_dir.path(), target_b.path());
    let report = kache_report(cache_dir.path());
    let all_events = report["all_events"]
        .as_seq()
        .expect("report should include all_events");
    let clone_b_events = &all_events[events_after_a..];

    for krate in ["dep", "app"] {
        assert!(
            clone_b_events
                .iter()
                .any(|e| e["crate_name"].as_str() == Some(krate)
                    && e["result"].as_str() == Some("local_hit")),
            "{krate} must hit in clone B — the extern cascade regressed: {clone_b_events:?}"
        );
    }
}

/// the build-script `include!(env!("OUT_DIR"))`
/// pattern — the shape the issue's field report reduced to — also converges
/// across clones: the generated file's path differs per clone but the
/// content-hashed key and the normalized env-dep (cache-key v18) line up.
#[test]
fn test_rust_out_dir_include_converges_across_clones() {
    build_kache();

    let root = TempDir::new().unwrap();
    let write_proj = |proj: &Path| {
        std::fs::create_dir_all(proj.join("src")).unwrap();
        std::fs::write(
            proj.join("Cargo.toml"),
            "[package]\nname = \"genlib\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
        )
        .unwrap();
        std::fs::write(
            proj.join("build.rs"),
            "fn main() {\n    let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
             std::fs::write(std::path::Path::new(&out).join(\"generated.rs\"),\n        \
             \"pub const G: u32 = 9;\\n\").unwrap();\n}\n",
        )
        .unwrap();
        std::fs::write(
            proj.join("src/lib.rs"),
            "include!(concat!(env!(\"OUT_DIR\"), \"/generated.rs\"));\npub fn h() -> u32 { G }\n",
        )
        .unwrap();
    };
    let clone_a = root.path().join("clone-a");
    let clone_b = root.path().join("clone-b-at-a-much-longer-absolute-path");
    write_proj(&clone_a);
    write_proj(&clone_b);

    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let target_a = TempDir::new().unwrap();
    let target_b = TempDir::new().unwrap();

    run_cargo_build_with_kache(&clone_a, cache_dir.path(), target_a.path());
    let events_after_a = kache_report(cache_dir.path())["all_events"]
        .as_seq()
        .expect("report should include all_events")
        .len();

    run_cargo_build_with_kache(&clone_b, cache_dir.path(), target_b.path());
    let report = kache_report(cache_dir.path());
    let all_events = report["all_events"]
        .as_seq()
        .expect("report should include all_events");
    let clone_b_events = &all_events[events_after_a..];

    assert!(
        clone_b_events
            .iter()
            .any(|e| e["crate_name"].as_str() == Some("genlib")
                && e["result"].as_str() == Some("local_hit")),
        "genlib must hit in clone B despite its OUT_DIR-generated include: {clone_b_events:?}"
    );
}

#[test]
fn test_rust_depinfo_restore_preserves_include_str_parent_relative_path() {
    build_kache();

    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let target_dir = TempDir::new().unwrap();
    std::fs::create_dir_all(project.path().join("src")).unwrap();
    std::fs::write(
        project.path().join("Cargo.toml"),
        r#"[package]
name = "kache-depinfo-repro"
version = "0.1.0"
edition = "2024"

[lib]
path = "src/lib.rs"

# Standalone workspace root so cargo never walks up into an ancestor workspace
# (e.g. when the system temp dir lives under one — common on Windows, where
# %TEMP% is under the user profile).
[workspace]
"#,
    )
    .unwrap();
    std::fs::write(
        project.path().join("README.md"),
        "included by the crate root\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join("src/lib.rs"),
        r#"#![doc = include_str!("../README.md")]

pub fn value() -> u8 {
    1
}
"#,
    )
    .unwrap();

    run_cargo_build_with_kache(project.path(), cache_dir.path(), target_dir.path());
    std::fs::remove_dir_all(target_dir.path()).unwrap();
    run_cargo_build_with_kache(project.path(), cache_dir.path(), target_dir.path());

    // rustc joins the package-relative dir with the OS separator but keeps the
    // `include_str!` literal's own slashes verbatim, so the recorded path is
    // "src/../README.md" on Unix and "src\../README.md" on Windows.
    let sep = std::path::MAIN_SEPARATOR;
    let parent_rel = format!("src{sep}../README.md");
    let (depinfo_path, depinfo) = find_depinfo_containing(target_dir.path(), &parent_rel)
        .expect("restored target dir should contain rustc's parent-relative README.md dep-info");
    assert!(
        depinfo.contains(&parent_rel),
        "restored dep-info should preserve rustc's parent-relative include_str path in {}:\n{}",
        depinfo_path.display(),
        depinfo
    );
    assert!(
        !depinfo.contains(&format!("src{sep}./")),
        "restore must not inject the target dir into a parent-relative source path in {}:\n{}",
        depinfo_path.display(),
        depinfo
    );
    assert!(
        // Match either separator so a leaked sentinel can't slip through on
        // Windows (`__kache_root__\`).
        !depinfo.contains("__kache_root__"),
        "restored-facing dep-info must not expose kache sentinels in {}:\n{}",
        depinfo_path.display(),
        depinfo
    );

    let report = kache_report(cache_dir.path());
    assert!(
        report["summary"]["local_hits"].as_u64().unwrap_or(0) >= 1,
        "second build should restore at least one artifact from the local cache: {report:?}"
    );
}

/// True if kache can cache a compile carrying a *probe-keyed* flag on this
/// host, checked by actually running one.
///
/// `-fstack-protector-strong` is `CapturedByProbe` and predates #580, so this
/// measures the platform's `cc -###` support rather than anything this change
/// added. Where the probe cannot be resolved, kache refuses to cache every
/// probe-keyed invocation by design (refusing is the safe direction), and the
/// aws-lc-sys flags below cannot be exercised end to end no matter how they
/// are classified.
///
/// Prints the head of `cc -###` on failure, so a platform that lands here
/// leaves behind the output needed to fix it instead of just a skip.
fn kache_caches_probe_keyed_flags(work: &Path) -> bool {
    let cache_dir = work.join("probe-gate-cache");
    let _cache_daemon = common::DaemonGuard::new(kache_binary(), &cache_dir);
    let source = work.join("gate.c");
    std::fs::create_dir_all(&cache_dir).unwrap();
    std::fs::write(&source, "int gate(void) { return 0; }\n").unwrap();
    settle_writes(&[work]);

    let ok = hermetic_command(
        kache_binary(),
        &cache_dir,
        Some(&isolated_config_path(&cache_dir)),
    )
    .arg("cc")
    .arg("-c")
    .arg(&source)
    .arg("-o")
    .arg(work.join("gate.o"))
    .args(["-fstack-protector-strong", "-O0", "-g0"])
    .current_dir(work)
    .output()
    .map(|o| o.status.success())
    .unwrap_or(false);
    if !ok {
        return false;
    }

    let report = kache_report(&cache_dir);
    if report["summary"]["misses"].as_u64().unwrap_or(0) >= 1 {
        return true;
    }

    let probe = std::process::Command::new("cc")
        .arg("-###")
        .arg("-c")
        .arg(&source)
        .arg("-o")
        .arg(work.join("gate.o"))
        .output()
        .map(|o| String::from_utf8_lossy(&o.stderr).into_owned())
        .unwrap_or_else(|e| format!("(could not run cc -###: {e})"));
    eprintln!(
        "probe-keyed flags do not cache on this host; `cc -###` said:\n{}",
        probe.lines().take(12).collect::<Vec<_>>().join("\n")
    );
    false
}

/// True if `cc` on PATH accepts the GNU-dialect flag set the aws-lc-sys test
/// below drives, checked by actually compiling with it.
///
/// The flags are the ones aws-lc-sys passes to a non-cl-like driver; on a
/// cl-like driver it uses `/FI` instead and this shape never arises, so a
/// compiler that rejects them has nothing to say about the fix. Probing beats
/// guessing from the platform: the runner's `cc` may be MSVC, clang-cl, clang
/// or gcc, and only the driver itself knows which spellings it takes.
fn cc_accepts_gnu_forced_include(dir: &Path) -> bool {
    let header = dir.join("probe.h");
    let source = dir.join("probe.c");
    if std::fs::write(&header, "#define PROBE 1\n").is_err()
        || std::fs::write(&source, "int probe(void) { return PROBE; }\n").is_err()
    {
        return false;
    }
    std::process::Command::new("cc")
        .arg("-c")
        .arg(&source)
        .arg("-o")
        .arg(dir.join("probe.o"))
        .arg(format!("--include={}", header.display()))
        .args(["-fwrapv", "--param", "ssp-buffer-size=4", "-O0"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// First lines of `cc -###` stderr for the given compile args — the one fact
/// a probe-resolution failure report needs (#626).
fn cc_probe_stderr_head(cwd: &Path, args: &[&str]) -> String {
    std::process::Command::new("cc")
        .arg("-###")
        .args(args)
        .current_dir(cwd)
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stderr)
                .lines()
                .take(12)
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_else(|e| format!("(could not run cc -###: {e})"))
}

/// Do a real raw compile with each flag the #626 test keys on. Deliberately
/// NOT gated on `-###` parsing — gating on the machinery under test would
/// recreate the vacuity #626 is about. Old or vendor-derived drivers that
/// reject one of these flags skip the test instead of false-failing.
fn cc_accepts_probe_keyed_test_flags(dir: &Path) -> bool {
    let source = dir.join("flag-support.c");
    if std::fs::write(&source, "int flag_support(void) { return 0; }\n").is_err() {
        return false;
    }
    ["-fstack-protector-strong", "-fwrapv", "-fno-wrapv"]
        .iter()
        .all(|flag| {
            std::process::Command::new("cc")
                .args(["-c", "-O0", "-g0"])
                .arg(&source)
                .arg("-o")
                .arg(dir.join("flag-support.o"))
                .arg(flag)
                .output()
                .map(|output| output.status.success())
                .unwrap_or(false)
        })
}

/// Live verification for #626: a probe-keyed flag must produce a real cache
/// entry, and different values of a probe-keyed knob must key differently.
///
/// #607's two bugs each made `resolve_invocation` return `None` on Windows,
/// so every `CapturedByProbe` flag refused fail-closed and passed through —
/// builds correct, caching silently gone, and every prior test either ran
/// against frozen `-###` fixtures or skipped when resolution failed. On a
/// gcc/clang-family `cc` (both families support `-###` and both have an
/// extractor) this test therefore FAILS when the probe resolves nothing; it
/// skips only for a missing `cc` or a non-gnu/clang driver, where `-###`
/// resolution genuinely does not apply.
#[test]
fn probe_keyed_flags_cache_and_key_on_value_live() {
    let work = TempDir::new().unwrap();

    // Family gate, run-and-check like every other compiler gate here: a
    // preprocessed marker TU says what the driver is, `which` does not.
    let family_src = work.path().join("family.c");
    std::fs::write(
        &family_src,
        "#if defined(__clang__)\nKACHE_TEST_CLANG\n#elif defined(__GNUC__)\nKACHE_TEST_GNU\n#endif\n",
    )
    .unwrap();
    let family = std::process::Command::new("cc")
        .args(["-E", "-P", "-x", "c"])
        .arg(&family_src)
        .output()
        .ok();
    if common::skip_unless(family.is_some(), "`cc` on PATH") {
        return;
    }
    let family = family.unwrap();
    let family_out = String::from_utf8_lossy(&family.stdout);
    let gcc_or_clang = family.status.success()
        && (family_out.contains("KACHE_TEST_CLANG") || family_out.contains("KACHE_TEST_GNU"));
    if common::skip_unless(gcc_or_clang, "a gcc/clang-family `cc` driver") {
        return;
    }
    if !cc_accepts_probe_keyed_test_flags(work.path()) {
        eprintln!("skipping: `cc` does not accept the probe-keyed test flags");
        return;
    }

    build_kache();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    std::fs::write(work.path().join("tu.c"), "int tu(void) { return 7; }\n").unwrap();

    // `-fstack-protector-strong` is `CapturedByProbe`; a cold compile that
    // records no miss means kache refused (unresolvable probe) and passed
    // through — the #626 silent-refusal class this test exists to catch.
    let strong = [
        "cc",
        "-c",
        "tu.c",
        "-o",
        "tu.o",
        "-fstack-protector-strong",
        "-O0",
        "-g0",
    ];
    run_kache_cc(work.path(), cache_dir.path(), &strong);
    let report = kache_report(cache_dir.path());
    assert_eq!(
        report["summary"]["misses"].as_u64(),
        Some(1),
        "probe-keyed flag was passed through instead of cached on a \
         gcc/clang-family driver (#626).\n`cc -###` said:\n{}\nevents.jsonl:\n{}",
        cc_probe_stderr_head(work.path(), &strong[1..]),
        std::fs::read_to_string(cache_dir.path().join("events.jsonl"))
            .unwrap_or_else(|e| format!("(unreadable: {e})"))
    );

    // The entry must be real: the same compile hits it. The output is
    // removed before every re-run — an existing output file takes the #645
    // passthrough path and would never consult the cache.
    std::fs::remove_file(work.path().join("tu.o")).unwrap();
    run_kache_cc(work.path(), cache_dir.path(), &strong);
    let report = kache_report(cache_dir.path());
    assert_cc_report_counts(&report, 1, 1);

    // Distinct values of probe-keyed knobs key apart exactly when the driver
    // resolves them to different compile lines. A value that equals the
    // driver's default (Alpine GCC enables -fstack-protector-strong, and
    // -fno-wrapv is everyone's default) resolves to the same line and
    // correctly shares the entry, so the expectation comes from `cc -###`
    // rather than from an assumption about the host's defaults. A new
    // spelling has no read-set memo and compiles before it is keyed, so it
    // may miss even when it shares a line; it must never hit when it does not.
    let wrapv = ["cc", "-c", "tu.c", "-o", "tu.o", "-fwrapv", "-O0", "-g0"];
    let no_wrapv = ["cc", "-c", "tu.c", "-o", "tu.o", "-fno-wrapv", "-O0", "-g0"];
    let sets = [&strong[..], &wrapv[..], &no_wrapv[..]];
    let lines: Vec<String> = sets.iter().map(|set| resolved_compile_line(work.path(), &set[1..])).collect();
    let mut hits = 1;
    for (index, set) in sets.iter().enumerate().skip(1) {
        std::fs::remove_file(work.path().join("tu.o")).unwrap();
        run_kache_cc(work.path(), cache_dir.path(), set);
        let report = kache_report(cache_dir.path());
        let now = report["summary"]["local_hits"].as_u64().unwrap_or_default();
        assert!(
            now == hits || (now == hits + 1 && lines[..index].contains(&lines[index])),
            "{:?} may hit only an entry whose resolved compile line it shares: {report:?}",
            &set[5..6]
        );
        hits = now;
    }

    // The last entry is reusable: repeating its flags hits.
    std::fs::remove_file(work.path().join("tu.o")).unwrap();
    run_kache_cc(work.path(), cache_dir.path(), &no_wrapv);
    let report = kache_report(cache_dir.path());
    assert_eq!(
        report["summary"]["local_hits"].as_u64(),
        Some(hits + 1),
        "repeated -fno-wrapv compile should hit its own entry: {report:?}"
    );

    // Key-level proof, straight from the events: keys are equal exactly when
    // the resolved compile lines are.
    let events = report["all_events"]
        .as_seq()
        .expect("report should include all_events");
    assert_eq!(events.len(), 5, "expected one event per compile: {report:?}");
    let key = |index: usize| {
        let key = events[index]["cache_key"].as_str().unwrap_or_default();
        assert!(!key.is_empty(), "every event should carry a cache key: {:?}", events[index]);
        key
    };
    let set_keys = [key(0), key(2), key(3)];
    for a in 0..3 {
        for b in a + 1..3 {
            assert_eq!(
                set_keys[a] == set_keys[b],
                lines[a] == lines[b],
                "flag sets {a} and {b}: keys must match exactly when `cc -###` resolves them alike: {report:?}"
            );
        }
    }
}

/// The driver's resolved compile line for `args`, as `cc -###` prints it.
fn resolved_compile_line(cwd: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("cc")
        .arg("-###")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("running cc -###");
    String::from_utf8_lossy(&output.stderr)
        .lines()
        .find(|line| line.contains("cc1"))
        .unwrap_or_else(|| panic!("cc -### printed no compile line for {args:?}"))
        .to_string()
}

/// Regression for #645. Existing output symlink semantics differ by compiler:
/// GCC writes through the link, while some clang versions replace it. Kache
/// must passthrough and match the selected compiler instead of unlinking first.
#[cfg(unix)]
#[test]
fn test_cc_existing_symlink_output_matches_selected_compiler() {
    use std::os::unix::fs::symlink;

    build_kache();
    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let control = project.path().join("control");
    let seed = project.path().join("seed");
    let wrapped = project.path().join("wrapped");
    std::fs::create_dir_all(&control).unwrap();
    std::fs::create_dir_all(&seed).unwrap();
    std::fs::create_dir_all(&wrapped).unwrap();

    let source = project.path().join("foo.c");
    std::fs::write(&source, "int f(void) { return 42; }\n").unwrap();
    let control_target = control.join("real.o");
    let control_output = control.join("link.o");
    let wrapped_target = wrapped.join("real.o");
    let wrapped_output = wrapped.join("link.o");
    for target in [&control_target, &wrapped_target] {
        std::fs::write(target, b"original").unwrap();
    }
    symlink("real.o", &control_output).unwrap();
    symlink("real.o", &wrapped_output).unwrap();

    let plain = std::process::Command::new("cc")
        .arg("-c")
        .arg(&source)
        .arg("-o")
        .arg(&control_output)
        .args(["-O0", "-g0"])
        .output()
        .expect("failed to run control cc");
    assert!(
        plain.status.success(),
        "control cc failed: {}",
        String::from_utf8_lossy(&plain.stderr)
    );

    let source_str = source.to_string_lossy().into_owned();
    let seed_output = seed.join("link.o");
    let seed_output_str = seed_output.to_string_lossy().into_owned();
    run_kache_cc(
        project.path(),
        cache_dir.path(),
        &[
            "cc",
            "-c",
            &source_str,
            "-o",
            &seed_output_str,
            "-O0",
            "-g0",
        ],
    );
    assert!(seed_output.is_file(), "seed compile must produce an object");

    // The seed has the same source, flags, and output basename, so it creates
    // the entry this invocation would hit if the symlink-specific refusal were
    // accidentally bypassed. The wrapper must still run the selected compiler.
    let wrapped_output_str = wrapped_output.to_string_lossy().into_owned();
    run_kache_cc(
        project.path(),
        cache_dir.path(),
        &[
            "cc",
            "-c",
            &source_str,
            "-o",
            &wrapped_output_str,
            "-O0",
            "-g0",
        ],
    );

    let control_is_symlink = std::fs::symlink_metadata(&control_output)
        .unwrap()
        .file_type()
        .is_symlink();
    let wrapped_is_symlink = std::fs::symlink_metadata(&wrapped_output)
        .unwrap()
        .file_type()
        .is_symlink();
    assert_eq!(
        wrapped_is_symlink, control_is_symlink,
        "kache must preserve the selected compiler's symlink semantics"
    );
    assert_eq!(
        std::fs::read(&wrapped_target).unwrap() != b"original",
        std::fs::read(&control_target).unwrap() != b"original",
        "kache and the control compiler must update the same referent"
    );

    let report = kache_report(cache_dir.path());
    assert_eq!(report["summary"]["passthroughs"].as_u64(), Some(1));
    assert_cc_report_counts(&report, 1, 0);
}

/// Read-only regular files are user-owned, not evidence of a Kache restore.
/// Normal and disabled wrapper paths must produce the selected compiler's
/// status and leave/replace the directory entry exactly as that compiler does.
#[cfg(unix)]
#[test]
fn test_cc_existing_readonly_output_matches_selected_compiler() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn prepare(path: &Path) -> std::fs::File {
        std::fs::write(path, b"user-owned").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o444)).unwrap();
        // Keep the original inode alive so a remove-and-recreate compiler
        // cannot immediately receive the same inode number and look like an
        // in-place write (observed on ext4 in Linux CI).
        std::fs::File::open(path).unwrap()
    }

    fn state(path: &Path, before: &std::fs::File) -> (bool, bool, bool, u32) {
        let Ok(meta) = std::fs::metadata(path) else {
            return (false, false, true, 0);
        };
        let before = before.metadata().unwrap();
        (
            true,
            (meta.dev(), meta.ino()) == (before.dev(), before.ino()),
            std::fs::read(path).unwrap() != b"user-owned",
            meta.permissions().mode() & 0o777,
        )
    }

    build_kache();
    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let control_dir = project.path().join("control");
    let seed_dir = project.path().join("seed");
    let wrapped_dir = project.path().join("wrapped");
    let disabled_dir = project.path().join("disabled");
    for dir in [&control_dir, &seed_dir, &wrapped_dir, &disabled_dir] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let source = project.path().join("foo.c");
    std::fs::write(&source, "int f(void) { return 42; }\n").unwrap();
    let source_str = source.to_string_lossy().into_owned();

    let seed_output = seed_dir.join("output.o");
    let seed_str = seed_output.to_string_lossy().into_owned();
    run_kache_cc(
        project.path(),
        cache_dir.path(),
        &["cc", "-c", &source_str, "-o", &seed_str, "-O0", "-g0"],
    );

    let control_output = control_dir.join("output.o");
    let control_before = prepare(&control_output);
    let plain = std::process::Command::new("cc")
        .arg("-c")
        .arg(&source)
        .arg("-o")
        .arg(&control_output)
        .args(["-O0", "-g0"])
        .output()
        .expect("failed to run control cc");
    let plain_state = state(&control_output, &control_before);

    let wrapped_output = wrapped_dir.join("output.o");
    let wrapped_before = prepare(&wrapped_output);
    let wrapped = hermetic_command(
        kache_binary(),
        cache_dir.path(),
        Some(&isolated_config_path(cache_dir.path())),
    )
    .args(["cc", "-c"])
    .arg(&source)
    .arg("-o")
    .arg(&wrapped_output)
    .args(["-O0", "-g0"])
    .current_dir(project.path())
    .output()
    .expect("failed to run wrapped cc");

    assert_eq!(wrapped.status.code(), plain.status.code());
    assert_eq!(state(&wrapped_output, &wrapped_before), plain_state);
    let report = kache_report(cache_dir.path());
    assert_eq!(report["summary"]["passthroughs"].as_u64(), Some(1));
    assert_cc_report_counts(&report, 1, 0);

    let disabled_output = disabled_dir.join("output.o");
    let disabled_before = prepare(&disabled_output);
    let disabled = hermetic_command(
        kache_binary(),
        cache_dir.path(),
        Some(&isolated_config_path(cache_dir.path())),
    )
    .args(["cc", "-c"])
    .arg(&source)
    .arg("-o")
    .arg(&disabled_output)
    .args(["-O0", "-g0"])
    .current_dir(project.path())
    .env("KACHE_DISABLED", "1")
    .output()
    .expect("failed to run disabled wrapped cc");
    assert_eq!(disabled.status.code(), plain.status.code());
    assert_eq!(state(&disabled_output, &disabled_before), plain_state);
}

/// Refused C/C++ invocations are a true process passthrough: byte streams and
/// exit status must not be buffered through UTF-8 conversion.
#[cfg(unix)]
#[test]
fn test_cc_passthrough_preserves_non_utf8_streams_and_exit_status() {
    build_kache();
    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let shell = std::process::Command::new("sh")
        .args(["-c", "command -v sh"])
        .output()
        .expect("sh must be available on PATH");
    assert!(shell.status.success());
    let shell = String::from_utf8(shell.stdout).unwrap();
    let fake_cc = project.path().join("cc");
    kache_fs::testutil::write_executable(
        &fake_cc,
        format!(
            "#!{}\nprintf '\\377'\nprintf '\\376' >&2\nexit 7\n",
            shell.trim()
        ),
    );
    let output_path = project.path().join("existing.o");
    std::fs::write(&output_path, b"existing").unwrap();

    let output = hermetic_command(
        kache_binary(),
        cache_dir.path(),
        Some(&isolated_config_path(cache_dir.path())),
    )
    .arg(&fake_cc)
    .args(["-c", "foo.c", "-o"])
    .arg(&output_path)
    .current_dir(project.path())
    .env_remove("KACHE_LOG")
    .env_remove("KACHE_PROGRESS")
    .output()
    .expect("failed to run kache cc passthrough");

    assert_eq!(output.status.code(), Some(7));
    assert_eq!(output.stdout, [0xff]);
    assert_eq!(output.stderr, [0xfe]);
    assert_eq!(std::fs::read(&output_path).unwrap(), b"existing");
}

/// A writable hardlinked `-o` needs the selected compiler's overwrite
/// semantics just like a symlink. Even with a matching cache entry present,
/// kache must passthrough instead of unlinking one name of the hardlink pair.
#[cfg(unix)]
#[test]
fn test_cc_existing_writable_hardlink_output_matches_selected_compiler() {
    use std::os::unix::fs::MetadataExt;

    fn reset_pair(referent: &Path, output: &Path) {
        if output.exists() {
            std::fs::remove_file(output).unwrap();
        }
        if referent.exists() {
            std::fs::remove_file(referent).unwrap();
        }
        std::fs::write(referent, b"original").unwrap();
        std::fs::hard_link(referent, output).unwrap();
        let meta = std::fs::metadata(output).unwrap();
        assert!(!meta.permissions().readonly());
        assert_eq!(meta.nlink(), 2);
    }

    fn link_state(referent: &Path, output: &Path) -> (bool, u64, u64) {
        let referent_meta = std::fs::metadata(referent).unwrap();
        let output_meta = std::fs::metadata(output).unwrap();
        (
            (referent_meta.dev(), referent_meta.ino()) == (output_meta.dev(), output_meta.ino()),
            referent_meta.nlink(),
            output_meta.nlink(),
        )
    }

    build_kache();
    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let seed_dir = project.path().join("seed");
    let hardlink_dir = project.path().join("hardlink");
    std::fs::create_dir_all(&seed_dir).unwrap();
    std::fs::create_dir_all(&hardlink_dir).unwrap();
    let source = project.path().join("foo.c");
    std::fs::write(&source, "int f(void) { return 42; }\n").unwrap();

    let source_str = source.to_string_lossy().into_owned();
    let seed_output = seed_dir.join("output.o");
    let seed_output_str = seed_output.to_string_lossy().into_owned();
    run_kache_cc(
        project.path(),
        cache_dir.path(),
        &[
            "cc",
            "-c",
            &source_str,
            "-o",
            &seed_output_str,
            "-O0",
            "-g0",
        ],
    );

    let referent = hardlink_dir.join("real.o");
    let output = hardlink_dir.join("output.o");
    let output_str = output.to_string_lossy().into_owned();
    reset_pair(&referent, &output);
    let plain = std::process::Command::new("cc")
        .arg("-c")
        .arg(&source)
        .arg("-o")
        .arg(&output)
        .args(["-O0", "-g0"])
        .output()
        .expect("failed to run control cc");
    assert!(
        plain.status.success(),
        "control cc failed: {}",
        String::from_utf8_lossy(&plain.stderr)
    );
    let plain_state = link_state(&referent, &output);
    let plain_referent = std::fs::read(&referent).unwrap();

    reset_pair(&referent, &output);
    run_kache_cc(
        project.path(),
        cache_dir.path(),
        &["cc", "-c", &source_str, "-o", &output_str, "-O0", "-g0"],
    );

    assert_eq!(
        link_state(&referent, &output),
        plain_state,
        "kache must preserve the selected compiler's hardlink semantics"
    );
    assert_eq!(
        std::fs::read(&referent).unwrap(),
        plain_referent,
        "kache and the control compiler must leave identical referent bytes"
    );

    let report = kache_report(cache_dir.path());
    assert_eq!(report["summary"]["passthroughs"].as_u64(), Some(1));
    assert_cc_report_counts(&report, 1, 0);
}

/// Read-only hardlinks are no more Kache-owned than writable hardlinks. The
/// wrapper must not unlink one name before the selected compiler sees it.
#[cfg(unix)]
#[test]
fn test_cc_existing_readonly_hardlink_output_matches_selected_compiler() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn prepare(dir: &Path) -> (PathBuf, PathBuf, (u64, u64)) {
        let referent = dir.join("real.o");
        let output = dir.join("output.o");
        std::fs::write(&referent, b"user-owned").unwrap();
        std::fs::hard_link(&referent, &output).unwrap();
        std::fs::set_permissions(&output, std::fs::Permissions::from_mode(0o444)).unwrap();
        let meta = std::fs::metadata(&output).unwrap();
        (referent, output, (meta.dev(), meta.ino()))
    }

    fn state(referent: &Path, output: &Path, before: (u64, u64)) -> (bool, bool, u64, bool, u32) {
        let referent_meta = std::fs::metadata(referent).unwrap();
        let output_meta = std::fs::metadata(output).unwrap();
        (
            (referent_meta.dev(), referent_meta.ino()) == (output_meta.dev(), output_meta.ino()),
            (output_meta.dev(), output_meta.ino()) == before,
            output_meta.nlink(),
            std::fs::read(referent).unwrap() != b"user-owned",
            output_meta.permissions().mode() & 0o777,
        )
    }

    build_kache();
    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let control_dir = project.path().join("control");
    let seed_dir = project.path().join("seed");
    let wrapped_dir = project.path().join("wrapped");
    for dir in [&control_dir, &seed_dir, &wrapped_dir] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let source = project.path().join("foo.c");
    std::fs::write(&source, "int f(void) { return 42; }\n").unwrap();
    let source_str = source.to_string_lossy().into_owned();
    let seed_output = seed_dir.join("output.o");
    let seed_str = seed_output.to_string_lossy().into_owned();
    run_kache_cc(
        project.path(),
        cache_dir.path(),
        &["cc", "-c", &source_str, "-o", &seed_str, "-O0", "-g0"],
    );

    let (control_referent, control_output, control_before) = prepare(&control_dir);
    let plain = std::process::Command::new("cc")
        .arg("-c")
        .arg(&source)
        .arg("-o")
        .arg(&control_output)
        .args(["-O0", "-g0"])
        .output()
        .expect("failed to run control cc");
    let plain_state = state(&control_referent, &control_output, control_before);

    let (wrapped_referent, wrapped_output, wrapped_before) = prepare(&wrapped_dir);
    let wrapped = hermetic_command(
        kache_binary(),
        cache_dir.path(),
        Some(&isolated_config_path(cache_dir.path())),
    )
    .args(["cc", "-c"])
    .arg(&source)
    .arg("-o")
    .arg(&wrapped_output)
    .args(["-O0", "-g0"])
    .current_dir(project.path())
    .output()
    .expect("failed to run wrapped cc");

    assert_eq!(wrapped.status.code(), plain.status.code());
    assert_eq!(
        state(&wrapped_referent, &wrapped_output, wrapped_before),
        plain_state
    );
    let report = kache_report(cache_dir.path());
    assert_eq!(report["summary"]["passthroughs"].as_u64(), Some(1));
    assert_cc_report_counts(&report, 1, 0);
}

/// Exact device-node regression for #645. Run only as the current non-root
/// process: the broken implementation attempted to unlink `/dev/null`, so a
/// root test of the pre-fix code would damage its own test environment.
#[cfg(unix)]
#[test]
fn test_cc_dev_null_output_is_passthrough_and_preserved() {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    if common::skip_if_host_limit(common::running_as_root(), "the /dev/null regression as root") {
        return;
    }

    let dev_null = Path::new("/dev/null");
    let before = std::fs::symlink_metadata(dev_null).expect("stat /dev/null before compile");
    assert!(
        before.file_type().is_char_device(),
        "precondition: /dev/null must be a character device"
    );
    let before_identity = (before.dev(), before.ino(), before.rdev(), before.mode());

    build_kache();
    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    std::fs::write(project.path().join("foo.c"), "int f(void) { return 42; }\n").unwrap();

    run_kache_cc(
        project.path(),
        cache_dir.path(),
        &["cc", "-c", "foo.c", "-o", "/dev/null", "-O0", "-g0"],
    );

    let after = std::fs::symlink_metadata(dev_null).expect("stat /dev/null after compile");
    assert!(
        after.file_type().is_char_device(),
        "kache must not replace /dev/null with a regular file"
    );
    assert_eq!(
        (after.dev(), after.ino(), after.rdev(), after.mode()),
        before_identity,
        "kache must not unlink, replace, or chmod /dev/null"
    );

    let report = kache_report(cache_dir.path());
    assert_eq!(report["summary"]["passthroughs"].as_u64(), Some(1));
    assert_cc_report_counts(&report, 0, 0);
    let refusal_reasons = report["bypass"]["reasons"]
        .as_seq()
        .expect("report should include passthrough reasons");
    assert!(
        refusal_reasons.iter().any(|entry| {
            entry["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("requires compiler write semantics"))
        }),
        "report must attribute /dev/null passthrough to output-path safety: {report:?}"
    );
}

/// C/C++ cache materialization must never recreate the read-only/shared shape
/// that forced unsafe pre-cleaning. A private writable output remains cacheable,
/// while every restored output remains independently compiler-writable.
#[cfg(unix)]
#[test]
fn test_cc_cache_output_stays_writable_across_miss_hit_and_recompile() {
    use std::os::unix::fs::PermissionsExt;

    build_kache();
    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let source = project.path().join("foo.c");
    let output = project.path().join("foo.o");
    std::fs::write(&source, "int f(void) { return 1; }\n").unwrap();

    let source_str = source.to_string_lossy().into_owned();
    let output_str = output.to_string_lossy().into_owned();
    let args = ["cc", "-c", &source_str, "-o", &output_str, "-O0", "-g0"];

    run_kache_cc(project.path(), cache_dir.path(), &args);
    let miss_mode = std::fs::metadata(&output).unwrap().permissions().mode() & 0o777;
    assert_ne!(miss_mode & 0o200, 0, "miss output must stay owner-writable");

    std::fs::remove_file(&output).unwrap();
    run_kache_cc(project.path(), cache_dir.path(), &args);
    let hit_mode = std::fs::metadata(&output).unwrap().permissions().mode() & 0o777;
    assert_eq!(hit_mode, miss_mode, "hit must restore the compiler's mode");
    assert_ne!(hit_mode & 0o200, 0, "hit output must be owner-writable");

    std::fs::write(&source, "int f(void) { return 2002; }\n").unwrap();
    run_kache_cc(project.path(), cache_dir.path(), &args);
    assert_ne!(
        std::fs::metadata(&output).unwrap().permissions().mode() & 0o200,
        0,
        "compiler must overwrite the warm output without unsafe pre-clean"
    );

    let report = kache_report(cache_dir.path());
    assert_cc_report_counts(&report, 2, 1);
    assert_eq!(report["summary"]["passthroughs"].as_u64(), Some(0));
}

/// Regression for #744: an ordinary compiler-owned object remains cacheable
/// when the build system leaves it in place. This covers both halves of the
/// regression: a matching key may replace the stale object from cache, and a
/// configuration change must compile and store rather than pass through.
#[test]
fn test_cc_existing_plain_output_hits_and_reconfigured_miss_is_stored() {
    build_kache();
    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let source = project.path().join("foo.c");
    let output = project.path().join("foo.o");
    std::fs::write(&source, "int f(void) { return 42; }\n").unwrap();

    let source_str = source.to_string_lossy().into_owned();
    let output_str = output.to_string_lossy().into_owned();
    let o0 = ["cc", "-c", &source_str, "-o", &output_str, "-O0", "-g0"];
    let o2 = ["cc", "-c", &source_str, "-o", &output_str, "-O2", "-g0"];

    run_kache_cc(project.path(), cache_dir.path(), &o0);
    let cached_o0 = std::fs::read(&output).unwrap();

    std::fs::write(&output, b"stale ordinary object").unwrap();
    run_kache_cc(project.path(), cache_dir.path(), &o0);
    assert_eq!(
        std::fs::read(&output).unwrap(),
        cached_o0,
        "an existing private regular object must be replaceable on a cache hit"
    );

    run_kache_cc(project.path(), cache_dir.path(), &o2);
    std::fs::remove_file(&output).unwrap();
    run_kache_cc(project.path(), cache_dir.path(), &o2);

    let report = kache_report(cache_dir.path());
    let summary = &report["summary"];
    assert_eq!(summary["local_hits"].as_u64(), Some(2));
    assert_eq!(summary["passthroughs"].as_u64(), Some(0));
    assert_eq!(
        summary["misses"].as_u64().unwrap_or(0) + summary["dups"].as_u64().unwrap_or(0),
        2,
        "both cold configurations must be admitted to the cache"
    );
}

/// A cache hit must not create an output directory that the selected compiler
/// would reject as missing.
#[cfg(unix)]
#[test]
fn test_cc_hit_preserves_missing_parent_failure() {
    build_kache();
    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let source = project.path().join("foo.c");
    let seed_dir = project.path().join("seed");
    std::fs::create_dir(&seed_dir).unwrap();
    std::fs::write(&source, "int f(void) { return 42; }\n").unwrap();
    let source_str = source.to_string_lossy().into_owned();
    let seed_output = seed_dir.join("foo.o");
    let seed_str = seed_output.to_string_lossy().into_owned();
    run_kache_cc(
        project.path(),
        cache_dir.path(),
        &["cc", "-c", &source_str, "-o", &seed_str, "-O0", "-g0"],
    );

    let control_parent = project.path().join("missing-control");
    let control_output = control_parent.join("foo.o");
    let plain = std::process::Command::new("cc")
        .arg("-c")
        .arg(&source)
        .arg("-o")
        .arg(&control_output)
        .args(["-O0", "-g0"])
        .output()
        .expect("failed to run control cc");

    let wrapped_parent = project.path().join("missing-wrapped");
    let wrapped_output = wrapped_parent.join("foo.o");
    let wrapped = hermetic_command(
        kache_binary(),
        cache_dir.path(),
        Some(&isolated_config_path(cache_dir.path())),
    )
    .args(["cc", "-c"])
    .arg(&source)
    .arg("-o")
    .arg(&wrapped_output)
    .args(["-O0", "-g0"])
    .current_dir(project.path())
    .output()
    .expect("failed to run wrapped cc");

    assert_eq!(wrapped.status.code(), plain.status.code());
    assert!(!control_parent.exists());
    assert!(!wrapped_parent.exists());
    let report = kache_report(cache_dir.path());
    assert_cc_report_counts(&report, 1, 0);
    assert_eq!(report["summary"]["passthroughs"].as_u64(), Some(1));
}

/// Relative dep-info can require no content transform, so the raw blob restore
/// path must still produce independent outputs with the current invocation's
/// umask, not the producer's cached mode.
#[cfg(unix)]
#[test]
fn test_cc_relative_depinfo_stays_writable_across_repeated_hits() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::os::unix::process::CommandExt;

    fn run_with_umask(project: &Path, cache_dir: &Path, args: &[&str], mask: u32) {
        settle_writes(&[project]);
        let mut command = hermetic_command(
            kache_binary(),
            cache_dir,
            Some(&isolated_config_path(cache_dir)),
        );
        command
            .args(args)
            .current_dir(project)
            .env("KACHE_LOG", "kache=debug");
        // SAFETY: pre_exec runs after fork in the child, and umask is an
        // async-signal-safe syscall that changes only that child process.
        unsafe {
            command.pre_exec(move || {
                libc::umask(mask as libc::mode_t);
                Ok(())
            });
        }
        let output = command.output().expect("failed to run kache cc");
        assert!(
            output.status.success(),
            "kache cc failed.\nargs: {args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    build_kache();
    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    std::fs::create_dir(project.path().join("build")).unwrap();
    std::fs::write(project.path().join("foo.c"), "int f(void) { return 42; }\n").unwrap();
    let args = [
        "cc",
        "-c",
        "foo.c",
        "-MMD",
        "-MF",
        "build/foo.d",
        "-o",
        "build/foo.o",
        "-O0",
        "-g0",
    ];
    let object = project.path().join("build/foo.o");
    let depinfo = project.path().join("build/foo.d");

    run_with_umask(project.path(), cache_dir.path(), &args, 0o000);
    let miss_modes = (
        std::fs::metadata(&object).unwrap().permissions().mode() & 0o777,
        std::fs::metadata(&depinfo).unwrap().permissions().mode() & 0o777,
    );
    assert_eq!(miss_modes, (0o666, 0o666));

    std::fs::remove_file(&object).unwrap();
    std::fs::remove_file(&depinfo).unwrap();
    run_with_umask(project.path(), cache_dir.path(), &args, 0o077);
    for path in [&object, &depinfo] {
        let meta = std::fs::metadata(path).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        assert_eq!(
            meta.nlink(),
            1,
            "{} must not share a blob inode",
            path.display()
        );
    }

    std::fs::remove_file(&object).unwrap();
    std::fs::remove_file(&depinfo).unwrap();
    run_with_umask(project.path(), cache_dir.path(), &args, 0o022);
    for path in [&object, &depinfo] {
        let meta = std::fs::metadata(path).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o644);
        assert_eq!(meta.nlink(), 1);
    }

    let report = kache_report(cache_dir.path());
    assert_cc_report_counts(&report, 1, 2);
}

/// aws-lc-sys drives BoringSSL symbol prefixing with
/// `--include=<generated-include>/boringssl_prefix_symbols*.h` and compiles
/// jitterentropy with `-fwrapv --param ssp-buffer-size=4`. Unclassified,
/// those flags sent ~62 TUs through as passthrough, so the archive they land
/// in differed per checkout and the `extern:` content hash re-keyed the whole
/// rustls/TLS subtree above it (#580).
///
/// Two project dirs share one cache and one forced-include header — the
/// registry-path shape, where the header is stable across checkouts but the
/// source dir is not. The second dir must hit the first dir's entry.
#[test]
fn test_cc_forced_include_and_param_converge_across_clones_issue_580() {
    let probe_dir = TempDir::new().unwrap();
    if !cc_accepts_gnu_forced_include(probe_dir.path()) {
        eprintln!(
            "skipping: `cc` does not accept --include=/-fwrapv/--param \
             (cl-like driver, or no cc on PATH)"
        );
        return;
    }
    build_kache();
    // Two of the flags under test are probe-keyed, so a host that cannot
    // resolve `cc -###` refuses to cache them however they are classified.
    // That is a pre-existing platform gap (see the message this prints), not
    // something the classification change can fix.
    if !kache_caches_probe_keyed_flags(probe_dir.path()) {
        eprintln!("skipping: probe-keyed flags are not cacheable on this host");
        return;
    }

    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    // Stands in for `$CARGO_HOME/registry/src/…/generated-include` — one
    // absolute path both clones pass verbatim.
    let shared = TempDir::new().unwrap();
    let prefix_header = shared.path().join("boringssl_prefix_symbols.h");
    std::fs::write(&prefix_header, "#define AWS_LC_PFX(name) pfx_##name\n").unwrap();

    let source = "#if !defined(AWS_LC_PFX)\n#error \"forced include did not apply\"\n#endif\n\
         int AWS_LC_PFX(add_one)(int a) { return a + 1; }\n";

    let clone_a = TempDir::new().unwrap();
    let clone_b = TempDir::new().unwrap();
    for clone in [&clone_a, &clone_b] {
        std::fs::write(clone.path().join("bcm.c"), source).unwrap();
    }

    let forced_include = format!("--include={}", prefix_header.display());
    let args = [
        "cc",
        "-c",
        "bcm.c",
        "-o",
        "bcm.o",
        &forced_include,
        "-fwrapv",
        "--param",
        "ssp-buffer-size=4",
        "-O0",
        "-g0",
    ];

    // Cold: compiles and stores. A passthrough would record neither, so the
    // miss count is what proves the flags classified at all.
    run_kache_cc(clone_a.path(), cache_dir.path(), &args);
    assert!(clone_a.path().join("bcm.o").exists());
    let report = kache_report(cache_dir.path());
    // Named assertion with the raw event log attached: "left: Some(0), right:
    // Some(1)" says nothing about WHY kache declined, and the reason (a
    // passthrough reason string, an unresolvable `-###` probe) is the whole
    // content of a failure here.
    assert_eq!(
        report["summary"]["misses"].as_u64(),
        Some(1),
        "cold compile must be cached, not passed through.\nevents.jsonl:\n{}",
        std::fs::read_to_string(cache_dir.path().join("events.jsonl"))
            .unwrap_or_else(|e| format!("(unreadable: {e})"))
    );
    assert_cc_report_counts(&report, 1, 0);

    // Different source dir, same content and same forced-include path.
    run_kache_cc(clone_b.path(), cache_dir.path(), &args);
    assert!(clone_b.path().join("bcm.o").exists());
    let report = kache_report(cache_dir.path());
    assert_cc_report_counts(&report, 1, 1);

    // The opposite `-fwrapv` polarity must NOT hit — both clang and gcc
    // resolve the two spellings to different cc1 token streams, so this
    // guards the missed-polarity class of #422/#426 on the flag added here.
    //
    // Asserted as "local_hits did not grow", not "misses grew": a distinct
    // key whose object comes out byte-identical (as it does for this TU under
    // clang, where wrapping semantics change nothing about `a + 1`) is
    // recorded as a `dup`, not a miss. Either bucket is correct — a false HIT
    // is the only wrong answer, so that is what the assertion pins.
    //
    // Note what is deliberately NOT asserted: that a changed `--param` VALUE
    // misses. gcc forwards `--param=<name>=<value>` to cc1 (so it does miss
    // there), but clang drops the option before cc1 — and also ignores it, so
    // the objects are identical and the hit is correct rather than lossy. The
    // gcc side of that premise is pinned on a frozen `-###` fixture in
    // `probe::resolve` instead of on whichever compiler runs this test.
    let no_wrapv = [
        "cc",
        "-c",
        "bcm.c",
        "-o",
        "bcm.o",
        &forced_include,
        "-fno-wrapv",
        "--param",
        "ssp-buffer-size=4",
        "-O0",
        "-g0",
    ];
    std::fs::remove_file(clone_a.path().join("bcm.o")).unwrap();
    run_kache_cc(clone_a.path(), cache_dir.path(), &no_wrapv);
    let report = kache_report(cache_dir.path());
    let summary = &report["summary"];
    assert_eq!(
        summary["local_hits"].as_u64(),
        Some(1),
        "-fno-wrapv must not reuse the -fwrapv entry: {report:?}"
    );
    assert_eq!(
        summary["misses"].as_u64().unwrap_or(0) + summary["dups"].as_u64().unwrap_or(0),
        2,
        "-fno-wrapv should have compiled under its own key: {report:?}"
    );
}

/// cc-rs emits `-mno-omit-leaf-frame-pointer` when Rust requests forced
/// frame pointers (and in debug-mode tool setup), so every aws-lc-sys TU of
/// a macOS debug build passed through on it (#839). The flag is
/// `CapturedByProbe`: clang's `-###` resolves it to `-mframe-pointer=all`
/// against the default `-mframe-pointer=non-leaf`, so the resolved-token
/// hash must key the two codegen modes apart.
///
/// Gated like the other probe-keyed tests: a driver that rejects the flag or
/// a host whose `cc -###` cannot resolve skips rather than false-fails.
#[test]
fn test_cc_no_omit_leaf_frame_pointer_keys_on_probe_issue_839() {
    let probe_dir = TempDir::new().unwrap();
    let gate_src = probe_dir.path().join("gate.c");
    std::fs::write(&gate_src, "int gate(void) { return 0; }\n").unwrap();
    let accepts = std::process::Command::new("cc")
        .arg("-c")
        .arg(&gate_src)
        .arg("-o")
        .arg(probe_dir.path().join("gate.o"))
        .args(["-mno-omit-leaf-frame-pointer", "-O0", "-g0"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !accepts {
        eprintln!("skipping: `cc` does not accept -mno-omit-leaf-frame-pointer");
        return;
    }
    // A driver that already passes the flag on every compile (Nix's cc
    // wrapper enables frame pointers) builds both modes the same, so one key
    // is right there.
    let by_default = std::process::Command::new("cc")
        .arg("-###")
        .arg("-c")
        .arg(&gate_src)
        .arg("-o")
        .arg(probe_dir.path().join("gate.o"))
        .output()
        .map(|o| {
            let stderr = String::from_utf8_lossy(&o.stderr);
            stderr.contains("-mno-omit-leaf-frame-pointer") || stderr.contains("-mframe-pointer=all")
        })
        .unwrap_or(false);
    if by_default {
        eprintln!("skipping: `cc` already applies -mno-omit-leaf-frame-pointer by default");
        return;
    }
    build_kache();
    if !kache_caches_probe_keyed_flags(probe_dir.path()) {
        eprintln!("skipping: probe-keyed flags are not cacheable on this host");
        return;
    }

    let work = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    std::fs::write(work.path().join("tu.c"), "int tu(void) { return 7; }\n").unwrap();

    // Cold: compiles and stores. A passthrough records no miss, so this is
    // what proves the flag classified at all.
    let flagged = [
        "cc",
        "-c",
        "tu.c",
        "-o",
        "tu.o",
        "-mno-omit-leaf-frame-pointer",
        "-O0",
        "-g0",
    ];
    run_kache_cc(work.path(), cache_dir.path(), &flagged);
    let report = kache_report(cache_dir.path());
    assert_eq!(
        report["summary"]["misses"].as_u64(),
        Some(1),
        "cold -mno-omit-leaf-frame-pointer compile must be cached, not passed \
         through.\n`cc -###` said:\n{}\nevents.jsonl:\n{}",
        cc_probe_stderr_head(work.path(), &flagged[1..]),
        std::fs::read_to_string(cache_dir.path().join("events.jsonl"))
            .unwrap_or_else(|e| format!("(unreadable: {e})"))
    );

    // The entry is real: the same compile hits it.
    std::fs::remove_file(work.path().join("tu.o")).unwrap();
    run_kache_cc(work.path(), cache_dir.path(), &flagged);
    let report = kache_report(cache_dir.path());
    assert_cc_report_counts(&report, 1, 1);

    // The default frame-pointer mode must NOT hit the flagged entry: clang
    // resolves the two to `-mframe-pointer=all` vs `-mframe-pointer=non-leaf`
    // in the cc1 stream, so a false hit would mean the probe under-keys a
    // codegen difference. Asserted as "local_hits did not grow" (a distinct
    // key with byte-identical output records as a `dup`, not a miss).
    let default_mode = ["cc", "-c", "tu.c", "-o", "tu.o", "-O0", "-g0"];
    std::fs::remove_file(work.path().join("tu.o")).unwrap();
    run_kache_cc(work.path(), cache_dir.path(), &default_mode);
    let report = kache_report(cache_dir.path());
    assert_eq!(
        report["summary"]["local_hits"].as_u64(),
        Some(1),
        "default -mframe-pointer=non-leaf must not hit the \
         -mno-omit-leaf-frame-pointer entry: {report:?}"
    );

    // Key-level proof from the events: three compiles, two flag modes,
    // exactly two distinct cache keys.
    let events = report["all_events"]
        .as_seq()
        .expect("report should include all_events");
    assert_eq!(events.len(), 3, "expected one event per compile: {report:?}");
    let keys: rustc_hash::FxHashSet<&str> = events
        .iter()
        .map(|e| {
            let key = e["cache_key"].as_str().unwrap_or_default();
            assert!(!key.is_empty(), "every event should carry a cache key: {e:?}");
            key
        })
        .collect();
    assert_eq!(
        keys.len(),
        2,
        "the two frame-pointer modes must map to distinct cache keys: {report:?}"
    );
}

/// True if `cc` on PATH accepts `-fsanitize-undefined-strip-path-components=-1`,
/// checked by actually compiling with it. The option is clang-only — gcc
/// rejects it, and aws-lc-sys itself adds it only after a compiler support
/// probe — so a driver that rejects it has nothing to say about #840.
fn cc_accepts_ubsan_strip_path_components(dir: &Path) -> bool {
    let source = dir.join("ubsan-strip-probe.c");
    if std::fs::write(&source, "int ubsan_strip_probe(void) { return 0; }\n").is_err() {
        return false;
    }
    std::process::Command::new("cc")
        .arg("-c")
        .arg(&source)
        .arg("-o")
        .arg(dir.join("ubsan-strip-probe.o"))
        .args(["-fsanitize-undefined-strip-path-components=-1", "-O0"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Live end-to-end for #840: aws-lc-sys 0.44 compiles its jitterentropy TUs
/// with `-fsanitize-undefined-strip-path-components=-1` on clang. The flag
/// must not refuse an otherwise cacheable compile, and because its only
/// keying is the resolved `-cc1` token, absence of the flag must key apart
/// from its presence.
#[test]
fn test_cc_ubsan_strip_path_components_caches_issue_840() {
    let probe_dir = TempDir::new().unwrap();
    if !cc_accepts_ubsan_strip_path_components(probe_dir.path()) {
        eprintln!(
            "skipping: `cc` does not accept \
             -fsanitize-undefined-strip-path-components=-1 \
             (non-clang driver, or no cc on PATH)"
        );
        return;
    }
    build_kache();
    // The flag is probe-keyed, so a host that cannot resolve `cc -###`
    // refuses to cache it however it is classified (see the message this
    // gate prints). Pre-existing platform gap, not something the
    // classification change can fix.
    if !kache_caches_probe_keyed_flags(probe_dir.path()) {
        eprintln!("skipping: probe-keyed flags are not cacheable on this host");
        return;
    }

    let work = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    std::fs::write(work.path().join("je.c"), "int je(void) { return 0; }\n").unwrap();

    let with_flag = [
        "cc",
        "-c",
        "je.c",
        "-o",
        "je.o",
        "-fsanitize-undefined-strip-path-components=-1",
        "-O0",
        "-g0",
    ];
    // Cold: compiles and stores. A passthrough would record neither, so the
    // miss count is what proves the flag classified at all. Attach the raw
    // event log — the refusal reason is the whole content of a failure here.
    run_kache_cc(work.path(), cache_dir.path(), &with_flag);
    assert!(work.path().join("je.o").exists());
    let report = kache_report(cache_dir.path());
    assert_eq!(
        report["summary"]["misses"].as_u64(),
        Some(1),
        "cold compile with the #840 flag must be cached, not passed through.\nevents.jsonl:\n{}",
        std::fs::read_to_string(cache_dir.path().join("events.jsonl"))
            .unwrap_or_else(|e| format!("(unreadable: {e})"))
    );

    // The entry must be real: the same compile hits it.
    std::fs::remove_file(work.path().join("je.o")).unwrap();
    run_kache_cc(work.path(), cache_dir.path(), &with_flag);
    let report = kache_report(cache_dir.path());
    assert_cc_report_counts(&report, 1, 1);

    // Absence of the flag must NOT hit — clang leaves the token out of the
    // resolved cc1 stream, so the no-flag compile is a different key.
    // Asserted as "local_hits did not grow", not "misses grew": the flag
    // only strips UBSan metadata paths and this TU carries none, so the
    // object can come out byte-identical and record as a `dup`. Either
    // bucket is correct — a false HIT is the only wrong answer.
    let without_flag = ["cc", "-c", "je.c", "-o", "je.o", "-O0", "-g0"];
    std::fs::remove_file(work.path().join("je.o")).unwrap();
    run_kache_cc(work.path(), cache_dir.path(), &without_flag);
    let report = kache_report(cache_dir.path());
    let summary = &report["summary"];
    assert_eq!(
        summary["local_hits"].as_u64(),
        Some(1),
        "the flag-less compile must not reuse the flagged entry: {report:?}"
    );
    assert_eq!(
        summary["misses"].as_u64().unwrap_or(0) + summary["dups"].as_u64().unwrap_or(0),
        2,
        "the flag-less compile should have compiled under its own key: {report:?}"
    );
}

/// True if `cc` on PATH accepts both `-gdwarf-2` and `-gdwarf-4`, checked
/// by actually compiling with each. A cl-like driver rejects the GNU
/// spellings outright and has nothing to say about #838.
fn cc_accepts_gdwarf_versions(dir: &Path) -> bool {
    let source = dir.join("dwarf-support.c");
    if std::fs::write(&source, "int dwarf_support(void) { return 0; }\n").is_err() {
        return false;
    }
    ["-gdwarf-2", "-gdwarf-4"].iter().all(|flag| {
        std::process::Command::new("cc")
            .args(["-c", "-O0"])
            .arg(&source)
            .arg("-o")
            .arg(dir.join("dwarf-support.o"))
            .arg(flag)
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false)
    })
}

/// cc-rs adds `-gdwarf-2` on every Apple target with debug info enabled, so
/// it lands on effectively every native-dep TU of a macOS Rust debug build
/// (#838; aws-lc-sys was the sampled root). Like `-gdwarf-4` (#117) it is
/// `CapturedByProbe`: the resolved cc1 line carries `-dwarf-version=N`, so
/// DWARF 2, DWARF 4 and the no-flag baseline must key apart while identical
/// invocations hit.
#[test]
fn test_cc_gdwarf2_caches_and_keys_dwarf_version_issue_838() {
    let probe_dir = TempDir::new().unwrap();
    if !cc_accepts_gdwarf_versions(probe_dir.path()) {
        eprintln!(
            "skipping: `cc` does not accept -gdwarf-2/-gdwarf-4 \
             (cl-like driver, or no cc on PATH)"
        );
        return;
    }

    build_kache();
    // Accepting the driver flags is not enough: a host whose `cc -###`
    // output cannot be resolved should fail closed in production and should
    // not turn this portability test red.
    if !kache_caches_probe_keyed_flags(probe_dir.path()) {
        eprintln!("skipping: probe-keyed flags are not cacheable on this host");
        return;
    }
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let work = TempDir::new().unwrap();
    std::fs::write(work.path().join("tu.c"), "int tu(void) { return 7; }\n").unwrap();
    let object = work.path().join("tu.o");

    let compile = |extra: &[&str]| {
        let _ = std::fs::remove_file(&object);
        let mut args = vec!["cc", "-c", "tu.c", "-o", "tu.o", "-O0"];
        args.extend_from_slice(extra);
        run_kache_cc(work.path(), cache_dir.path(), &args);
        assert!(object.exists(), "compile must produce tu.o: {args:?}");
    };

    // Cold: compiles and stores. A passthrough would record neither, so the
    // miss count is what proves `-gdwarf-2` classified at all — attach the
    // raw event log so a failure names the refusal reason.
    compile(&["-gdwarf-2"]);
    let report = kache_report(cache_dir.path());
    assert_eq!(
        report["summary"]["misses"].as_u64(),
        Some(1),
        "cold -gdwarf-2 compile must be cached, not passed through.\nevents.jsonl:\n{}",
        std::fs::read_to_string(cache_dir.path().join("events.jsonl"))
            .unwrap_or_else(|e| format!("(unreadable: {e})"))
    );
    assert_cc_report_counts(&report, 1, 0);

    // Identical invocation: hit.
    compile(&["-gdwarf-2"]);
    let report = kache_report(cache_dir.path());
    assert_cc_report_counts(&report, 1, 1);

    // `-gdwarf-4` and the no-flag baseline resolve to different cc1 token
    // streams (`-dwarf-version=4` vs none), so neither may reuse the
    // DWARF-2 entry. Asserted as "local_hits did not grow": a distinct key
    // whose object comes out byte-identical is recorded as a `dup`, not a
    // miss — a false HIT is the only wrong answer.
    for extra in [&["-gdwarf-4"][..], &[][..]] {
        compile(extra);
    }
    let report = kache_report(cache_dir.path());
    let summary = &report["summary"];
    assert_eq!(
        summary["local_hits"].as_u64(),
        Some(1),
        "-gdwarf-4 / no-flag must not reuse the -gdwarf-2 entry: {report:?}"
    );
    assert_eq!(
        summary["misses"].as_u64().unwrap_or(0) + summary["dups"].as_u64().unwrap_or(0),
        3,
        "-gdwarf-4 and no-flag should have compiled under their own keys: {report:?}"
    );

    // Four compiles represent exactly three semantic modes: the repeated
    // DWARF-2 invocation shares its key, while DWARF 4 and the no-flag
    // baseline each have their own. This proves separation directly rather
    // than inferring it only from aggregate hit/miss counters.
    let events = report["all_events"]
        .as_seq()
        .expect("report should include all_events");
    assert_eq!(events.len(), 4, "expected one event per compile: {report:?}");
    let keys: rustc_hash::FxHashSet<&str> = events
        .iter()
        .map(|event| {
            let key = event["cache_key"].as_str().unwrap_or_default();
            assert!(
                !key.is_empty(),
                "every DWARF test event should carry a cache key: {event:?}"
            );
            key
        })
        .collect();
    assert_eq!(
        keys.len(),
        3,
        "DWARF 2, DWARF 4, and no-flag must map to three cache keys: {report:?}"
    );
}

/// True if `cc` on PATH accepts `-gfull`, checked by actually compiling
/// with it. GCC and cl-like drivers reject the Apple spelling and have
/// nothing to say about #857.
fn cc_accepts_gfull(dir: &Path) -> bool {
    let source = dir.join("gfull-support.c");
    if std::fs::write(&source, "int gfull_support(void) { return 0; }\n").is_err() {
        return false;
    }
    std::process::Command::new("cc")
        .args(["-c", "-O0"])
        .arg(&source)
        .arg("-o")
        .arg(dir.join("gfull-support.o"))
        .arg("-gfull")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// ring adds `-gfull` on Apple ABI targets so Darwin dead stripping can
/// see used symbols (#857). The flag is `CapturedByProbe`: Apple clang
/// `-###` resolves it to `-debug-info-kind=standalone -dwarf-version=5`,
/// so the no-debug baseline must key apart while an identical second
/// compile hits. Where `-g` resolves to the same cc1 tokens it may share
/// the key; this test only requires the no-debug invocation to stay
/// distinct.
#[test]
fn test_cc_gfull_caches_and_keys_apart_from_no_debug_issue_857() {
    let probe_dir = TempDir::new().unwrap();
    if !cc_accepts_gfull(probe_dir.path()) {
        eprintln!(
            "skipping: `cc` does not accept -gfull \
             (non-Apple driver, or no cc on PATH)"
        );
        return;
    }

    build_kache();
    if !kache_caches_probe_keyed_flags(probe_dir.path()) {
        eprintln!("skipping: probe-keyed flags are not cacheable on this host");
        return;
    }
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let work = TempDir::new().unwrap();
    std::fs::write(work.path().join("tu.c"), "int tu(void) { return 7; }\n").unwrap();
    let object = work.path().join("tu.o");

    let compile = |extra: &[&str]| {
        let _ = std::fs::remove_file(&object);
        let mut args = vec!["cc", "-c", "tu.c", "-o", "tu.o", "-O0"];
        args.extend_from_slice(extra);
        run_kache_cc(work.path(), cache_dir.path(), &args);
        assert!(object.exists(), "compile must produce tu.o: {args:?}");
    };

    compile(&["-gfull"]);
    let report = kache_report(cache_dir.path());
    assert_eq!(
        report["summary"]["misses"].as_u64(),
        Some(1),
        "cold -gfull compile must be cached, not passed through.\nevents.jsonl:\n{}",
        std::fs::read_to_string(cache_dir.path().join("events.jsonl"))
            .unwrap_or_else(|e| format!("(unreadable: {e})"))
    );
    assert_cc_report_counts(&report, 1, 0);

    compile(&["-gfull"]);
    let report = kache_report(cache_dir.path());
    assert_cc_report_counts(&report, 1, 1);

    compile(&[]);
    let report = kache_report(cache_dir.path());
    let summary = &report["summary"];
    assert_eq!(
        summary["local_hits"].as_u64(),
        Some(1),
        "no-debug must not reuse the -gfull entry: {report:?}"
    );
    assert_eq!(
        summary["misses"].as_u64().unwrap_or(0) + summary["dups"].as_u64().unwrap_or(0),
        2,
        "no-debug should have compiled under its own key: {report:?}"
    );
}

/// True when the host `cc` accepts Firefox's Clang automatic-variable
/// hardening mode. GCC and older Clang versions may reject it, so they cannot
/// exercise the issue #849 path.
fn cc_accepts_trivial_auto_var_init_pattern(dir: &Path) -> bool {
    let source = dir.join("auto-var-init-probe.c");
    if std::fs::write(
        &source,
        "int auto_var_init_probe(void) { int value; return value; }\n",
    )
    .is_err()
    {
        return false;
    }
    std::process::Command::new("cc")
        .arg("-c")
        .arg(&source)
        .arg("-o")
        .arg(dir.join("auto-var-init-probe.o"))
        .args(["-ftrivial-auto-var-init=pattern", "-O0"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Live end-to-end for #849: the reported Firefox hardening flag must produce
/// a normal cold cache store and warm hit, while the default initialization
/// mode remains a distinct cache key.
#[test]
fn test_cc_trivial_auto_var_init_pattern_caches_issue_849() {
    let probe_dir = TempDir::new().unwrap();
    if !cc_accepts_trivial_auto_var_init_pattern(probe_dir.path()) {
        eprintln!("skipping: `cc` does not accept -ftrivial-auto-var-init=pattern");
        return;
    }
    build_kache();
    if !kache_caches_probe_keyed_flags(probe_dir.path()) {
        eprintln!("skipping: probe-keyed flags are not cacheable on this host");
        return;
    }

    let work = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    std::fs::write(
        work.path().join("tu.c"),
        "int use_auto_var(void) { int value; return value; }\n",
    )
    .unwrap();

    let with_flag = [
        "cc",
        "-c",
        "tu.c",
        "-o",
        "tu.o",
        "-ftrivial-auto-var-init=pattern",
        "-O0",
        "-g0",
    ];
    run_kache_cc(work.path(), cache_dir.path(), &with_flag);
    let report = kache_report(cache_dir.path());
    assert_eq!(
        report["summary"]["misses"].as_u64(),
        Some(1),
        "cold compile with the #849 flag must be cached, not passed through: {report:?}"
    );

    std::fs::remove_file(work.path().join("tu.o")).unwrap();
    run_kache_cc(work.path(), cache_dir.path(), &with_flag);
    let report = kache_report(cache_dir.path());
    assert_cc_report_counts(&report, 1, 1);

    let without_flag = ["cc", "-c", "tu.c", "-o", "tu.o", "-O0", "-g0"];
    std::fs::remove_file(work.path().join("tu.o")).unwrap();
    run_kache_cc(work.path(), cache_dir.path(), &without_flag);
    let report = kache_report(cache_dir.path());
    assert_eq!(
        report["summary"]["local_hits"].as_u64(),
        Some(1),
        "the flag-less compile must not reuse the pattern-initialized entry: {report:?}"
    );
}

/// True when the host `cc` accepts zstd-sys's merge-all-constants knob.
/// gcc and clang both have it; a cl-like driver does not, so a host that
/// rejects the spelling cannot exercise #856.
fn cc_accepts_merge_all_constants(dir: &Path) -> bool {
    let source = dir.join("merge-all-constants-probe.c");
    if std::fs::write(&source, "int merge_probe(void) { return 0; }\n").is_err() {
        return false;
    }
    std::process::Command::new("cc")
        .arg("-c")
        .arg(&source)
        .arg("-o")
        .arg(dir.join("merge-all-constants-probe.o"))
        .args(["-fmerge-all-constants", "-O0", "-g0"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Live end-to-end for #856: zstd-sys's `-fmerge-all-constants` must cache,
/// hit on an identical second compile, and stay keyed apart from the
/// default mode. `-fno-merge-all-constants` is accepted and may share the
/// default key when the resolved tokens are identical.
#[test]
fn test_cc_merge_all_constants_keys_on_probe_issue_856() {
    let probe_dir = TempDir::new().unwrap();
    if !cc_accepts_merge_all_constants(probe_dir.path()) {
        eprintln!("skipping: `cc` does not accept -fmerge-all-constants");
        return;
    }
    build_kache();
    if !kache_caches_probe_keyed_flags(probe_dir.path()) {
        eprintln!("skipping: probe-keyed flags are not cacheable on this host");
        return;
    }

    let work = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    std::fs::write(work.path().join("tu.c"), "int tu(void) { return 7; }\n").unwrap();

    let enabled = [
        "cc",
        "-c",
        "tu.c",
        "-o",
        "tu.o",
        "-fmerge-all-constants",
        "-O0",
        "-g0",
    ];
    run_kache_cc(work.path(), cache_dir.path(), &enabled);
    let report = kache_report(cache_dir.path());
    assert_eq!(
        report["summary"]["misses"].as_u64(),
        Some(1),
        "cold -fmerge-all-constants compile must be cached, not passed \
         through.\n`cc -###` said:\n{}\nevents.jsonl:\n{}",
        cc_probe_stderr_head(work.path(), &enabled[1..]),
        std::fs::read_to_string(cache_dir.path().join("events.jsonl"))
            .unwrap_or_else(|e| format!("(unreadable: {e})"))
    );

    std::fs::remove_file(work.path().join("tu.o")).unwrap();
    run_kache_cc(work.path(), cache_dir.path(), &enabled);
    let report = kache_report(cache_dir.path());
    assert_cc_report_counts(&report, 1, 1);

    // Default mode must not reuse the enabled key. Asserted as "local_hits
    // did not grow": the objects can be byte-identical and record as a
    // `dup`. A false HIT is the only wrong answer.
    let default_mode = ["cc", "-c", "tu.c", "-o", "tu.o", "-O0", "-g0"];
    std::fs::remove_file(work.path().join("tu.o")).unwrap();
    run_kache_cc(work.path(), cache_dir.path(), &default_mode);
    let report = kache_report(cache_dir.path());
    assert_eq!(
        report["summary"]["local_hits"].as_u64(),
        Some(1),
        "default merge-constants mode must not hit the \
         -fmerge-all-constants entry: {report:?}"
    );

    // Disabled polarity must classify (not passthrough) and must not reuse
    // the enabled key. It may share the default key when the probe emits no
    // extra token (Apple clang 21).
    let disabled = [
        "cc",
        "-c",
        "tu.c",
        "-o",
        "tu.o",
        "-fno-merge-all-constants",
        "-O0",
        "-g0",
    ];
    std::fs::remove_file(work.path().join("tu.o")).unwrap();
    run_kache_cc(work.path(), cache_dir.path(), &disabled);
    let report = kache_report(cache_dir.path());
    // Sharing the default key, the disabled compile finds that entry
    // committed and records `peer-already-committed`: keyed, not refused.
    let refusals: Vec<_> = report["bypass"]["reasons"]
        .as_seq()
        .expect("report should include bypass reasons")
        .iter()
        .filter(|reason| reason["reason"].as_str() != Some("peer-already-committed"))
        .collect();
    assert!(
        refusals.is_empty(),
        "-fno-merge-all-constants must be keyed, not refused: {report:?}"
    );

    let events = report["traceEvents"]
        .as_seq()
        .expect("report should include traceEvents");
    assert_eq!(events.len(), 4, "expected one event per compile: {report:?}");
    let keys: Vec<&str> = events
        .iter()
        .map(|event| {
            let key = event["args"]["cache_key"].as_str().unwrap_or_default();
            assert!(
                !key.is_empty(),
                "every event should carry a cache key: {event:?}"
            );
            key
        })
        .collect();
    assert_eq!(
        keys[0], keys[1],
        "the repeated enabled compile must reuse its own key: {report:?}"
    );
    assert_ne!(
        keys[0], keys[2],
        "enabled mode must not reuse the default key: {report:?}"
    );
    assert_ne!(
        keys[0], keys[3],
        "enabled mode must not reuse the disabled key: {report:?}"
    );
}

#[test]
fn test_cc_depinfo_sidecar_restores_on_hit_and_new_mf_path() {
    build_kache();

    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    std::fs::create_dir_all(project.path().join("src")).unwrap();
    std::fs::create_dir_all(project.path().join("build")).unwrap();
    std::fs::write(
        project.path().join("src/bar.h"),
        "#define BAR_GREETING \"hello depinfo\"\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join("src/foo.c"),
        "#include \"bar.h\"\nconst char *greeting(void) { return BAR_GREETING; }\n",
    )
    .unwrap();

    let base_args = [
        "cc",
        "-O0",
        "-g0",
        "-MMD",
        "-MP",
        "-Isrc",
        "-c",
        "src/foo.c",
        "-o",
        "build/foo.o",
    ];

    run_kache_cc(project.path(), cache_dir.path(), &base_args);
    let cold_depinfo = std::fs::read_to_string(project.path().join("build/foo.d")).unwrap();
    assert!(project.path().join("build/foo.o").exists());
    assert!(cold_depinfo.contains("build/foo.o"));
    assert!(cold_depinfo.contains("src/foo.c"));
    assert!(cold_depinfo.contains("src/bar.h"));
    assert!(!cold_depinfo.contains("./foo.o"));
    let report = kache_report(cache_dir.path());
    assert_cc_report_counts(&report, 1, 0);
    assert_last_cc_event(&report, "miss", 1);

    std::fs::remove_dir_all(project.path().join("build")).unwrap();
    std::fs::create_dir_all(project.path().join("build")).unwrap();
    run_kache_cc(project.path(), cache_dir.path(), &base_args);
    let warm_depinfo = std::fs::read_to_string(project.path().join("build/foo.d")).unwrap();
    assert!(project.path().join("build/foo.o").exists());
    assert_eq!(warm_depinfo, cold_depinfo);
    let report = kache_report(cache_dir.path());
    assert_cc_report_counts(&report, 1, 1);
    assert_last_cc_event(&report, "local_hit", 0);

    std::fs::remove_dir_all(project.path().join("build")).unwrap();
    std::fs::create_dir_all(project.path().join("build")).unwrap();
    std::fs::create_dir_all(project.path().join("deps")).unwrap();
    let mf_args = [
        "cc",
        "-O0",
        "-g0",
        "-MMD",
        "-MP",
        "-MF",
        "deps/custom.d",
        "-Isrc",
        "-c",
        "src/foo.c",
        "-o",
        "build/foo.o",
    ];
    run_kache_cc(project.path(), cache_dir.path(), &mf_args);
    let mf_depinfo = std::fs::read_to_string(project.path().join("deps/custom.d")).unwrap();
    assert!(project.path().join("build/foo.o").exists());
    assert!(!project.path().join("build/foo.d").exists());
    assert_eq!(mf_depinfo, cold_depinfo);
    let report = kache_report(cache_dir.path());
    assert_cc_report_counts(&report, 1, 2);
    assert_last_cc_event(&report, "local_hit", 0);

    let pp_cache_dir = TempDir::new().unwrap();
    let _pp_cache_dir_daemon = common::DaemonGuard::new(kache_binary(), pp_cache_dir.path());
    let _ = std::fs::remove_dir_all(project.path().join("build"));
    let _ = std::fs::remove_dir_all(project.path().join("deps"));
    std::fs::create_dir_all(project.path().join("build")).unwrap();
    std::fs::create_dir_all(project.path().join("deps")).unwrap();
    let pp_args = [
        "cc",
        "-O0",
        "-g0",
        "-MMD",
        "-MP",
        "-MF",
        "deps/custom.pp",
        "-Isrc",
        "-c",
        "src/foo.c",
        "-o",
        "build/foo.o",
    ];
    run_kache_cc(project.path(), pp_cache_dir.path(), &pp_args);
    let cold_pp_depinfo = std::fs::read_to_string(project.path().join("deps/custom.pp")).unwrap();
    assert!(project.path().join("build/foo.o").exists());
    assert!(cold_pp_depinfo.contains("build/foo.o"));
    assert!(cold_pp_depinfo.contains("src/foo.c"));
    assert!(cold_pp_depinfo.contains("src/bar.h"));
    let report = kache_report(pp_cache_dir.path());
    assert_cc_report_counts(&report, 1, 0);
    assert_last_cc_event(&report, "miss", 1);

    std::fs::remove_dir_all(project.path().join("build")).unwrap();
    std::fs::remove_dir_all(project.path().join("deps")).unwrap();
    std::fs::create_dir_all(project.path().join("build")).unwrap();
    std::fs::create_dir_all(project.path().join("deps")).unwrap();
    run_kache_cc(project.path(), pp_cache_dir.path(), &pp_args);
    let warm_pp_depinfo = std::fs::read_to_string(project.path().join("deps/custom.pp")).unwrap();
    assert!(project.path().join("build/foo.o").exists());
    assert_eq!(warm_pp_depinfo, cold_pp_depinfo);
    let report = kache_report(pp_cache_dir.path());
    assert_cc_report_counts(&report, 1, 1);
    assert_last_cc_event(&report, "local_hit", 0);
}

#[test]
fn test_cc_preprocess_memo_skips_warm_probe_and_invalidates_on_header_change() {
    build_kache();

    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    std::fs::write(project.path().join("value.h"), "#define VALUE 7\n").unwrap();
    std::fs::write(
        project.path().join("foo.c"),
        "#include \"value.h\"\nint value(void) { return VALUE; }\n",
    )
    .unwrap();
    let args = [
        "cc", "-O0", "-g0", "-MMD", "-MF", "foo.d", "-c", "foo.c", "-o", "foo.o",
    ];

    run_kache_cc(project.path(), cache_dir.path(), &args);
    let report = kache_report(cache_dir.path());
    assert_last_cc_event(&report, "miss", 1);
    assert_last_cc_preprocessor_runs(&report, 1);

    std::fs::remove_file(project.path().join("foo.o")).unwrap();
    std::fs::remove_file(project.path().join("foo.d")).unwrap();
    run_kache_cc(project.path(), cache_dir.path(), &args);
    let report = kache_report(cache_dir.path());
    assert_last_cc_event(&report, "local_hit", 0);
    assert_last_cc_preprocessor_runs(&report, 0);

    // Different length guarantees a metadata fingerprint change even on a
    // coarse-timestamp filesystem. The stale memo must run the preprocessor,
    // derive a new object key, and compile rather than restore VALUE=7.
    std::fs::write(project.path().join("value.h"), "#define VALUE 12345\n").unwrap();
    run_kache_cc(project.path(), cache_dir.path(), &args);
    let report = kache_report(cache_dir.path());
    assert_last_cc_event(&report, "miss", 1);
    assert_last_cc_preprocessor_runs(&report, 1);

    std::fs::remove_file(project.path().join("foo.o")).unwrap();
    std::fs::remove_file(project.path().join("foo.d")).unwrap();
    run_kache_cc(project.path(), cache_dir.path(), &args);
    let report = kache_report(cache_dir.path());
    assert_last_cc_event(&report, "local_hit", 0);
    assert_last_cc_preprocessor_runs(&report, 0);
}

#[cfg(unix)]
#[test]
fn test_cc_compound_depinfo_suffix_restores_across_relocated_build_root() {
    build_kache();

    let root = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let clone_a = root.path().join("clone-a");
    let clone_b = root.path().join("clone-b");

    for clone in [&clone_a, &clone_b] {
        std::fs::create_dir_all(clone.join("src")).unwrap();
        std::fs::create_dir_all(clone.join("build")).unwrap();
        std::fs::write(clone.join("src/bar.h"), "#define ANSWER 42\n").unwrap();
        std::fs::write(
            clone.join("src/foo.c"),
            "#include \"bar.h\"\nint answer(void) { return ANSWER; }\n",
        )
        .unwrap();
    }

    // OpenSSL writes dependency data through a temporary compound suffix and
    // then renames it. Absolute paths make the warm compile prove both cache
    // portability and dep-info re-rooting to a recreated build tree.
    let compile_args = |clone: &Path| {
        vec![
            "cc".to_string(),
            "-O0".to_string(),
            "-g0".to_string(),
            "-MMD".to_string(),
            "-MP".to_string(),
            "-MF".to_string(),
            clone.join("build/foo.d.tmp").to_string_lossy().into_owned(),
            "-MT".to_string(),
            "build/foo.o".to_string(),
            format!("-I{}", clone.join("src").display()),
            "-c".to_string(),
            clone.join("src/foo.c").to_string_lossy().into_owned(),
            "-o".to_string(),
            clone.join("build/foo.o").to_string_lossy().into_owned(),
        ]
    };

    let cold_args = compile_args(&clone_a);
    let cold_args_ref: Vec<&str> = cold_args.iter().map(String::as_str).collect();
    run_kache_cc(&clone_a, cache_dir.path(), &cold_args_ref);

    let cold_depinfo = std::fs::read_to_string(clone_a.join("build/foo.d.tmp")).unwrap();
    assert!(clone_a.join("build/foo.o").exists());
    assert!(cold_depinfo.contains("build/foo.o"));
    assert!(cold_depinfo.contains(&clone_a.join("src/foo.c").to_string_lossy().to_string()));
    assert!(cold_depinfo.contains(&clone_a.join("src/bar.h").to_string_lossy().to_string()));
    assert_cc_report_counts(&kache_report(cache_dir.path()), 1, 0);

    let warm_args = compile_args(&clone_b);
    let warm_args_ref: Vec<&str> = warm_args.iter().map(String::as_str).collect();
    run_kache_cc(&clone_b, cache_dir.path(), &warm_args_ref);

    let warm_depinfo = std::fs::read_to_string(clone_b.join("build/foo.d.tmp")).unwrap();
    let expected_warm_depinfo = cold_depinfo.replace(
        &format!("{}/", clone_a.display()),
        &format!("{}/", clone_b.display()),
    );
    assert!(clone_b.join("build/foo.o").exists());
    assert_eq!(
        warm_depinfo, expected_warm_depinfo,
        "restored compound-suffix dep-info must be re-rooted to the warm build"
    );
    assert!(
        !warm_depinfo.contains(&clone_a.to_string_lossy().to_string()),
        "restored dep-info must not retain the cold build root: {warm_depinfo}"
    );

    let report = kache_report(cache_dir.path());
    assert_cc_report_counts(&report, 1, 1);
    assert_last_cc_event(&report, "local_hit", 0);
}

#[cfg(unix)]
#[test]
fn test_cc_legacy_compound_depinfo_entry_self_heals_and_why_miss_explains_it() {
    build_kache();

    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    std::fs::create_dir_all(project.path().join("src")).unwrap();
    std::fs::create_dir_all(project.path().join("build")).unwrap();
    std::fs::write(
        project.path().join("src/foo.c"),
        "int answer(void) { return 42; }\n",
    )
    .unwrap();
    let args = [
        "cc",
        "-O0",
        "-g0",
        "-MMD",
        "-MF",
        "build/foo.d.tmp",
        "-c",
        "src/foo.c",
        "-o",
        "build/foo.o",
    ];

    run_kache_cc(project.path(), cache_dir.path(), &args);
    let report = kache_report(cache_dir.path());
    let key = report["all_events"][0]["cache_key"]
        .as_str()
        .expect("cold event should carry its key");

    // Simulate the metadata written by v0.12/v0.13 before #655: the parsed
    // dep-info role was discarded and only OpenSSL's raw `.d.tmp` name
    // survived. Its blob contents remain valid; the old name must nevertheless
    // be rejected once because old versions skipped dep-info normalization.
    let meta_path = cache_dir.path().join("store").join(key).join("meta.json");
    let mut meta: deser_value::Value =
        deser_json::from_slice(&std::fs::read(&meta_path).unwrap()).unwrap();
    let files = meta["files"].as_seq_mut().unwrap();
    let depinfo = files
        .iter_mut()
        .find(|file| file["name"] == "__kache_cc_depinfo.d")
        .expect("fixed cold entry should use the semantic dep-info name");
    depinfo["name"] = deser_value::Value::from("foo.d.tmp".to_string());
    std::fs::write(&meta_path, deser_json::SerializerConfig::builder().pretty(deser_json::Indent::Spaces(2)).build().to_string(&meta).map(String::into_bytes).unwrap()).unwrap();
    let db = rusqlite::Connection::open(cache_dir.path().join("index.db")).unwrap();
    db.execute(
        "UPDATE entries SET content_hash = NULL, metadata_hash = NULL WHERE cache_key = ?1",
        rusqlite::params![key],
    )
    .unwrap();

    std::fs::remove_dir_all(project.path().join("build")).unwrap();
    std::fs::create_dir_all(project.path().join("build")).unwrap();
    run_kache_cc(project.path(), cache_dir.path(), &args);

    let why = hermetic_command(
        kache_binary(),
        cache_dir.path(),
        Some(&isolated_config_path(cache_dir.path())),
    )
    .args(["why-miss", "foo.c"])
    .output()
    .expect("failed to run why-miss");
    assert!(why.status.success());
    let stdout = String::from_utf8_lossy(&why.stdout);
    assert!(
        stdout.contains("matching key was found but rejected before restore"),
        "why-miss should report the exact-key rejection: {stdout}"
    );
    assert!(
        stdout.contains("matching entry lacks dep-info required by this invocation"),
        "why-miss should name the missing artifact role: {stdout}"
    );
    assert!(
        !stdout.contains("Diagnosis: key mismatch"),
        "why-miss must not mislabel an exact-key rejection: {stdout}"
    );

    // The rejected legacy entry was replaced in the new format, so the next
    // recreation is a normal warm hit rather than another self-eviction.
    std::fs::remove_dir_all(project.path().join("build")).unwrap();
    std::fs::create_dir_all(project.path().join("build")).unwrap();
    run_kache_cc(project.path(), cache_dir.path(), &args);
    assert_cc_report_counts(&kache_report(cache_dir.path()), 2, 1);
}

#[test]
fn test_cc_depinfo_restore_preserves_parent_relative_deps() {
    build_kache();

    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let source_dir = project.path().join("src");
    let object_dir = project.path().join("obj/a/b/c");
    std::fs::create_dir_all(&source_dir).unwrap();
    std::fs::create_dir_all(object_dir.join(".deps")).unwrap();
    std::fs::write(source_dir.join("bar.h"), "#define VALUE 42\n").unwrap();
    std::fs::write(
        source_dir.join("foo.c"),
        "#include \"bar.h\"\nint answer(void) { return VALUE; }\n",
    )
    .unwrap();

    let args = [
        "cc",
        "-O0",
        "-g0",
        "-MMD",
        "-MP",
        "-MF",
        ".deps/foo.o.pp",
        "-I../../../../src",
        "-c",
        "../../../../src/foo.c",
        "-o",
        "foo.o",
    ];

    run_kache_cc_from(&object_dir, cache_dir.path(), &args);
    let cold_depinfo = std::fs::read_to_string(object_dir.join(".deps/foo.o.pp")).unwrap();
    assert!(object_dir.join("foo.o").exists());
    assert!(
        cold_depinfo.contains("../../../../src/foo.c"),
        "cold depfile should preserve compiler parent-relative source path: {cold_depinfo}"
    );
    assert!(
        cold_depinfo.contains("../../../../src/bar.h"),
        "cold depfile should preserve compiler parent-relative header path: {cold_depinfo}"
    );
    assert!(
        !cold_depinfo.contains("__kache_root__/"),
        "restored-facing depfiles must not expose kache sentinels: {cold_depinfo}"
    );

    std::fs::remove_file(object_dir.join("foo.o")).unwrap();
    std::fs::remove_dir_all(object_dir.join(".deps")).unwrap();
    std::fs::create_dir_all(object_dir.join(".deps")).unwrap();

    run_kache_cc_from(&object_dir, cache_dir.path(), &args);
    let warm_depinfo = std::fs::read_to_string(object_dir.join(".deps/foo.o.pp")).unwrap();
    assert!(object_dir.join("foo.o").exists());
    assert_eq!(
        warm_depinfo, cold_depinfo,
        "cache-hit restore must reproduce parent-relative depfiles byte-for-byte"
    );
    assert!(
        !warm_depinfo.contains(&object_dir.to_string_lossy().to_string()),
        "restore must not inject the object dir into parent-relative paths: {warm_depinfo}"
    );

    let report = kache_report(cache_dir.path());
    assert_cc_report_counts(&report, 1, 1);
}

#[test]
fn test_manual_gc_after_releasing_targets() {
    build_kache();

    let test_project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let target_dir = TempDir::new().unwrap();
    let src_dir = test_project.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::write(
        test_project.path().join("Cargo.toml"),
        r#"[package]
name = "hello-world"
version = "0.1.0"
edition = "2021"

[workspace]
"#,
    )
    .unwrap();
    std::fs::write(
        src_dir.join("main.rs"),
        r#"fn main() {
    println!("Hello from kache test project v1!");
}
"#,
    )
    .unwrap();

    let config_content = r#"[cache]
local_only = true
local_max_size = "10GiB"
auto_gc = false
cache_executables = true
"#;
    let config_path = isolated_config_path(cache_dir.path());
    std::fs::write(&config_path, config_content).unwrap();

    let output = hermetic_command("cargo", cache_dir.path(), Some(&config_path))
        .args(["build"])
        .current_dir(&test_project)
        .env("RUSTC_WRAPPER", kache_binary())
        .env("CARGO_TARGET_DIR", target_dir.path())
        .env("CARGO_INCREMENTAL", "0")
        .env("KACHE_LOG", "kache=debug")
        .output()
        .expect("failed to run cargo build");
    assert!(
        output.status.success(),
        "first cargo build failed.\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let db_path = cache_dir.path().join("index.db");
    assert!(db_path.exists(), "index.db should exist");

    let total_store_size = || -> i64 {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "busy_timeout", "5000").unwrap();
        conn.query_row("SELECT COALESCE(SUM(size), 0) FROM entries", [], |row| {
            row.get(0)
        })
        .unwrap()
    };

    let age_entries = || {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "busy_timeout", "5000").unwrap();
        conn.execute(
            "UPDATE entries SET last_accessed = datetime('now', '-300 seconds'), created_at = datetime('now', '-300 seconds')",
            [],
        )
        .unwrap();
    };

    let size_before = total_store_size();

    let entry_count_before: i64 = {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "busy_timeout", "5000").unwrap();
        conn.query_row("SELECT COUNT(*) FROM entries", [], |row| row.get(0))
            .unwrap()
    };
    assert_eq!(
        entry_count_before, 1,
        "first build should populate exactly one cache entry"
    );

    assert!(size_before > 0, "store should be populated");

    age_entries();

    let gc_budget = ((size_before as u64) * 3 / 2).max(size_before as u64 + 1);
    let config_content = format!(
        r#"[cache]
local_only = true
local_max_size = "{gc_budget}B"
auto_gc = true
cache_executables = true
"#
    );
    std::fs::write(&config_path, config_content).unwrap();

    common::stop_daemon(
        hermetic_command(kache_binary(), cache_dir.path(), Some(&config_path))
            .args(["daemon", "stop"]),
        cache_dir.path(),
    );
    common::wait_for_daemon_exit(cache_dir.path(), std::time::Duration::ZERO).unwrap();
    let _ = std::fs::remove_file(cache_dir.path().join("auto-gc-check.stamp"));
    let _ = std::fs::remove_dir_all(target_dir.path());
    let _ = std::fs::create_dir_all(target_dir.path());

    std::fs::write(
        src_dir.join("main.rs"),
        r#"fn main() {
    println!("Hello from kache test project v2!");
}
"#,
    )
    .unwrap();

    let output = hermetic_command("cargo", cache_dir.path(), Some(&config_path))
        .args(["build"])
        .current_dir(test_project.path())
        .env("RUSTC_WRAPPER", kache_binary())
        .env("CARGO_TARGET_DIR", target_dir.path())
        .env("CARGO_INCREMENTAL", "0")
        .env("KACHE_LOG", "kache=debug")
        .output()
        .expect("failed to run cargo build");
    assert!(
        output.status.success(),
        "second cargo build failed.\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("auto-gc: spawned background `kache gc`")
            || stderr.contains("auto-gc: handed the sweep to the daemon"),
        "second build should trigger background auto-GC.\nstderr: {stderr}"
    );

    let _ = std::fs::remove_dir_all(target_dir.path());
    let gc_out = hermetic_command(kache_binary(), cache_dir.path(), Some(&config_path))
        .args(["gc"])
        .current_dir(test_project.path())
        .env("RUSTC_WRAPPER", kache_binary())
        .env("KACHE_LOG", "kache=debug")
        .output()
        .expect("kache gc failed to run");
    assert!(
        gc_out.status.success(),
        "kache gc failed.\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&gc_out.stdout),
        String::from_utf8_lossy(&gc_out.stderr)
    );

    let mut size_after = total_store_size();
    let start = std::time::Instant::now();
    while start.elapsed() < std::time::Duration::from_secs(10) {
        size_after = total_store_size();
        if size_after <= gc_budget as i64 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    assert!(
        size_after <= gc_budget as i64,
        "manual GC failed to evict store below budget {gc_budget}, current size: {size_after}"
    );
}

#[test]
fn test_auto_gc_bounds_store_size() {
    build_kache();

    let test_project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let target_dir = TempDir::new().unwrap();
    let src_dir = test_project.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::write(
        test_project.path().join("Cargo.toml"),
        r#"[package]
name = "hello-world"
version = "0.1.0"
edition = "2021"

[workspace]
"#,
    )
    .unwrap();
    std::fs::write(
        src_dir.join("main.rs"),
        r#"fn main() {
    println!("Hello from kache test project v1!");
}
"#,
    )
    .unwrap();

    let config_content = r#"[cache]
local_only = true
local_max_size = "10GiB"
auto_gc = false
cache_executables = true
"#;
    let config_path = isolated_config_path(cache_dir.path());
    std::fs::write(&config_path, config_content).unwrap();

    let output = hermetic_command("cargo", cache_dir.path(), Some(&config_path))
        .args(["build"])
        .current_dir(&test_project)
        .env("RUSTC_WRAPPER", kache_binary())
        .env("CARGO_TARGET_DIR", target_dir.path())
        .env("CARGO_INCREMENTAL", "0")
        .output()
        .expect("failed to run cargo build");
    assert!(
        output.status.success(),
        "first cargo build failed.\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let db_path = cache_dir.path().join("index.db");
    assert!(db_path.exists(), "index.db should exist");

    let total_store_size = || -> i64 {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "busy_timeout", "5000").unwrap();
        conn.query_row("SELECT COALESCE(SUM(size), 0) FROM entries", [], |row| {
            row.get(0)
        })
        .unwrap()
    };

    let age_entries = || {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "busy_timeout", "5000").unwrap();
        conn.execute(
            "UPDATE entries SET last_accessed = datetime('now', '-300 seconds'), created_at = datetime('now', '-300 seconds')",
            [],
        )
        .unwrap();
    };

    let size_before = total_store_size();
    let entry_count_before: i64 = {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "busy_timeout", "5000").unwrap();
        conn.query_row("SELECT COUNT(*) FROM entries", [], |row| row.get(0))
            .unwrap()
    };
    assert_eq!(
        entry_count_before, 1,
        "first build should populate exactly one cache entry"
    );
    assert!(size_before > 0, "store should be populated");

    age_entries();

    let gc_budget = size_before as u64 + 10_000;
    let config_content = format!(
        r#"[cache]
local_only = true
local_max_size = "{gc_budget}B"
auto_gc = true
cache_executables = true
"#
    );
    std::fs::write(&config_path, config_content).unwrap();

    common::stop_daemon(
        hermetic_command(kache_binary(), cache_dir.path(), Some(&config_path))
            .args(["daemon", "stop"]),
        cache_dir.path(),
    );
    common::wait_for_daemon_exit(cache_dir.path(), std::time::Duration::ZERO).unwrap();
    let _ = std::fs::remove_file(cache_dir.path().join("auto-gc-check.stamp"));
    let _ = std::fs::remove_file(cache_dir.path().join("auto-gc-backoff.json"));
    let _ = std::fs::remove_dir_all(target_dir.path());
    let _ = std::fs::create_dir_all(target_dir.path());

    std::fs::write(
        src_dir.join("main.rs"),
        r#"fn main() {
    println!("Hello from kache test project v2!");
}
"#,
    )
    .unwrap();

    let output = hermetic_command("cargo", cache_dir.path(), Some(&config_path))
        .args(["build"])
        .current_dir(test_project.path())
        .env("RUSTC_WRAPPER", kache_binary())
        .env("CARGO_TARGET_DIR", target_dir.path())
        .env("CARGO_INCREMENTAL", "0")
        .env("KACHE_AUTO_GC_RETRY_DELAY_SECS", "0")
        .env("KACHE_LOG", "kache=debug")
        .output()
        .expect("failed to run cargo build");
    assert!(
        output.status.success(),
        "second cargo build failed.\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("auto-gc: spawned background `kache gc`")
            || stderr.contains("auto-gc: handed the sweep to the daemon"),
        "second build should trigger background auto-GC.\nstderr: {stderr}"
    );

    let mut size_after = total_store_size();
    let start = std::time::Instant::now();
    while start.elapsed() < std::time::Duration::from_secs(10) {
        size_after = total_store_size();
        if size_after <= gc_budget as i64 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    assert!(
        size_after <= gc_budget as i64,
        "auto-GC failed to evict store below budget {gc_budget}, current size: {size_after}"
    );
    assert!(size_after < size_before * 2);
}

/// Issue #505: unrecognized RUSTC_WORKSPACE_WRAPPER tools must pass through
/// uncached — the wrapper must execute on every build, not just the first.
/// If someone routes unknown wrappers back through the cache, the second
/// invocation would be a cache hit and the wrapper would NOT execute,
/// failing the marker-count assertion.
#[cfg(unix)]
#[test]
fn workspace_wrapper_passthrough_executes_every_time() {
    build_kache();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let marker = cache_dir.path().join("wrapper-runs.log");

    // Fake workspace wrapper: records each execution, then forwards to rustc.
    let wrapper = cache_dir.path().join("fake-driver");
    kache_fs::testutil::write_executable(
        &wrapper,
        format!("#!/bin/sh\necho ran >> {}\nexec \"$@\"\n", marker.display()),
    );

    let src = cache_dir.path().join("lib.rs");
    std::fs::write(&src, "pub fn foo() -> u32 { 42 }\n").unwrap();
    let out = cache_dir.path().join("out.rlib");

    let run = || {
        hermetic_command(
            kache_binary(),
            cache_dir.path(),
            Some(&isolated_config_path(cache_dir.path())),
        )
        .arg(&wrapper)
        .arg("rustc")
        .args([
            "--edition",
            "2024",
            "--crate-type",
            "lib",
            "--crate-name",
            "fakedriver",
            "-o",
            out.to_str().unwrap(),
            src.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run kache")
    };

    let out1 = run();
    assert!(
        out1.status.success(),
        "first build failed\nstderr: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let count1 = std::fs::read_to_string(&marker).unwrap().lines().count();
    assert_eq!(count1, 1);

    let out2 = run();
    assert!(
        out2.status.success(),
        "second build failed\nstderr: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
    let count2 = std::fs::read_to_string(&marker).unwrap().lines().count();
    assert_eq!(
        count2, 2,
        "wrapper must execute on every build (uncached passthrough)"
    );
}

fn link_and_run_value(project: &Path) -> String {
    let link = Command::new("cc")
        .args(["foo.o", "-o", "app"])
        .current_dir(project)
        .output()
        .expect("failed to run cc");
    assert!(
        link.status.success(),
        "link failed: {}",
        String::from_utf8_lossy(&link.stderr)
    );
    let run = Command::new(project.join("app")).output().expect("failed to run app");
    assert!(run.status.success());
    String::from_utf8(run.stdout).unwrap()
}

/// A header that appears in an earlier include directory, a reordered
/// search path, and a same-length header edit that keeps its mtime each
/// change what the compiler reads. The object a hit restores must behave
/// like a fresh compile of the current tree in every case.
#[test]
fn test_cc_hit_follows_include_shadowing_search_order_and_same_length_edits() {
    build_kache();

    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let root = project.path();
    std::fs::create_dir_all(root.join("a")).unwrap();
    std::fs::create_dir_all(root.join("b")).unwrap();
    std::fs::write(root.join("b/value.h"), "#define VALUE 7\n").unwrap();
    std::fs::write(
        root.join("foo.c"),
        "#include <stdio.h>\n#include \"value.h\"\nint main(void) { printf(\"%d\\n\", VALUE); return 0; }\n",
    )
    .unwrap();
    let a_first = ["cc", "-O0", "-g0", "-Ia", "-Ib", "-c", "foo.c", "-o", "foo.o"];
    let b_first = ["cc", "-O0", "-g0", "-Ib", "-Ia", "-c", "foo.c", "-o", "foo.o"];
    let rebuild = |args: &[&str]| {
        let _ = std::fs::remove_file(root.join("foo.o"));
        run_kache_cc(root, cache_dir.path(), args);
        link_and_run_value(root)
    };

    assert_eq!(rebuild(&a_first), "7\n");
    assert_eq!(rebuild(&a_first), "7\n");
    assert_last_cc_event(&kache_report(cache_dir.path()), "local_hit", 0);

    std::fs::write(root.join("a/value.h"), "#define VALUE 9\n").unwrap();
    assert_eq!(rebuild(&a_first), "9\n");
    assert_last_cc_event(&kache_report(cache_dir.path()), "miss", 1);

    assert_eq!(rebuild(&b_first), "7\n");

    let header = root.join("b/value.h");
    let modified = std::fs::metadata(&header).unwrap().modified().unwrap();
    std::fs::write(&header, "#define VALUE 8\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&header)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert_eq!(rebuild(&b_first), "8\n");
    assert_last_cc_event(&kache_report(cache_dir.path()), "miss", 1);

    std::fs::remove_file(root.join("a/value.h")).unwrap();
    assert_eq!(rebuild(&a_first), "8\n");
}

/// The build directory and the directories above it share one spelling in the
/// object, so `value.h` in one of them and `value.h` in another are one name
/// there. A build must still see which of the two changed, was read, or was
/// asked for.
#[test]
fn test_cc_hit_tells_apart_directories_that_share_a_mapped_name() {
    build_kache();
    // The source and where it is, the two builds' directory and flags, and
    // what the two headers define before each build. `{root}` is the tree.
    type Case = (
        &'static str,
        &'static str,
        [(&'static str, &'static [&'static str], [u8; 2]); 2],
    );
    let one = "#include <value.h>\nint f(void) { return VALUE; }\n";
    let both = "#include \"inc/value.h\"\nint a = VALUE;\n#undef VALUE\n#include <value.h>\nint b = VALUE;\n";
    let sub = "#include \"../value.h\"\nint a = VALUE;\n#undef VALUE\n#include \"value.h\"\nint b = VALUE;\n";
    let tree: &[&str] = &["-I{root}/build/gen", "-I{root}/inc"];
    let built: &[&str] = &["-I{root}/build/gen", "-I{root}/build/inc"];
    let recursive: &[&str] = &["-I.", "-I.."];
    let cases: [Case; 8] = [
        ("the build directory's header changed", one, [("build", built, [1, 1]), ("build", built, [1, 2])]),
        ("the tree's header changed", one, [("build", tree, [1, 1]), ("build", tree, [2, 1])]),
        ("both read, the tree's changed", both, [("build", built, [1, 5]), ("build", built, [2, 5])]),
        ("both read, the build directory's changed", both, [("build", built, [1, 5]), ("build", built, [1, 6])]),
        ("both read, contents exchanged", both, [("build", built, [1, 5]), ("build", built, [5, 1])]),
        ("the other directory asked for", one, [("build", tree, [1, 2]), ("build", built, [1, 2])]),
        ("make in a subdirectory, its header changed", one, [("inc", recursive, [1, 1]), ("inc", recursive, [2, 1])]),
        ("make in a subdirectory, both read", sub, [("inc", recursive, [1, 5]), ("inc", recursive, [1, 6])]),
    ];
    let mut stale = Vec::new();
    for compiler in ["gcc", "clang"] {
        if common::skip_unless(common::tool_runs(compiler), compiler) {
            continue;
        }
        let project = TempDir::new().unwrap();
        let cache_dir = TempDir::new().unwrap();
        let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
        for (index, (name, source, builds)) in cases.iter().enumerate() {
            let root = std::fs::canonicalize(project.path()).unwrap().join(index.to_string());
            std::fs::create_dir_all(root.join("build/inc")).unwrap();
            std::fs::create_dir(root.join("inc")).unwrap();
            // A recursive make's second header is the one in the tree's root.
            let recursive = builds[0].0 == "inc";
            let second = if recursive { "value.h" } else { "build/inc/value.h" };
            let unit = if recursive { "inc/unit.c" } else { "unit.c" };
            std::fs::write(root.join(unit), format!("{source}int unit_{index};\n")).unwrap();
            for (step, (directory, flags, values)) in builds.iter().enumerate() {
                for (header, value) in ["inc/value.h", second].into_iter().zip(values) {
                    std::fs::write(root.join(header), format!("#define VALUE {value}\n")).unwrap();
                }
                let root = root.to_str().unwrap();
                let unit = format!("{root}/{unit}");
                let flags: Vec<String> =
                    flags.iter().map(|flag| flag.replace("{root}", root)).collect();
                let mut args = vec![compiler, "-O0", "-g0"];
                args.extend(flags.iter().map(String::as_str));
                args.extend(["-c", &unit, "-o", "unit.o"]);
                let directory = Path::new(root).join(directory);
                let mut results = Vec::new();
                for _ in 0..2 {
                    run_kache_cc(&directory, cache_dir.path(), &args);
                    let served = std::fs::read(directory.join("unit.o")).unwrap();
                    let output = std::process::Command::new(compiler)
                        .args(&args[1..])
                        .current_dir(&directory)
                        .output()
                        .unwrap();
                    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
                    if served != std::fs::read(directory.join("unit.o")).unwrap() {
                        stale.push(format!("{compiler}: {name}, build {step}"));
                    }
                    let report = kache_report(cache_dir.path());
                    let last = report["all_events"].as_seq().unwrap().last().unwrap();
                    results.push((
                        last["result"].as_str().unwrap().to_owned(),
                        last["preprocessor_runs"].as_u64().unwrap_or(0),
                    ));
                }
                assert_eq!(results[1], ("local_hit".into(), 0), "{compiler}: {name}, warm {step}");
            }
        }
    }
    assert!(stale.is_empty(), "stale objects: {stale:#?}");
}

/// Two builds of one source that differ in a path the compiler is given, or in
/// a variable it reads, are two objects. They read the same files, so only the
/// key can tell them apart, and it has to after an edit too, when neither
/// build has a record.
#[test]
fn test_cc_hit_follows_every_flag_and_variable() {
    build_kache();
    // The source, and the flags and variables of the two builds. `{root}` is
    // the tree and `{path}` the inherited `PATH`.
    type Side = (&'static [&'static str], &'static [(&'static str, &'static str)]);
    type Case = (&'static str, &'static str, [Side; 2]);
    let text = "#define TEXT(x) #x\n#define SPELL(x) TEXT(x)\nconst char *f(void) { return SPELL(PICK); }\n";
    let read = "#include <value.h>\nint f(void) { return VALUE; }\n";
    let date = "const char *f(void) { return __DATE__; }\n";
    let code = "int f(void) { return 0; }\n";
    let mut cases: Vec<Case> = vec![
        ("-D", text, [(&["-DPICK=/usr"], &[]), (&["-DPICK=/opt/x"], &[])]),
        ("-D and its value", text, [(&["-D", "PICK=/usr"], &[]), (&["-D", "PICK=/opt/x"], &[])]),
        ("-D of the tree and of a directory in it", text, [(&["-DPICK={root}/build"], &[]), (&["-DPICK={root}"], &[])]),
        ("-Wp,-D", text, [(&["-Wp,-DPICK=/usr"], &[]), (&["-Wp,-DPICK=/opt/x"], &[])]),
        ("-Xpreprocessor -D", text, [(&["-Xpreprocessor", "-DPICK=/usr"], &[]), (&["-Xpreprocessor", "-DPICK=/opt/x"], &[])]),
        ("-include order", text, [(&["-include", "{root}/one/pick.h", "-include", "{root}/two/pick.h"], &[]), (&["-include", "{root}/two/pick.h", "-include", "{root}/one/pick.h"], &[])]),
        ("--include= order", text, [(&["--include={root}/one/pick.h", "--include={root}/two/pick.h"], &[]), (&["--include={root}/two/pick.h", "--include={root}/one/pick.h"], &[])]),
        ("-imacros order", text, [(&["-imacros", "{root}/one/pick.h", "-imacros", "{root}/two/pick.h"], &[]), (&["-imacros", "{root}/two/pick.h", "-imacros", "{root}/one/pick.h"], &[])]),
        ("-I order", read, [(&["-I{root}/one", "-I{root}/two"], &[]), (&["-I{root}/two", "-I{root}/one"], &[])]),
        ("-isystem order", read, [(&["-isystem", "{root}/one", "-isystem", "{root}/two"], &[]), (&["-isystem", "{root}/two", "-isystem", "{root}/one"], &[])]),
        ("CPATH order", read, [(&[], &[("CPATH", "{root}/one:{root}/two")]), (&[], &[("CPATH", "{root}/two:{root}/one")])]),
        ("C_INCLUDE_PATH order", read, [(&[], &[("C_INCLUDE_PATH", "{root}/one:{root}/two")]), (&[], &[("C_INCLUDE_PATH", "{root}/two:{root}/one")])]),
        ("SOURCE_DATE_EPOCH", date, [(&[], &[("SOURCE_DATE_EPOCH", "1000000000")]), (&[], &[("SOURCE_DATE_EPOCH", "1500000000")])]),
    ];
    if cfg!(target_os = "linux") {
        cases.push(("the assembler in PATH", code, [(&[], &[("PATH", "{root}/one:{path}")]), (&[], &[("PATH", "{root}/two:{path}")])]));
        cases.push(("the assembler in COMPILER_PATH", code, [(&[], &[("COMPILER_PATH", "{root}/one")]), (&[], &[("COMPILER_PATH", "{root}/two")])]));
    }
    let inherited = std::env::var("PATH").unwrap();
    let mut stale = Vec::new();
    for compiler in ["gcc", "clang"] {
        if common::skip_unless(common::tool_runs(compiler), compiler) {
            continue;
        }
        let project = TempDir::new().unwrap();
        let cache_dir = TempDir::new().unwrap();
        let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
        for (index, (name, source, sides)) in cases.iter().enumerate() {
            let root = std::fs::canonicalize(project.path()).unwrap().join(index.to_string());
            let build = root.join("build");
            std::fs::create_dir_all(&build).unwrap();
            for (value, directory) in ["one", "two"].into_iter().enumerate() {
                let directory = root.join(directory);
                std::fs::create_dir(&directory).unwrap();
                std::fs::write(directory.join("pick.h"), format!("#undef PICK\n#define PICK {value}\n")).unwrap();
                // Whichever order they are searched in, both are read.
                std::fs::write(
                    directory.join("value.h"),
                    format!("#ifndef VALUE\n#define VALUE {value}\n#endif\n#if __has_include_next(<value.h>)\n#include_next <value.h>\n#endif\n"),
                )
                .unwrap();
                #[cfg(unix)]
                kache_fs::testutil::write_executable(
                    &directory.join("as"),
                    &format!("#!/bin/sh\nPATH='{inherited}' exec as --defsym made_by={value} \"$@\"\n"),
                );
            }
            let root = root.to_str().unwrap();
            std::fs::write(format!("{root}/unit.c"), format!("#include \"edited.h\"\n{source}int unit_{index} = EDITED;\n")).unwrap();
            let fill = |text: &str| text.replace("{root}", root).replace("{path}", &inherited);
            for edit in 0..2 {
                std::fs::write(format!("{root}/edited.h"), format!("#define EDITED {edit}\n")).unwrap();
                for (side, (flags, variables)) in sides.iter().enumerate() {
                    let flags: Vec<String> = flags.iter().map(|flag| fill(flag)).collect();
                    let variables: Vec<(&str, String)> =
                        variables.iter().map(|(name, value)| (*name, fill(value))).collect();
                    let variables: Vec<(&str, &Path)> =
                        variables.iter().map(|(name, value)| (*name, Path::new(value))).collect();
                    let unit = format!("{root}/unit.c");
                    let mut args = vec![compiler, "-O0", "-g0"];
                    args.extend(flags.iter().map(String::as_str));
                    args.extend(["-c", &unit, "-o", "unit.o"]);
                    let mut last = (String::new(), 0);
                    for _ in 0..2 {
                        run_kache_cc_with_env(&build, cache_dir.path(), &args, &variables);
                        let served = std::fs::read(build.join("unit.o")).unwrap();
                        let output = std::process::Command::new(compiler)
                            .args(&args[1..])
                            .current_dir(&build)
                            .envs(variables.iter().copied())
                            .output()
                            .unwrap();
                        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
                        if served != std::fs::read(build.join("unit.o")).unwrap() {
                            stale.push(format!("{compiler}: {name}, edit {edit}, build {side}"));
                        }
                        let report = kache_report(cache_dir.path());
                        let event = report["all_events"].as_seq().unwrap().last().unwrap();
                        last = (
                            event["result"].as_str().unwrap().to_owned(),
                            event["preprocessor_runs"].as_u64().unwrap_or(0),
                        );
                    }
                    assert_eq!(last, ("local_hit".into(), 0), "{compiler}: {name}, edit {edit}, build {side}");
                }
            }
        }
    }
    assert!(stale.is_empty(), "stale objects: {stale:#?}");
}

/// A header that appears while a unit compiles for the first time was not
/// read. The object is stored without it, so the next build must compile.
#[cfg(unix)]
#[test]
fn test_cc_header_that_appears_during_the_first_compile_is_read_by_the_next() {
    build_kache();
    // What the unit includes, the flags, and what happens when the compile has
    // read what it needs. `later` holds the header that hides the one read.
    let cases: [(&str, &str, &[&str], &str); 11] = [
        ("a header", "<v.h>", &["-Ifirst", "-Iread"], "mkdir -p first; mv later/v.h first/"),
        ("a directory in the name", "<deep/v.h>", &["-Ifirst", "-Iread"], "mv later/deep first/"),
        ("a link in the name", "<deep/v.h>", &["-Ilinked", "-Iread"], "ln -sfn ../later/deep linked/deep"),
        ("a copy with its times", "<v.h>", &["-Ifirst", "-Iread"], "cp -p later/v.h first/"),
        ("a hard link", "<v.h>", &["-Ifirst", "-Iread"], "ln later/v.h first/v.h"),
        ("the directory searched", "<v.h>", &["-Iabsent", "-Iread"], "mv later absent"),
        ("the one above it", "<v.h>", &["-Iabsent/first", "-Iread"], "mkdir up; mv later up/first; mv up absent"),
        ("a linked directory", "<v.h>", &["-Ilink", "-Iread"], "ln -sfn later link"),
        ("a link above it", "<v.h>", &["-Ilink/deep", "-Iread"], "ln -sfn later link"),
        ("a header beside the source", "\"v.h\"", &["-Iread"], "mv later/v.h ."),
        ("a header for -isystem", "<v.h>", &["-isystem", "first", "-isystem", "read"], "mv later/v.h first/"),
    ];
    let mut wrong = Vec::new();
    for compiler in ["gcc", "clang"] {
        if common::skip_unless(common::tool_runs(compiler), compiler) {
            continue;
        }
        let project = TempDir::new().unwrap();
        let cache_dir = TempDir::new().unwrap();
        let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
        // The headers are older than the build, so only the change is new.
        for (index, (name, include, flags, change)) in cases.iter().enumerate() {
            let root = std::fs::canonicalize(project.path()).unwrap().join(index.to_string());
            for (directory, value) in [("later", 2), ("later/deep", 2), ("read", 1), ("read/deep", 1)] {
                std::fs::create_dir_all(root.join(directory)).unwrap();
                std::fs::write(root.join(directory).join("v.h"), format!("#define VALUE {value}\n")).unwrap();
            }
            for directory in ["first", "linked", "empty/deep"] {
                std::fs::create_dir_all(root.join(directory)).unwrap();
            }
            std::os::unix::fs::symlink("../empty", root.join("linked/deep")).unwrap();
            std::os::unix::fs::symlink("empty", root.join("link")).unwrap();
            std::fs::write(root.join("unit.c"), format!("#include {include}\nint unit_{index} = VALUE;\n")).unwrap();
            let driver = root.join(compiler);
            kache_fs::testutil::write_executable(
                &driver,
                &format!(
                    "#!/bin/sh\n{compiler} \"$@\" || exit\ncase \" $* \" in\n  *\" -E \"*|*-###*) ;;\n  *\" unit.c \"*) [ -e done ] || {{ : > done; {change}; }} ;;\nesac\n"
                ),
            );
            let args = [&[driver.to_str().unwrap(), "-O0", "-g0"], *flags, &["-c", "unit.c", "-o", "unit.o"]].concat();
            run_kache_cc(&root, cache_dir.path(), &args);
            let before = std::fs::read(root.join("unit.o")).unwrap();
            assert!(root.join("done").exists(), "{compiler}: {name}");
            for build in 0..2 {
                run_kache_cc(&root, cache_dir.path(), &args);
                let served = std::fs::read(root.join("unit.o")).unwrap();
                let output = std::process::Command::new(compiler).args(&args[1..]).current_dir(&root).output().unwrap();
                assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
                let compiled = std::fs::read(root.join("unit.o")).unwrap();
                assert!(compiled != before, "{compiler}: {name}: the change does not reach the compiler");
                if served != compiled {
                    wrong.push(format!("{compiler}: {name}, build {build}: stale"));
                }
            }
            let report = kache_report(cache_dir.path());
            let last = report["all_events"].as_seq().unwrap().last().unwrap();
            if last["result"].as_str() != Some("local_hit") {
                wrong.push(format!("{compiler}: {name}: {:?}", last["result"].as_str()));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// What a flag needs beyond its text holds wherever the flag comes from.
#[cfg(unix)]
#[test]
fn test_cc_flags_from_files_and_profiles_keep_their_outputs_apart() {
    build_kache();
    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let root = std::fs::canonicalize(project.path()).unwrap();
    let write = |file: &str, text: &str| {
        std::fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
        std::fs::write(root.join(file), text).unwrap();
    };
    write(
        "unit.c",
        "extern void cold(int);\nint unit(int n) {\n  int s = 0;\n  for (int i = 0; i < n; i++) { if (i % 7 == 3) cold(i); else s += i * n; }\n  return s;\n}\n",
    );
    write("text.c", "#define TEXT(x) #x\n#define SPELL(x) TEXT(x)\nconst char *f(void) { return SPELL(P); }\n");
    // Every file the compile leaves, as kache serves them and as the compiler
    // writes them.
    let check = |cwd: &Path, args: &[&str], env: &[(&str, &Path)], outputs: &[&str]| {
        let read = || outputs.iter().map(|file| std::fs::read(cwd.join(file)).ok()).collect::<Vec<_>>();
        let clear = || outputs.iter().for_each(|file| drop(std::fs::remove_file(cwd.join(file))));
        for build in 0..2 {
            clear();
            run_kache_cc_with_env(cwd, cache_dir.path(), args, env);
            let served = read();
            clear();
            let mut plain = std::process::Command::new(args[0]);
            let output = plain.args(&args[1..]).envs(env.iter().copied()).current_dir(cwd).output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            let same = served.iter().zip(read()).map(|(served, plain)| *served == plain).collect::<Vec<_>>();
            assert!(same.iter().all(|same| *same), "{args:?}, build {build}: {outputs:?} {same:?}");
        }
    };
    if !common::skip_unless(common::tool_runs("clang"), "clang") {
        write("c.cfg", "--coverage\n");
        let config = format!("--config={}", root.join("c.cfg").display());
        check(&root, &["clang", &config, "-c", "unit.c", "-o", "x.o"], &[], &["x.o", "x.gcno"]);
        check(&root, &["clang", &config, "-c", "unit.c", "-o", "y.o"], &[], &["y.o", "y.gcno"]);
        let coverage = [("CCC_OVERRIDE_OPTIONS", Path::new("# +--coverage"))];
        check(&root, &["clang", "-c", "unit.c", "-o", "x.o"], &coverage, &["x.o", "x.gcno"]);
        check(&root, &["clang", "-c", "unit.c", "-o", "y.o"], &coverage, &["y.o", "y.gcno"]);
        for directory in ["one", "two"] {
            write(&format!("{directory}/c.cfg"), "-DP=<CFGDIR>/share\n");
            let config = format!("--config={}", root.join(directory).join("c.cfg").display());
            check(&root, &["clang", &config, "-c", "text.c", "-o", "text.o"], &[], &["text.o"]);
        }
    }
    if cfg!(target_os = "linux") && !common::skip_unless(common::tool_runs("gcc"), "gcc") {
        write("main.c", "extern int unit(int);\nvoid cold(int i) { (void)i; }\nint main(void) { return unit(100000) == 1; }\n");
        let profile = format!("-fprofile-generate={}", root.join("profile").display());
        for args in [&["-O2", &profile, "-c", "unit.c", "-o", "x.o"][..], &["-O2", &profile, "main.c", "x.o", "-o", "trained"]] {
            let status = std::process::Command::new("gcc").args(args).current_dir(&root).status().unwrap();
            assert!(status.success(), "gcc {args:?}");
        }
        assert!(std::process::Command::new(root.join("trained")).status().unwrap().success());
        let profile = format!("-fprofile-use={}", root.join("profile").display());
        let args = |object| ["gcc", "-O2", &profile, "-Wno-missing-profile", "-c", "unit.c", "-o", object];
        check(&root, &args("x.o"), &[], &["x.o"]);
        let trained = std::fs::read(root.join("x.o")).unwrap();
        check(&root, &args("y.o"), &[], &["y.o"]);
        assert!(trained != std::fs::read(root.join("y.o")).unwrap(), "GCC found one profile for both");

        std::os::unix::fs::symlink(".", root.join("link")).unwrap();
        for spelled in [root.clone(), root.join("link/..").join(root.file_name().unwrap())] {
            // GCC stamps such an object with the time, so no two are the same.
            let args = ["gcc", "-fprofile-arcs", "-c", "unit.c", "-o", "arcs.o"];
            for _ in 0..2 {
                run_kache_cc_with_env(&root, cache_dir.path(), &args, &[("PWD", &spelled)]);
            }
            let object = std::fs::read(root.join("arcs.o")).unwrap();
            let data = spelled.join("arcs.gcda");
            assert!(memchr::memmem::find(&object, data.as_os_str().as_encoded_bytes()).is_some(), "{data:?}");
        }
    }
}

/// A read header names a file by the way an include finds it. A stored object
/// is served only while that way leads to the same file.
#[cfg(unix)]
#[test]
fn test_cc_hit_follows_every_way_an_include_finds_its_header() {
    use std::os::unix::fs::symlink;
    build_kache();
    struct Case {
        name: &'static str,
        /// Each `=2` is the header that must be read after the change.
        files: &'static [(&'static str, &'static str)],
        links: &'static [(&'static str, &'static str)],
        flags: &'static [&'static str],
        /// Where the compiler runs, and the source from there.
        cwd: &'static str,
        source: &'static str,
        env: &'static [(&'static str, &'static str)],
        change: Change,
        compilers: &'static [&'static str],
        /// It needs a file or a flag that macOS does not have: there the SDK
        /// wins over `--sysroot`, and `/usr/include` is not there.
        linux: bool,
        /// What a warm build costs. Not zero where the search is not known.
        runs: u64,
    }
    enum Change {
        Header(&'static str),
        /// The same once the files before it have settled: a file that two
        /// names spell differently is not stored before (KACH-139).
        LateHeader(&'static str),
        Link(&'static str, &'static str),
        /// A precompiled `VALUE 2` in place of the header.
        Precompiled(&'static str),
        /// All files are of one second at first. Then this one gets another
        /// text, or only another time.
        Twin(&'static str, Option<&'static str>),
        /// This file is a minute newer than the others at first, and then not.
        SameTime(&'static str),
    }
    const BASE: Case = Case {
        name: "",
        files: &[],
        links: &[],
        flags: &[],
        cwd: ".",
        source: "unit.c",
        env: &[],
        change: Change::Header("first/v.h"),
        compilers: &["gcc", "clang"],
        linux: false,
        runs: 0,
    };
    const ONE: &str = "#define VALUE 1\n";
    const PLAIN: (&str, &str) = ("unit.c", "#include <v.h>\n");
    const TWINS: (&str, &str) =
        ("unit.c", "#include \"a/x.h\"\n#include \"b/x.h\"\n#ifndef VALUE\n#define VALUE 1\n#endif\n");
    /// `VALUE 2` when it is read a second time.
    const COUNTS: &str =
        "#pragma once\n#ifdef VALUE\n#undef VALUE\n#define VALUE 2\n#else\n#define VALUE 1\n#endif\n";
    let cases = [
        Case {
            name: "beside the header that includes it",
            files: &[("unit.c", "#include <sub/x.h>\n"), ("a/sub/x.h", "#include \"v.h\"\n"), ("a/v.h", ONE)],
            flags: &["-Ia"],
            change: Change::Header("a/sub/v.h"),
            ..BASE
        },
        Case {
            name: "a system directory spelled through ..",
            files: &[PLAIN, ("read/v.h", ONE), ("build/x", ""), ("first/x", "")],
            flags: &["-isystem", "@/build/../first", "-isystem", "@/build/../read"],
            ..BASE
        },
        Case {
            name: "a linked system directory",
            files: &[PLAIN, ("r/v.h", ONE), ("first/x", "")],
            links: &[("r", "a-long-name")],
            flags: &["-isystem", "@/first", "-isystem", "@/a-long-name"],
            ..BASE
        },
        Case {
            name: "a system header that is a link",
            files: &[PLAIN, ("r1.h", ONE), ("r2.h", "#define VALUE 2\n"), ("sys/x", "")],
            links: &[("../r1.h", "sys/v.h")],
            flags: &["-isystem", "@/sys"],
            change: Change::Link("../r2.h", "sys/v.h"),
            ..BASE
        },
        Case {
            name: "-include from the working directory",
            files: &[("src/unit.c", ""), ("read/v.h", ONE)],
            flags: &["-Iread", "-include", "v.h"],
            source: "src/unit.c",
            change: Change::Header("v.h"),
            ..BASE
        },
        Case {
            name: "--include= from the working directory",
            files: &[("src/unit.c", ""), ("read/v.h", ONE)],
            flags: &["-Iread", "--include=v.h"],
            source: "src/unit.c",
            change: Change::Header("v.h"),
            ..BASE
        },
        Case {
            name: "-imacros from the working directory",
            files: &[("src/unit.c", ""), ("read/v.h", ONE)],
            flags: &["-Iread", "-imacros", "v.h"],
            source: "src/unit.c",
            change: Change::Header("v.h"),
            ..BASE
        },
        Case {
            name: "-I= below the sysroot",
            files: &[PLAIN, ("sysroot/read/v.h", ONE), ("sysroot/first/x", "")],
            flags: &["--sysroot=@/sysroot", "-I=/first", "-I=/read"],
            change: Change::Header("sysroot/first/v.h"),
            linux: true,
            runs: 1,
            ..BASE
        },
        Case {
            name: "a link that led nowhere",
            files: &[PLAIN, ("read/v.h", ONE), ("first/x", "")],
            links: &[("target.h", "first/v.h")],
            flags: &["-Ifirst", "-Iread"],
            change: Change::Header("first/target.h"),
            ..BASE
        },
        Case {
            name: "a directory that becomes a header",
            files: &[PLAIN, ("read/v.h", ONE), ("first/v.h/", "")],
            flags: &["-Ifirst", "-Iread"],
            ..BASE
        },
        Case {
            name: "a precompiled header in CPATH",
            files: &[PLAIN, ("env/v.h", ONE)],
            env: &[("CPATH", "env")],
            change: Change::Precompiled("env/v.h.gch"),
            compilers: &["gcc"],
            ..BASE
        },
        Case {
            name: "a precompiled header in -idirafter",
            files: &[PLAIN, ("env/v.h", ONE)],
            flags: &["-idirafter", "env"],
            change: Change::Precompiled("env/v.h.gch"),
            compilers: &["gcc"],
            ..BASE
        },
        Case {
            name: "a name that starts with the source's directory",
            files: &[("src/unit.c", "#include <src/v.h>\n"), ("src/v.h", ONE), ("first/x", "")],
            flags: &["-I@/first", "-I@"],
            cwd: "src",
            change: Change::Header("first/src/v.h"),
            ..BASE
        },
        Case {
            name: "#include_next past the header that has it",
            files: &[
                PLAIN,
                ("outer/v.h", "#include_next <v.h>\n"),
                ("read/v.h", ONE),
                ("first/x", ""),
            ],
            flags: &["-Iouter", "-Ifirst", "-Iread"],
            ..BASE
        },
        Case {
            name: "a name that a macro gives",
            files: &[("unit.c", "#define HEADER <v.h>\n#include HEADER\n"), ("read/v.h", ONE), ("first/x", "")],
            flags: &["-Ifirst", "-Iread"],
            ..BASE
        },
        Case {
            name: "a name that a flag gives, through a link",
            files: &[("unit.c", "#include HEADER\n"), ("r1.h", ONE), ("r2.h", "#define VALUE 2\n"), ("sys/x", "")],
            links: &[("../r1.h", "sys/v.h")],
            flags: &["-isystem", "@/sys", "-DHEADER=<v.h>"],
            change: Change::Link("../r2.h", "sys/v.h"),
            ..BASE
        },
        Case {
            name: "a name that macros put together",
            files: &[
                ("unit.c", "#define STRING(x) #x\n#define HEADER(x) STRING(x.h)\n#include HEADER(sub/v)\n"),
                ("read/sub/v.h", ONE),
                ("first/sub/x", ""),
            ],
            flags: &["-Ifirst", "-Iread"],
            change: Change::Header("first/sub/v.h"),
            ..BASE
        },
        Case {
            name: "-I of a directory that is a system directory too",
            files: &[PLAIN, ("read/v.h", ONE), ("first/x", "")],
            flags: &["-Iread", "-Ifirst", "-isystem", "read"],
            ..BASE
        },
        Case {
            name: "-I of a link to a system directory",
            files: &[PLAIN, ("read/v.h", ONE), ("first/x", "")],
            links: &[("read", "link")],
            flags: &["-Ilink", "-Ifirst", "-idirafter", "read"],
            ..BASE
        },
        Case {
            name: "-I of a directory built into the compiler",
            files: &[("unit.c", "#include <features.h>\n#ifndef VALUE\n#define VALUE 1\n#endif\n"), ("first/x", "")],
            flags: &["-I/usr/include", "-Ifirst"],
            change: Change::Header("first/features.h"),
            linux: true,
            ..BASE
        },
        Case {
            name: "a second copy of a header with #pragma once",
            files: &[TWINS, ("a/x.h", "#pragma once\n"), ("b/x.h", "#pragma once\n")],
            change: Change::Twin("b/x.h", Some("#pragma once\n#define VALUE 2\n")),
            compilers: &["gcc"],
            ..BASE
        },
        Case {
            name: "a second copy of a header with _Pragma, in a system directory",
            files: &[
                ("unit.c", "#include \"a/x.h\"\n#include <y.h>\n#ifndef VALUE\n#define VALUE 1\n#endif\n"),
                ("a/x.h", "_Pragma(\"once\")\n"),
                ("b/y.h", "_Pragma(\"once\")\n"),
            ],
            flags: &["-isystem", "b"],
            change: Change::Twin("b/y.h", Some("_Pragma(\"once\")\n#define VALUE 2\n")),
            compilers: &["gcc"],
            ..BASE
        },
        Case {
            name: "a second copy that gets another time",
            files: &[TWINS, ("a/x.h", COUNTS), ("b/x.h", COUNTS)],
            change: Change::Twin("a/x.h", None),
            compilers: &["gcc"],
            ..BASE
        },
        Case {
            name: "-I of a link to an -isystem directory",
            files: &[PLAIN, ("read/v.h", ONE), ("other/v.h", "#define VALUE 2\n")],
            links: &[("read", "link")],
            flags: &["-Ilink", "-isystem", "read"],
            change: Change::Link("other", "link"),
            ..BASE
        },
        Case {
            name: "a copy where _Pragma(\"once\") comes from -D",
            files: &[
                TWINS,
                ("a/x.h", "ONCE\n#ifdef VALUE\n#undef VALUE\n#define VALUE 2\n#else\n#define VALUE 1\n#endif\n"),
                ("b/x.h", "ONCE\n#ifdef VALUE\n#undef VALUE\n#define VALUE 2\n#else\n#define VALUE 1\n#endif\n"),
            ],
            flags: &["-DONCE=_Pragma(\"once\")"],
            change: Change::Twin("b/x.h", None),
            compilers: &["gcc"],
            ..BASE
        },
        Case {
            name: "two copies that become one file",
            files: &[TWINS, ("a/x.h", COUNTS), ("b/x.h", COUNTS)],
            change: Change::Link("../a/x.h", "b/x.h"),
            compilers: &["clang"],
            ..BASE
        },
        Case {
            name: "a macro stands for _Pragma(\"once\")",
            files: &[
                ("unit.c", "#include \"p.h\"\n#include \"a/x.h\"\n#include \"b/x.h\"\n"),
                ("p.h", "#define ONCE _Pragma(\"once\")\n"),
                ("a/x.h", "ONCE\n#ifdef VALUE\n#undef VALUE\n#define VALUE 2\n#else\n#define VALUE 1\n#endif\n"),
                ("b/x.h", "ONCE\n#ifdef VALUE\n#undef VALUE\n#define VALUE 2\n#else\n#define VALUE 1\n#endif\n"),
            ],
            change: Change::Twin("b/x.h", None),
            compilers: &["gcc"],
            ..BASE
        },
        Case {
            name: "a macro makes a _Pragma of its argument",
            files: &[
                ("unit.c", "#include \"p.h\"\n#include \"a/x.h\"\n#include \"b/x.h\"\n"),
                ("p.h", "#define DO(x) _Pragma(#x)\n"),
                ("a/x.h", "DO(once)\n#ifdef VALUE\n#undef VALUE\n#define VALUE 2\n#else\n#define VALUE 1\n#endif\n"),
                ("b/x.h", "DO(once)\n#ifdef VALUE\n#undef VALUE\n#define VALUE 2\n#else\n#define VALUE 1\n#endif\n"),
            ],
            change: Change::Twin("b/x.h", None),
            compilers: &["gcc"],
            ..BASE
        },
        Case {
            name: "two copies that get the same time",
            files: &[TWINS, ("a/x.h", COUNTS), ("b/x.h", COUNTS)],
            change: Change::SameTime("b/x.h"),
            compilers: &["gcc"],
            ..BASE
        },
        Case {
            name: "a copy of a #pragma once header where only C looks",
            files: &[
                ("unit.cc", "#include <sub/x.h>\n#include <sub/y.h>\n"),
                ("c/sub/x.h", "#pragma once\n#define VALUE 1\n"),
                ("read/sub/x.h", "#pragma once\n#define VALUE 1\n"),
                ("read/sub/y.h", "#ifndef VALUE\n#include \"x.h\"\n#endif\n"),
                ("first/x", ""),
            ],
            env: &[("C_INCLUDE_PATH", "c"), ("CPLUS_INCLUDE_PATH", "first:read")],
            source: "unit.cc",
            change: Change::Twin("first/sub/x.h", Some("#define VALUE 2\n")),
            ..BASE
        },
        Case {
            name: "a name that starts with ./, and the same header without it",
            files: &[
                ("unit.c", "#include <sub/x.h>\n#include \"part/v.h\"\n"),
                ("a/sub/x.h", "#include \"./part/v.h\"\n"),
                ("read/part/v.h", "#ifndef VALUE\n#define VALUE 1\n#endif\n"),
            ],
            flags: &["-Ia", "-Iread"],
            change: Change::LateHeader("a/sub/part/v.h"),
            ..BASE
        },
        Case {
            name: "#include_next <name> from one -iquote directory to the next",
            files: &[
                ("unit.c", "#include \"v.h\"\n"),
                ("one/v.h", "#include_next <v.h>\n"),
                ("read/v.h", ONE),
                ("first/x", ""),
            ],
            flags: &["-iquote", "one", "-iquote", "first", "-Iread"],
            ..BASE
        },
        Case {
            name: "__has_include_next(<name>) from one -iquote directory to the next",
            files: &[
                ("unit.c", "#include \"v.h\"\n"),
                ("one/v.h", "#if __has_include_next(<v.h>)\n#define VALUE 2\n#else\n#define VALUE 1\n#endif\n"),
                ("first/x", ""),
            ],
            flags: &["-iquote", "one", "-iquote", "first", "-Iread"],
            ..BASE
        },
        Case {
            name: "a directory that the variable of another language names first",
            files: &[("unit.cc", "#include <v.h>\n"), ("read/v.h", ONE), ("first/x", "")],
            env: &[("C_INCLUDE_PATH", "read"), ("CPLUS_INCLUDE_PATH", "first:read")],
            source: "unit.cc",
            ..BASE
        },
        Case {
            name: "-I in a configuration file",
            files: &[PLAIN, ("read/v.h", ONE), ("first/x", ""), ("a.cfg", "-Ifirst\n")],
            flags: &["--config=@/a.cfg", "-Iread"],
            compilers: &["clang"],
            ..BASE
        },
        Case {
            name: "-isystem in a configuration file",
            files: &[PLAIN, ("read/v.h", ONE), ("first/x", ""), ("a.cfg", "-isystem first\n")],
            flags: &["--config=@/a.cfg", "-isystem", "read"],
            compilers: &["clang"],
            ..BASE
        },
        Case {
            name: "the second of two links to one directory in a configuration file",
            files: &[
                PLAIN,
                ("read/v.h", ONE),
                ("other/v.h", "#define VALUE 2\n"),
                ("empty/x", ""),
                ("one/x", ""),
                ("two/x", ""),
                ("a.cfg", "-I one/l\n-I two/l\n"),
            ],
            links: &[("../empty", "one/l"), ("../empty", "two/l")],
            flags: &["--config=@/a.cfg", "-Iread"],
            change: Change::Link("../other", "two/l"),
            compilers: &["clang"],
            ..BASE
        },
        Case {
            name: "the first of two links to one directory in a configuration file",
            files: &[
                PLAIN,
                ("read/v.h", ONE),
                ("other/v.h", "#define VALUE 2\n"),
                ("empty/x", ""),
                ("one/x", ""),
                ("two/x", ""),
                ("a.cfg", "-I one/l\n-I two/l\n"),
            ],
            links: &[("../empty", "one/l"), ("../empty", "two/l")],
            flags: &["--config=@/a.cfg", "-Iread"],
            change: Change::Link("../other", "one/l"),
            compilers: &["clang"],
            ..BASE
        },
        Case {
            name: "-iquote in a configuration file",
            files: &[("unit.c", "#include \"v.h\"\n"), ("read/v.h", ONE), ("first/x", ""), ("a.cfg", "-iquote first\n")],
            flags: &["--config=@/a.cfg", "-iquote", "read"],
            compilers: &["clang"],
            ..BASE
        },
        Case {
            name: "-isystem that CCC_OVERRIDE_OPTIONS puts first",
            files: &[PLAIN, ("read/v.h", ONE), ("first/x", "")],
            flags: &["-isystem", "read"],
            env: &[("CCC_OVERRIDE_OPTIONS", "^-isystemfirst")],
            compilers: &["clang"],
            ..BASE
        },
        Case {
            name: "-I that CCC_OVERRIDE_OPTIONS puts last",
            files: &[PLAIN, ("read/v.h", ONE), ("first/x", "")],
            env: &[("CCC_OVERRIDE_OPTIONS", "+-Ifirst"), ("CPATH", "read")],
            compilers: &["clang"],
            ..BASE
        },
        Case {
            name: "the include directory of COMPILER_PATH",
            files: &[PLAIN, ("read/v.h", ONE), ("tool/include/x", "")],
            flags: &["-isystem", "read"],
            env: &[("COMPILER_PATH", "tool")],
            change: Change::Header("tool/include/v.h"),
            compilers: &["gcc"],
            ..BASE
        },
        Case {
            name: "the include directory of COMPILER_PATH, which appears",
            files: &[PLAIN, ("read/v.h", ONE), ("tool/x", "")],
            flags: &["-isystem", "read"],
            env: &[("COMPILER_PATH", "tool")],
            change: Change::Header("tool/include/v.h"),
            compilers: &["gcc"],
            ..BASE
        },
    ];
    let mut wrong = Vec::new();
    for compiler in ["gcc", "clang"] {
        if common::skip_unless(common::tool_runs(compiler), compiler) {
            continue;
        }
        let project = TempDir::new().unwrap();
        let cache_dir = TempDir::new().unwrap();
        let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
        // What GCC alone does is not asked of the Clang that macOS calls gcc.
        let names_clang = compiler == "gcc" && is_clang(compiler);
        for (index, case) in cases.iter().enumerate() {
            let gcc_only = !case.compilers.contains(&"clang");
            if !case.compilers.contains(&compiler) || (gcc_only && names_clang) || (case.linux && MACOS) {
                continue;
            }
            let root = std::fs::canonicalize(project.path()).unwrap().join(index.to_string());
            let write = |file: &str, text: &str| {
                std::fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
                std::fs::write(root.join(file), text).unwrap();
            };
            for (file, text) in case.files {
                if file.ends_with('/') {
                    std::fs::create_dir_all(root.join(file)).unwrap();
                } else if file.ends_with("unit.c") || file.ends_with("unit.cc") {
                    write(file, &format!("{text}int unit_{index} = VALUE;\n"));
                } else {
                    write(file, text);
                }
            }
            for (target, link) in case.links {
                symlink(target, root.join(link)).unwrap();
            }
            let date = |file: &str, age: u64| {
                let time = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000 + age);
                std::fs::File::options().append(true).open(root.join(file)).unwrap().set_modified(time).unwrap();
            };
            if matches!(case.change, Change::Twin(..) | Change::SameTime(_)) {
                case.files.iter().for_each(|(file, _)| date(file, 0));
            }
            if let Change::SameTime(file) = case.change {
                date(file, 60);
            }
            let flags = case.flags.iter().map(|flag| flag.replace('@', root.to_str().unwrap())).collect::<Vec<_>>();
            let mut args = vec![compiler, "-O0", "-g0"];
            args.extend(flags.iter().map(String::as_str));
            args.extend(["-c", case.source, "-o", "unit.o"]);
            let cwd = root.join(case.cwd);
            let env = case.env.iter().map(|&(name, value)| (name, Path::new(value))).collect::<Vec<_>>();
            let env = env.as_slice();
            // The compiler's own object, or `None` when it makes none.
            let mut build = |step: &str, result: &str, runs: Option<u64>| {
                let _ = std::fs::remove_file(cwd.join("unit.o"));
                let mut plain = std::process::Command::new(compiler);
                let output = plain.args(&args[1..]).envs(env.iter().copied()).current_dir(&cwd).output().unwrap();
                if !output.status.success() {
                    let error = String::from_utf8_lossy(&output.stderr).into_owned();
                    wrong.push(format!("{compiler}: {}, {step}: does not compile: {error}", case.name));
                    return None;
                }
                let compiled = std::fs::read(cwd.join("unit.o")).unwrap();
                std::fs::remove_file(cwd.join("unit.o")).unwrap();
                run_kache_cc_with_env(&cwd, cache_dir.path(), &args, env);
                let served = std::fs::read(cwd.join("unit.o")).unwrap();
                let report = kache_report(cache_dir.path());
                let last = report["all_events"].as_seq().unwrap().last().unwrap();
                let ran = last["preprocessor_runs"].as_u64().unwrap_or(0);
                if served != compiled || last["result"].as_str() != Some(result) || runs.is_some_and(|runs| runs != ran) {
                    let stale = if served == compiled { "" } else { "stale, " };
                    wrong.push(format!("{compiler}: {}, {step}: {stale}{:?}, {ran} runs", case.name, last["result"].as_str()));
                }
                Some(compiled)
            };
            if build("cold", "miss", None).is_none() {
                continue;
            }
            let before = build("warm", "local_hit", Some(case.runs));
            match case.change {
                Change::Header(header) | Change::LateHeader(header) => {
                    if matches!(case.change, Change::LateHeader(_)) {
                        std::thread::sleep(std::time::Duration::from_millis(2100));
                    }
                    let _ = std::fs::remove_dir(root.join(header));
                    write(header, "#define VALUE 2\n");
                }
                Change::Link(target, link) => {
                    std::fs::remove_file(root.join(link)).unwrap();
                    symlink(target, root.join(link)).unwrap();
                }
                Change::Twin(file, Some(text)) => write(file, text),
                Change::Twin(file, None) => date(file, 60),
                Change::SameTime(file) => date(file, 0),
                Change::Precompiled(file) => {
                    write("other.h", "#define VALUE 2\n");
                    let mut command = std::process::Command::new(compiler);
                    let made = command
                        .args(["-O0", "-g0", "-x", "c-header", "other.h", "-o", file])
                        .current_dir(&root)
                        .status()
                        .unwrap();
                    assert!(made.success());
                }
            }
            let after = build("changed", "miss", None);
            build("warm after the change", "local_hit", None);
            if before == after {
                wrong.push(format!("{compiler}: {}: the change does not reach the compiler", case.name));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Two checkouts give equal headers other times, or make them one file. That
/// counts only for headers that are read once, and a system header that
/// mentions `_Pragma` makes none. Where it counts, both checkouts keep their
/// own record, and each has to find it.
#[test]
fn test_cc_equal_headers_hit_in_two_checkouts_with_other_times() {
    build_kache();
    let texts = [
        ("", false),
        ("#ifndef G\n#define G\nint g;\n#endif\n", false),
        ("#pragma once\nint g;\n", false),
        ("#pragma once\nint g;\n", true),
    ];
    let mut wrong = Vec::new();
    for compiler in ["gcc", "clang"] {
        if common::skip_unless(common::tool_runs(compiler), compiler) {
            continue;
        }
        for (index, (text, link)) in texts.into_iter().enumerate() {
            let project = TempDir::new().unwrap();
            let cache_dir = TempDir::new().unwrap();
            let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
            for (checkout, age) in [("a", 0), ("b", 60)] {
                let root = project.path().join(checkout);
                for (file, text) in [
                    ("unit.c", "#include \"warn.h\"\n#include \"one/config.h\"\n#include \"two/config.h\"\nint x;\n"),
                    ("warn.h", "#define WARN(text) _Pragma(#text)\n#define NOTE _Pragma(\"GCC warning \\\"old\\\"\")\n"),
                    ("one/config.h", text),
                    ("two/config.h", text),
                ] {
                    std::fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
                    if link && age != 0 && file.starts_with("two") {
                        std::fs::hard_link(root.join("one/config.h"), root.join(file)).unwrap();
                        continue;
                    }
                    std::fs::write(root.join(file), text).unwrap();
                    let age = if file.starts_with("two") { age } else { 0 };
                    let time = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000 + age);
                    std::fs::File::options().append(true).open(root.join(file)).unwrap().set_modified(time).unwrap();
                }
            }
            for round in 0..3 {
                for checkout in ["a", "b"] {
                    let args = [compiler, "-O0", "-g0", "-c", "unit.c", "-o", "unit.o"];
                    run_kache_cc(&project.path().join(checkout), cache_dir.path(), &args);
                    let report = kache_report(cache_dir.path());
                    let last = report["all_events"].as_seq().unwrap().last().unwrap();
                    let found = (last["result"].as_str().unwrap(), last["preprocessor_runs"].as_u64().unwrap_or(0));
                    let first = round == 0 && (checkout == "a" || text.contains("once"));
                    if !first && found != ("local_hit", 0) {
                        wrong.push(format!("{compiler}: text {index}, round {round}, {checkout}: {found:?}"));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A new header that no include finds changes nothing, whatever its name is
/// like.
#[test]
fn test_cc_new_header_that_no_include_finds_keeps_the_stored_object() {
    build_kache();
    for compiler in ["gcc", "clang"] {
        if common::skip_unless(common::tool_runs(compiler), compiler) {
            continue;
        }
        let project = TempDir::new().unwrap();
        let cache_dir = TempDir::new().unwrap();
        let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
        std::fs::create_dir_all(project.path().join("read/part")).unwrap();
        std::fs::create_dir(project.path().join("first")).unwrap();
        std::fs::write(project.path().join("read/part/value.h"), "#define VALUE 1\n").unwrap();
        std::fs::write(project.path().join("unit.c"), "#include <part/value.h>\nint f(void) { return VALUE; }\n").unwrap();
        let args = [compiler, "-O0", "-g0", "-Ifirst", "-Iread", "-c", "unit.c", "-o", "unit.o"];
        run_kache_cc(project.path(), cache_dir.path(), &args);
        std::fs::write(project.path().join("first/value.h"), "#define VALUE 2\n").unwrap();
        run_kache_cc(project.path(), cache_dir.path(), &args);
        let report = kache_report(cache_dir.path());
        let last = report["all_events"].as_seq().unwrap().last().unwrap();
        assert_eq!(
            (last["result"].as_str(), last["preprocessor_runs"].as_u64().unwrap_or(0)),
            (Some("local_hit"), 0),
            "{compiler}"
        );
    }
}

/// A generated header can name a directory of the tree, and the tree and its
/// build directory share a mapped name in the object.
#[test]
fn test_cc_hit_follows_a_directory_that_a_header_names() {
    build_kache();
    for compiler in ["gcc", "clang"] {
        if common::skip_unless(common::tool_runs(compiler), compiler) {
            continue;
        }
        let project = TempDir::new().unwrap();
        let cache_dir = TempDir::new().unwrap();
        let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
        let root = std::fs::canonicalize(project.path()).unwrap();
        let build = root.join("build");
        std::fs::create_dir(&build).unwrap();
        // An include directory in the build directory gives it the tree's name.
        let generated = format!("-I{}/gen", build.display());
        std::fs::write(root.join("unit.c"), "#include <config.h>\nconst char *f(void) { return DIRECTORY; }\n").unwrap();
        let unit = root.join("unit.c").to_str().unwrap().to_owned();
        let include = format!("-I{}", root.display());
        for directory in [&build, &root] {
            std::fs::write(root.join("config.h"), format!("#define DIRECTORY \"{}\"\n", directory.display())).unwrap();
            run_kache_cc(&build, cache_dir.path(), &[compiler, "-O0", "-g0", &generated, &include, "-c", &unit, "-o", "unit.o"]);
            let object = std::fs::read(build.join("unit.o")).unwrap();
            let name = format!("{}\0", directory.display());
            assert!(
                object.windows(name.len()).any(|bytes| bytes == name.as_bytes()),
                "{compiler}: the object does not name {}",
                directory.display()
            );
        }
    }
}

/// A compile-first read set with system-header pastes needs a timestamp
/// check before publishing its memo. The checked memo makes warm builds
/// hits, and a changed header needs another check.
#[test]
fn test_cc_direct_key_checks_timestamp_before_memoizing_system_headers() {
    build_kache();

    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    std::fs::write(project.path().join("value.h"), "#define VALUE 7\n").unwrap();
    // A system header brings the libc's macro-built asm operands into the
    // read set; they must not read as files the assembler opens.
    std::fs::write(
        project.path().join("foo.c"),
        "#include <stdio.h>\n#include \"value.h\"\nint value(void) { return VALUE; }\n",
    )
    .unwrap();
    let args = ["cc", "-O0", "-g0", "-c", "foo.c", "-o", "foo.o"];

    run_kache_cc(project.path(), cache_dir.path(), &args);
    assert!(project.path().join("foo.o").exists());
    assert!(
        !project.path().join("foo.d").exists(),
        "the private dependency capture leaves nothing beside the object"
    );
    let report = kache_report(cache_dir.path());
    assert_last_cc_event(&report, "miss", 1);
    let mut probe = std::process::Command::new("cc")
        .args(["-E", "-P", "-x", "c", "-"])
        .env("SOURCE_DATE_EPOCH", "946684800")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn().unwrap();
    std::io::Write::write_all(&mut probe.stdin.take().unwrap(), b"__TIMESTAMP__\n").unwrap();
    let probe = probe.wait_with_output().unwrap();
    assert!(probe.status.success(), "{probe:?}");
    let timestamp_pinned = String::from_utf8_lossy(&probe.stdout).trim() == "\"Sat Jan  1 00:00:00 2000\"";
    assert_last_cc_preprocessor_runs(&report, u64::from(!timestamp_pinned));

    std::fs::remove_file(project.path().join("foo.o")).unwrap();
    run_kache_cc(project.path(), cache_dir.path(), &args);
    assert!(project.path().join("foo.o").exists());
    let report = kache_report(cache_dir.path());
    assert_last_cc_event(&report, "local_hit", 0);
    assert_last_cc_preprocessor_runs(&report, 0);

    // A memo that no longer matches is rediscovered with the preprocessor,
    // not by compiling first: the key it finds is the same one a compile
    // would have derived, so an entry an earlier tree state left is a hit.
    std::fs::write(project.path().join("value.h"), "#define VALUE 7777\n").unwrap();
    run_kache_cc(project.path(), cache_dir.path(), &args);
    let report = kache_report(cache_dir.path());
    assert_last_cc_event(&report, "miss", 1);
    assert_last_cc_preprocessor_runs(&report, 1);

    // Reverting the header returns to a read set the memo still keeps, so
    // the earlier entry is found without the preprocessor.
    std::fs::write(project.path().join("value.h"), "#define VALUE 7\n").unwrap();
    std::fs::remove_file(project.path().join("foo.o")).unwrap();
    run_kache_cc(project.path(), cache_dir.path(), &args);
    let report = kache_report(cache_dir.path());
    assert_last_cc_event(&report, "local_hit", 0);
    assert_last_cc_preprocessor_runs(&report, 0);
    assert_cc_report_counts(&report, 2, 2);
}

/// A base dir spelled through `..` gives a memo's inputs that spelling
/// back, while the preprocessor reports the `-I` one. A hit must still skip
/// the preprocessor.
#[test]
fn test_cc_memo_hits_without_a_preprocess_under_a_dot_dot_base_dir() {
    build_kache();

    let project = TempDir::new().unwrap();
    let root = std::fs::canonicalize(project.path()).unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let build = root.join("build");
    std::fs::create_dir_all(root.join("inc/sub")).unwrap();
    std::fs::create_dir_all(&build).unwrap();
    std::fs::write(root.join("inc/sub/value.h"), "#define VALUE 7\n").unwrap();
    std::fs::write(
        root.join("foo.c"),
        "#include \"sub/value.h\"\nint value(void) { return VALUE; }\n",
    )
    .unwrap();
    let include = format!("-I{}", root.join("inc").display());
    let source = root.join("foo.c").display().to_string();
    let args = ["cc", "-O0", "-g0", &include, "-c", &source, "-o", "foo.o"];
    let base = build.join("..");
    let env = [("KACHE_BASE_DIR", base.as_path())];

    run_kache_cc_with_env(&build, cache_dir.path(), &args, &env);
    let report = kache_report(cache_dir.path());
    assert_last_cc_event(&report, "miss", 1);

    std::fs::remove_file(build.join("foo.o")).unwrap();
    run_kache_cc_with_env(&build, cache_dir.path(), &args, &env);
    assert!(build.join("foo.o").exists());
    let report = kache_report(cache_dir.path());
    assert_last_cc_event(&report, "local_hit", 0);
    assert_last_cc_preprocessor_runs(&report, 0);
}

/// A caller that asks for a complete depfile gets it from the same compile
/// the key is derived from, and a hit writes it back.
#[test]
fn test_cc_direct_key_uses_the_callers_depfile() {
    build_kache();

    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    std::fs::write(project.path().join("value.h"), "#define VALUE 7\n").unwrap();
    std::fs::write(
        project.path().join("foo.c"),
        "#include \"value.h\"\nint value(void) { return VALUE; }\n",
    )
    .unwrap();
    let args = [
        "cc", "-O0", "-g0", "-MD", "-MF", "foo.d", "-c", "foo.c", "-o", "foo.o",
    ];

    run_kache_cc(project.path(), cache_dir.path(), &args);
    let cold = std::fs::read_to_string(project.path().join("foo.d")).unwrap();
    assert!(cold.contains("value.h"), "{cold}");
    let report = kache_report(cache_dir.path());
    assert_last_cc_event(&report, "miss", 1);
    assert_last_cc_capture_preprocessor_runs(&report);

    std::fs::remove_file(project.path().join("foo.o")).unwrap();
    std::fs::remove_file(project.path().join("foo.d")).unwrap();
    run_kache_cc(project.path(), cache_dir.path(), &args);
    assert!(project.path().join("foo.o").exists());
    assert_eq!(
        std::fs::read_to_string(project.path().join("foo.d")).unwrap(),
        cold
    );
    let report = kache_report(cache_dir.path());
    assert_last_cc_event(&report, "local_hit", 0);
}

/// A depfile names its object, so one source compiled into two object
/// directories shares an entry but restores a depfile naming the object
/// this invocation writes, as the compiler would.
#[test]
fn test_cc_restored_depfile_names_this_invocations_object() {
    build_kache();

    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    std::fs::write(project.path().join("foo.c"), "int value(void) { return 7; }\n").unwrap();
    for dir in ["a", "b"] {
        std::fs::create_dir(project.path().join(dir)).unwrap();
    }
    let compile = |dir: &str| {
        let object = format!("{dir}/foo.o");
        run_kache_cc(
            project.path(),
            cache_dir.path(),
            &["cc", "-O0", "-g0", "-MD", "-c", "foo.c", "-o", &object],
        );
        std::fs::read_to_string(project.path().join(dir).join("foo.d")).unwrap()
    };

    let cold = compile("a");
    assert!(cold.starts_with("a/foo.o:"), "{cold}");
    assert_last_cc_event(&kache_report(cache_dir.path()), "miss", 1);

    let warm = compile("b");
    assert_last_cc_event(&kache_report(cache_dir.path()), "local_hit", 0);
    assert_eq!(warm, cold.replacen("a/foo.o:", "b/foo.o:", 1));
}

/// A translation unit whose assembler reads a file the compiler never
/// opens cannot be keyed from the read set: it compiles and is not cached.
#[test]
fn test_cc_direct_key_refuses_an_assembler_read_file() {
    build_kache();

    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    std::fs::write(project.path().join("blob.bin"), b"payload").unwrap();
    std::fs::write(
        project.path().join("foo.c"),
        "__asm__(\".incbin \\\"blob.bin\\\"\");\nint value(void) { return 1; }\n",
    )
    .unwrap();
    let args = ["cc", "-O0", "-g0", "-c", "foo.c", "-o", "foo.o"];

    // Skipped compiles are kept out of the report's hit/miss summary, so
    // read the event log itself.
    let last_event = |cache: &Path| -> deser_value::Value {
        let text = std::fs::read_to_string(cache.join("events.jsonl")).unwrap();
        let line = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap();
        deser_json::from_str(line).unwrap()
    };
    run_kache_cc(project.path(), cache_dir.path(), &args);
    assert!(project.path().join("foo.o").exists());
    let event = last_event(cache_dir.path());
    assert_eq!(event["crate_name"].as_str(), Some("foo.c"));
    assert_eq!(event["result"].as_str(), Some("skipped"), "{event:?}");
    assert_eq!(event["compiler_runs"].as_u64(), Some(1));
    assert_eq!(event["preprocessor_runs"].as_u64(), Some(0));

    std::fs::remove_file(project.path().join("foo.o")).unwrap();
    run_kache_cc(project.path(), cache_dir.path(), &args);
    assert!(project.path().join("foo.o").exists());
    let event = last_event(cache_dir.path());
    assert_eq!(event["result"].as_str(), Some("skipped"), "{event:?}");
    assert_eq!(event["compiler_runs"].as_u64(), Some(1));
    let report = kache_report(cache_dir.path());
    assert_cc_report_counts(&report, 0, 0);
}

/// A unit whose object spells its own checkout root is keyed to that
/// checkout: cached and hit there, compiled again from another checkout.
#[test]
fn test_cc_direct_key_binds_a_root_spelling_object_to_its_checkout() {
    build_kache();

    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    // The canonical spelling: that is the root the wrapper derives from its
    // working directory, and the one the object must be seen to embed.
    let root = std::fs::canonicalize(project.path()).unwrap();
    // Spelled as a C string: a Windows path's backslashes are escapes.
    let literal = format!("{}/data", root.display()).replace('\\', "\\\\");
    let write = |dir: &Path| {
        std::fs::write(
            dir.join("foo.c"),
            format!("const char *where(void) {{ return \"{literal}\"; }}\n"),
        )
        .unwrap();
    };
    write(project.path());
    let args = ["cc", "-O0", "-g0", "-c", "foo.c", "-o", "foo.o"];

    run_kache_cc(project.path(), cache_dir.path(), &args);
    let report = kache_report(cache_dir.path());
    assert_last_cc_event(&report, "miss", 1);
    assert_last_cc_capture_preprocessor_runs(&report);
    assert_eq!(
        report["summary"]["misses"].as_u64(),
        Some(1),
        "the bound entry is stored: {report:?}"
    );

    std::fs::remove_file(project.path().join("foo.o")).unwrap();
    run_kache_cc(project.path(), cache_dir.path(), &args);
    let report = kache_report(cache_dir.path());
    assert_last_cc_event(&report, "local_hit", 0);
    assert_last_cc_preprocessor_runs(&report, 0);

    // The same source text elsewhere still spells the first checkout, which
    // is not a root of this one: a miss, then its own entry.
    let elsewhere = TempDir::new().unwrap();
    write(elsewhere.path());
    run_kache_cc(elsewhere.path(), cache_dir.path(), &args);
    let report = kache_report(cache_dir.path());
    // Its object is byte-identical to the first checkout's (the literal is
    // the same text), so the store already holds every blob: a compile
    // reported as a duplicate, never a hit.
    let last = report["all_events"]
        .as_seq()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert!(
        matches!(last["result"].as_str(), Some("miss") | Some("dup")),
        "{last:?}"
    );
    assert_eq!(last["compiler_runs"].as_u64(), Some(1));
    std::fs::remove_file(elsewhere.path().join("foo.o")).unwrap();
    run_kache_cc(elsewhere.path(), cache_dir.path(), &args);
    let report = kache_report(cache_dir.path());
    assert_last_cc_event(&report, "local_hit", 0);
}

/// Compiles started together against an empty cache: half share one key
/// and race to key, compile and publish one entry, the other half share
/// another. Every caller must get the compiler's own object for its unit,
/// none another unit's, and the entries left must serve hits.
/// A compiler-named shim on PATH (what `kache init` installs) and the
/// `kache cc` launcher reach the same compiler, so they share one entry, and
/// both give the compiler's own object.
#[cfg(unix)]
#[test]
fn test_cc_a_compiler_shim_and_the_launcher_share_one_entry() {
    build_kache();

    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let shims = project.path().join("shims");
    std::fs::create_dir_all(&shims).unwrap();
    std::fs::write(shims.join(".kache-shims"), "").unwrap();
    std::os::unix::fs::symlink(kache_binary(), shims.join("cc")).unwrap();
    let src = project.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("foo.c"), "int value(void) { return 7; }\n").unwrap();
    settle_writes(&[&src]);
    let path = std::env::join_paths([shims.as_path(), Path::new("/usr/bin"), Path::new("/bin")]).unwrap();
    let args = ["-O0", "-g0", "-c", "foo.c", "-o", "foo.o"];
    let status = std::process::Command::new("/usr/bin/cc")
        .args(["-O0", "-g0", "-c", "foo.c", "-o", "raw.o"])
        .current_dir(&src)
        .status()
        .unwrap();
    assert!(status.success());
    let raw = std::fs::read(src.join("raw.o")).unwrap();

    let mut events = 0;
    for (via_shim, result) in [(true, "miss"), (false, "local_hit"), (true, "local_hit")] {
        let _ = std::fs::remove_file(src.join("foo.o"));
        let mut command = if via_shim {
            hermetic_command(shims.join("cc"), cache_dir.path(), Some(&isolated_config_path(cache_dir.path())))
        } else {
            let mut command = hermetic_command(kache_binary(), cache_dir.path(), Some(&isolated_config_path(cache_dir.path())));
            command.arg("cc");
            command
        };
        let output = command.args(args).env("PATH", &path).current_dir(&src).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(std::fs::read(src.join("foo.o")).unwrap(), raw, "shim: {via_shim}");
        events += 1;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let report = loop {
            let report = kache_report(cache_dir.path());
            if report["all_events"].as_seq().unwrap().len() >= events || std::time::Instant::now() > deadline {
                break report;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        assert_last_cc_event(&report, result, u64::from(result == "miss"));
    }
}

#[test]
fn test_cc_concurrent_compiles_each_get_the_compilers_object() {
    build_kache();

    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    std::fs::write(project.path().join("value.h"), "#define VALUE 7\n").unwrap();
    for (unit, expression) in [("foo", "VALUE"), ("bar", "VALUE + 1")] {
        std::fs::write(
            project.path().join(format!("{unit}.c")),
            format!(
                "#include <stdio.h>\n#include \"value.h\"\nint value(void) {{ return {expression}; }}\n"
            ),
        )
        .unwrap();
    }
    settle_writes(&[project.path()]);
    let compiled = |unit: &str| {
        let status = std::process::Command::new("cc")
            .args(["-O0", "-g0", "-c", &format!("{unit}.c"), "-o", &format!("raw-{unit}.o")])
            .current_dir(project.path())
            .status()
            .unwrap();
        assert!(status.success());
        std::fs::read(project.path().join(format!("raw-{unit}.o"))).unwrap()
    };
    let raw = [("foo", compiled("foo")), ("bar", compiled("bar"))];
    assert_ne!(raw[0].1, raw[1].1);

    const CALLERS: usize = 8;
    let unit_of = |caller: usize| raw[caller % 2].0;
    let barrier = std::sync::Barrier::new(CALLERS);
    std::thread::scope(|threads| {
        for caller in 0..CALLERS {
            let (barrier, project, cache_dir) = (&barrier, project.path(), cache_dir.path());
            let unit = unit_of(caller);
            threads.spawn(move || {
                let mut command = hermetic_command(
                    kache_binary(),
                    cache_dir,
                    Some(&isolated_config_path(cache_dir)),
                );
                patient_command(&mut command)
                    .args(["cc", "-O0", "-g0", "-c", &format!("{unit}.c")])
                    .args(["-o", &format!("out{caller}.o")])
                    .current_dir(project);
                barrier.wait();
                let result = command.output().unwrap();
                assert!(
                    result.status.success(),
                    "caller {caller}: {}",
                    String::from_utf8_lossy(&result.stderr)
                );
            });
        }
    });
    for caller in 0..CALLERS {
        assert_eq!(
            std::fs::read(project.path().join(format!("out{caller}.o"))).unwrap(),
            raw[caller % 2].1,
            "caller {caller} ({}.c) got another object than the compiler's",
            unit_of(caller)
        );
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let report = loop {
        let report = kache_report(cache_dir.path());
        if report["traceEvents"].as_seq().unwrap().len() >= CALLERS
            || std::time::Instant::now() > deadline
        {
            break report;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let raced: Vec<(String, String, String)> = report["traceEvents"]
        .as_seq()
        .unwrap()
        .iter()
        .map(|event| {
            let arg = |name: &str| event["args"][name].as_str().unwrap().to_owned();
            (arg("crate_name"), arg("result"), arg("reason"))
        })
        .collect();
    assert_eq!(raced.len(), CALLERS, "{raced:?}");
    let lost_publish_race = |(_, result, reason): &(String, String, String)| {
        result == "passthrough" && reason == "peer-already-committed"
    };
    assert!(
        raced.iter().all(|event| lost_publish_race(event)
            || matches!(event.1.as_str(), "miss" | "dup" | "local_hit")),
        "every racer is cached, compiled, or compiled its own object and lost the publish race to a peer; none passed through for another reason: {raced:?}"
    );
    for (unit, _) in &raw {
        let unit = format!("{unit}.c");
        let events: Vec<_> = raced.iter().filter(|event| event.0 == unit).collect();
        assert_eq!(events.len(), CALLERS / 2, "{unit}: {raced:?}");
        assert!(
            events.iter().any(|event| matches!(event.1.as_str(), "miss" | "dup")),
            "no racer published {unit}: {raced:?}"
        );
    }
    let lost = raced.iter().filter(|event| lost_publish_race(event)).count();
    assert_eq!(report["summary"]["passthroughs"].as_u64(), Some(lost as u64), "{raced:?}");
    assert_eq!(
        report["all_events"].as_seq().unwrap().len() + lost,
        CALLERS,
        "the per-event list and the passthrough total account for every caller: {raced:?}"
    );

    for (unit, object) in &raw {
        let output = format!("warm-{unit}.o");
        run_kache_cc(
            project.path(),
            cache_dir.path(),
            &["cc", "-O0", "-g0", "-c", &format!("{unit}.c"), "-o", &output],
        );
        let report = kache_report(cache_dir.path());
        let last = report["all_events"].as_seq().and_then(|events| events.last()).unwrap();
        assert_eq!(last["crate_name"].as_str(), Some(format!("{unit}.c").as_str()));
        assert_eq!(last["result"].as_str(), Some("local_hit"));
        assert_eq!(&std::fs::read(project.path().join(&output)).unwrap(), object);
    }
}

/// `kache clean --cache --all` empties the store without the idle grace that
/// keeps eviction off recently used entries. Compiles racing it must each get
/// the compiler's own object and no diagnostics: an entry removed between its
/// lookup and its restore is recompiled, never restored in part.
#[test]
fn test_cc_compiles_racing_a_store_clear_get_the_compilers_object() {
    build_kache();

    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    const UNITS: usize = 4;
    const ROUNDS: usize = 6;
    const COMPILERS: usize = 2;
    for unit in 0..UNITS {
        std::fs::write(
            project.path().join(format!("u{unit}.c")),
            format!("#include <stdio.h>\nint value{unit}(void) {{ return {unit}; }}\n"),
        )
        .unwrap();
    }
    settle_writes(&[project.path()]);
    let raw = (0..UNITS)
        .map(|unit| {
            let output = format!("raw-{unit}.o");
            let status = std::process::Command::new("cc")
                .args(["-O0", "-g0", "-c", &format!("u{unit}.c"), "-o", &output])
                .current_dir(project.path())
                .status()
                .unwrap();
            assert!(status.success());
            std::fs::read(project.path().join(output)).unwrap()
        })
        .collect::<Vec<_>>();

    let kache = |args: &[&str]| {
        let output = hermetic_command(
            kache_binary(),
            cache_dir.path(),
            Some(&isolated_config_path(cache_dir.path())),
        )
        .args(args)
        .current_dir(project.path())
        .output()
        .unwrap();
        assert!(
            output.status.success(),
            "kache {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output
    };
    let compiling = std::sync::atomic::AtomicUsize::new(COMPILERS);
    let clears = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|threads| {
        threads.spawn(|| {
            while compiling.load(std::sync::atomic::Ordering::SeqCst) > 0 {
                kache(&["clean", "--cache", "--all", "-y"]);
                clears.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        });
        for compiler in 0..COMPILERS {
            let (raw, kache, compiling, project) = (&raw, &kache, &compiling, project.path());
            threads.spawn(move || {
                for round in 0..ROUNDS {
                    for (unit, object) in raw.iter().enumerate() {
                        let output = format!("c{compiler}-r{round}-u{unit}.o");
                        let source = format!("u{unit}.c");
                        let result =
                            kache(&["cc", "-O0", "-g0", "-c", &source, "-o", &output]);
                        assert!(
                            result.stderr.is_empty(),
                            "{output}: {}",
                            String::from_utf8_lossy(&result.stderr)
                        );
                        assert!(
                            std::fs::read(project.join(&output)).unwrap() == *object,
                            "{output} is not the compiler's object for {source}"
                        );
                    }
                }
                compiling.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            });
        }
    });
    assert!(clears.into_inner() >= 2, "the store was not cleared during the build");
}

/// After killing `kache cc` mid-compile, the next compile must get the compiler's
/// object without waiting; Linux delegation depends on host isolation, including
/// seccomp and no_new_privs. A delegated compile's orphaned descendant keeping
/// output pipes open must not hold the discovery lock past cancellation.
#[test]
#[cfg(unix)]
fn test_cc_a_killed_compile_does_not_hold_up_the_next() {
    use std::os::unix::fs::PermissionsExt;
    build_kache();

    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    const HELD: std::time::Duration = std::time::Duration::from_secs(20);
    let slow = project.path().join("slow");
    let started = project.path().join("started");
    let bin = project.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let compiler = bin.join("cc");
    std::fs::write(
        &compiler,
        format!(
            "#!/bin/sh\ncase \" $* \" in\n  *\" -E \"*|*-###*) ;;\n  *\" unit.c \"*) if [ -f '{slow}' ]; then echo $$ > '{started}'; sleep {held}; fi ;;\nesac\nexec cc \"$@\"\n",
            slow = slow.display(),
            started = started.display(),
            held = HELD.as_secs(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&compiler, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(project.path().join("unit.c"), "int value(void) { return 3; }\n").unwrap();
    let status = std::process::Command::new("cc")
        .args(["-O0", "-g0", "-c", "unit.c", "-o", "raw.o"])
        .current_dir(project.path())
        .status()
        .unwrap();
    assert!(status.success());
    let raw = std::fs::read(project.path().join("raw.o")).unwrap();
    settle_writes(&[project.path()]);

    let compile = |output: &str| {
        let mut command = hermetic_command(
            kache_binary(),
            cache_dir.path(),
            Some(&isolated_config_path(cache_dir.path())),
        );
        command
            .arg(&compiler)
            .args(["-O0", "-g0", "-c", "unit.c", "-o", output])
            .current_dir(project.path());
        command
    };
    std::fs::write(&slow, "").unwrap();
    let mut killed = compile("killed.o").spawn().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !started.exists() {
        assert!(std::time::Instant::now() < deadline, "the compiler never started");
        assert!(killed.try_wait().unwrap().is_none(), "kache exited before the compiler ran");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    killed.kill().unwrap();
    killed.wait().unwrap();
    std::fs::remove_file(&slow).unwrap();
    let pid = std::fs::read_to_string(&started).unwrap();
    let alive = || {
        std::process::Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    #[cfg(target_os = "macos")]
    {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while alive() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let orphaned = alive();
        if orphaned {
            let _ = std::process::Command::new("kill").args(["-9", pid.trim()]).status();
        }
        assert!(!orphaned, "the compiler outlived the killed kache");
        assert!(!project.path().join("killed.o").exists());
    }

    let begun = std::time::Instant::now();
    let next = compile("next.o").output().unwrap();
    let took = begun.elapsed();
    assert!(next.status.success(), "{}", String::from_utf8_lossy(&next.stderr));
    assert!(next.stderr.is_empty(), "{}", String::from_utf8_lossy(&next.stderr));
    assert!(took < HELD / 2, "the next compile waited {took:?} on the killed one");
    assert_eq!(std::fs::read(project.path().join("next.o")).unwrap(), raw);
    if alive() {
        let _ = std::process::Command::new("kill").args(["-9", pid.trim()]).status();
    }
}

#[test]
fn miss_reasons_name_an_edited_source_recompile_in_stats_json() {
    use std::fs;

    build_kache();
    let project = TempDir::new_in(common::scratch_dir()).unwrap();
    let cache = TempDir::new_in(common::scratch_dir()).unwrap();
    let _cache_daemon = common::DaemonGuard::new(kache_binary(), cache.path());
    let root = project.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("out")).unwrap();
    let source = root.join("src/lib.rs");
    let config = isolated_config_path(cache.path());

    let compile = || {
        settle_writes(&[root]);
        let mut command = hermetic_command(kache_binary(), cache.path(), Some(&config));
        command
            .current_dir(root)
            .args([
                "rustc",
                "--edition",
                "2021",
                "--crate-name",
                "reason_probe",
                "--crate-type",
                "lib",
            ])
            .arg("src/lib.rs")
            .args(["--emit=link", "--out-dir", "out"]);
        let output = patient_command(&mut command).output().unwrap();
        assert!(
            output.status.success(),
            "kache rustc failed.\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    };

    fs::write(&source, "pub fn answer() -> u32 { 1 }\n").unwrap();
    compile();
    fs::write(&source, "pub fn answer() -> u32 { 2 }\n").unwrap();
    compile();

    let output = hermetic_command(kache_binary(), cache.path(), Some(&config))
        .args(["stats", "--full", "--format", "json", "--since", "1h"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "kache stats --full failed.\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let report: deser_value::Value =
        deser_json::from_slice(&output.stdout).expect("stats --full JSON");
    let reasons = report["miss_reasons"]
        .as_seq()
        .expect("stats JSON carries miss_reasons");
    let sources = reasons
        .iter()
        .find(|entry| entry["reason"].as_str() == Some("sources"))
        .unwrap_or_else(|| panic!("missing sources reason in {report:?}"));
    assert_eq!(sources["count"].as_u64(), Some(1), "{report:?}");
    assert!(
        sources["compile_time_ms"].as_u64().unwrap_or(0) > 0,
        "{report:?}"
    );
    assert!(
        reasons
            .iter()
            .any(|entry| entry["reason"].as_str() == Some("first compile")),
        "{report:?}"
    );
}

/// Every way to name an include directory: a header that appears in one
/// searched before the header that was read hides it, so the next compile must
/// not restore the old object. One that appears in a directory searched later
/// changes nothing and still hits.
#[test]
fn test_cc_hit_follows_shadowing_in_every_named_include_directory() {
    build_kache();
    // What the source includes, the flags, the variable that names
    // directories, and where the header is read from, hidden and out of reach.
    type Case = (
        &'static str,
        &'static str,
        &'static [&'static str],
        Option<(&'static str, &'static str)>,
        [&'static str; 3],
    );
    let plain = ["read/v.h", "first/v.h", "last/v.h"];
    let nested = ["read/sys/v.h", "first/sys/v.h", "last/sys/v.h"];
    let cases: [Case; 10] = [
        ("-I", "<v.h>", &["-Ifirst", "-Iread", "-Ilast"], None, plain),
        (
            "a name below the wider of two directories",
            "<sys/v.h>",
            &["-Ifirst", "-Iread", "-Iread/sys", "-Ilast"],
            None,
            nested,
        ),
        ("-I of the source's directory", "<v.h>", &["-Ifirst", "-I.", "-Ilast"], None, ["v.h", "first/v.h", "last/v.h"]),
        ("-isystem", "<v.h>", &["-isystem", "first", "-isystem", "read", "-isystem", "last"], None, plain),
        ("nested -isystem", "<sys/v.h>", &["-isystem", "first", "-isystem", "read", "-isystem", "last"], None, nested),
        ("-I before -isystem", "<sys/v.h>", &["-isystem", "read", "-isystem", "last", "-Ifirst"], None, nested),
        ("-idirafter", "<v.h>", &["-idirafter", "first", "-idirafter", "read", "-idirafter", "last"], None, plain),
        ("CPATH before -isystem", "<v.h>", &["-isystem", "read", "-isystem", "last"], Some(("CPATH", "first")), plain),
        ("CPATH", "<v.h>", &[], Some(("CPATH", "first:read:last")), plain),
        ("C_INCLUDE_PATH", "<v.h>", &[], Some(("C_INCLUDE_PATH", "first:read:last")), plain),
    ];
    for compiler in ["gcc", "clang"] {
        if common::skip_unless(common::tool_runs(compiler), compiler) {
            continue;
        }
        let project = TempDir::new().unwrap();
        let cache_dir = TempDir::new().unwrap();
        let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
        for (index, (name, include, flags, variable, [read, first, last])) in cases.iter().enumerate() {
            let root = project.path().join(index.to_string());
            for directory in ["first/sys", "read/sys", "last/sys"] {
                std::fs::create_dir_all(root.join(directory)).unwrap();
            }
            std::fs::write(root.join(read), "#define VALUE 1\n").unwrap();
            std::fs::write(
                root.join("foo.c"),
                format!("#include {include}\nint value_{index}(void) {{ return VALUE; }}\n"),
            )
            .unwrap();
            let args = [&[compiler, "-O0", "-g0"], *flags, &["-c", "foo.c", "-o", "foo.o"]].concat();
            let env = variable.map(|(variable, value)| (variable, Path::new(value)));
            let env = env.as_slice();
            // How kache served the compile, after comparing its object with
            // the compiler's own.
            let build = |step: &str| {
                let _ = std::fs::remove_file(root.join("foo.o"));
                run_kache_cc_with_env(&root, cache_dir.path(), &args, env);
                let served = std::fs::read(root.join("foo.o")).unwrap();
                let output = std::process::Command::new(compiler)
                    .args(&args[1..])
                    .envs(env.iter().copied())
                    .current_dir(&root)
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
                assert!(
                    served == std::fs::read(root.join("foo.o")).unwrap(),
                    "{compiler}, {name}, {step}: the restored object is stale"
                );
                let report = kache_report(cache_dir.path());
                let last = report["all_events"].as_seq().unwrap().last().unwrap();
                last["result"].as_str().unwrap().to_owned()
            };
            assert_eq!(build("cold"), "miss", "{compiler}, {name}");
            assert_eq!(build("warm"), "local_hit", "{compiler}, {name}");
            std::fs::write(root.join(last), "#define VALUE 3\n").unwrap();
            assert_eq!(build("later header"), "local_hit", "{compiler}, {name}");
            std::fs::write(root.join(first), "#define VALUE 2\n").unwrap();
            assert_eq!(build("shadowing header"), "miss", "{compiler}, {name}");
            std::fs::remove_file(root.join(first)).unwrap();
            assert_eq!(build("shadow removed"), "local_hit", "{compiler}, {name}");
        }
    }
}

/// What served a compile, after comparing its object with the compiler's own:
/// the event's result and how often it ran the preprocessor.
fn serve_cc(root: &Path, cache_dir: &Path, args: &[&str], what: &str) -> (String, u64) {
    try_serve_cc(root, cache_dir, args).unwrap_or_else(|error| panic!("{what}: {error}"))
}

/// The same, with an error for a stale object or a compiler that makes none.
fn try_serve_cc(root: &Path, cache_dir: &Path, args: &[&str]) -> Result<(String, u64), String> {
    let object = root.join("unit.o");
    let _ = std::fs::remove_file(&object);
    let output = std::process::Command::new(args[0]).args(&args[1..]).current_dir(root).output().unwrap();
    if !output.status.success() {
        return Err(format!("does not compile: {}", String::from_utf8_lossy(&output.stderr)));
    }
    let compiled = std::fs::read(&object).unwrap();
    std::fs::remove_file(&object).unwrap();
    run_kache_cc(root, cache_dir, args);
    if compiled != std::fs::read(&object).unwrap() {
        return Err("the served object is stale".to_owned());
    }
    let report = kache_report(cache_dir);
    let last = report["all_events"].as_seq().unwrap().last().unwrap();
    Ok((
        last["result"].as_str().unwrap().to_owned(),
        last["preprocessor_runs"].as_u64().unwrap_or(0),
    ))
}

const MACOS: bool = cfg!(target_os = "macos");

/// Whether `compiler` is a Clang, whatever its name.
fn is_clang(compiler: &str) -> bool {
    let macros = std::process::Command::new(compiler)
        .args(["-dM", "-E", "-x", "c", "/dev/null"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&macros.stdout).contains("#define __clang__ ")
}

/// The directories built into the compiler are searched too, and nothing on
/// the command line names them. A header that appears in one, a directory that
/// appears, a header `__has_include` asks for, and a link that points
/// elsewhere must all be seen. A daemon that kept its listings, one that has
/// just started and a wrapper without one give the same answers.
///
/// On macOS the SDK wins over `--sysroot`, so `-isystem` names the two
/// directories there, and those built into the compiler are not covered.
#[cfg(unix)]
#[test]
fn test_cc_hit_follows_every_directory_the_compiler_searches() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    build_kache();
    let value = "#include <value.h>\nint unit(void) { return VALUE; }\n";
    let probe = "#if __has_include(<optional.h>)\nint unit(void) { return 2; }\n#else\nint unit(void) { return 1; }\n#endif\n";
    // The source, the flags, and what appears.
    let cases: [(&str, &str, &[&str], fn(&Path)); 6] = [
        ("header in a built-in directory", value, &[], |root| {
            std::fs::write(root.join("sys/usr/local/include/value.h"), "#define VALUE 2\n").unwrap();
        }),
        ("built-in directory", value, &[], |root| {
            std::fs::rename(root.join("other"), root.join("sys/usr/local/include")).unwrap();
        }),
        ("header asked for in a built-in directory", probe, &[], |root| {
            std::fs::write(root.join("sys/usr/local/include/optional.h"), "").unwrap();
        }),
        ("linked -isystem directory", value, &["-isystem", "link"], |root| {
            std::fs::remove_file(root.join("link")).unwrap();
            symlink("other", root.join("link")).unwrap();
        }),
        ("linked built-in directory", value, &[], |root| {
            std::fs::remove_file(root.join("sys/usr/local/include")).unwrap();
            symlink("../../../other", root.join("sys/usr/local/include")).unwrap();
        }),
        ("target of a dangling link", value, &["-isystem", "dangling"], |root| {
            std::fs::write(root.join("target.h"), "#define VALUE 2\n").unwrap();
        }),
    ];
    let compilers = ["gcc", "clang"]
        .into_iter()
        .filter(|compiler| !common::skip_unless(common::tool_runs(compiler), compiler))
        .collect::<Vec<_>>();
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Daemon {
        Kept,
        Restarted,
        Absent,
    }
    let project = TempDir::new().unwrap();
    let base = std::fs::canonicalize(project.path()).unwrap();
    let mut builds = Vec::new();
    for daemon in [Daemon::Kept, Daemon::Restarted, Daemon::Absent] {
        for compiler in &compilers {
            for (index, case) in cases.iter().enumerate() {
                let root = base.join(format!("{daemon:?}-{compiler}-{index}"));
                for directory in ["sys/usr/include", "sys/usr/local", "other", "empty", "dangling"] {
                    std::fs::create_dir_all(root.join(directory)).unwrap();
                }
                std::fs::write(root.join("sys/usr/include/value.h"), "#define VALUE 1\n").unwrap();
                std::fs::write(root.join("other/value.h"), "#define VALUE 2\n").unwrap();
                symlink("empty", root.join("link")).unwrap();
                symlink("../target.h", root.join("dangling/value.h")).unwrap();
                match case.0 {
                    "built-in directory" => {}
                    "linked built-in directory" => {
                        symlink("../../../empty", root.join("sys/usr/local/include")).unwrap();
                    }
                    _ => std::fs::create_dir(root.join("sys/usr/local/include")).unwrap(),
                }
                // An object of its own, so no other case's entry serves it. Two
                // compiler names can stand for one compiler.
                std::fs::write(root.join("unit.c"), format!("{}int {compiler}_{index};\n", case.1)).unwrap();
                builds.push((daemon, *compiler, case, root));
            }
        }
    }
    // Past this the directories can vouch for their listings, so the daemon
    // answers from the ones it kept.
    std::thread::sleep(std::time::Duration::from_millis(2_100));
    let caches = [Daemon::Kept, Daemon::Restarted, Daemon::Absent].map(|daemon| (daemon, TempDir::new().unwrap()));
    let _daemons = caches.iter().map(|(_, cache)| common::DaemonGuard::new(kache_binary(), cache.path())).collect::<Vec<_>>();
    let mut wrong = Vec::new();
    for (daemon, compiler, (name, _, flags, appear), root) in &builds {
        let cache = caches.iter().find(|(mode, _)| mode == daemon).unwrap().1.path();
        let sysroot = format!("--sysroot={}", root.join("sys").display());
        let system: &[&str] = if MACOS {
            &["-isystem", "sys/usr/local/include", "-isystem", "sys/usr/include"]
        } else {
            &[&sysroot]
        };
        let args = [&[*compiler, "-O0", "-g0"], *flags, system, &["-c", "unit.c", "-o", "unit.o"]].concat();
        let what = format!("{compiler}, {daemon:?} daemon, {name}");
        let mut build = |step: &str, result: &str, runs: Option<u64>| {
            match daemon {
                Daemon::Restarted if step == "again" || step == "changed" => drop(common::DaemonGuard::new(kache_binary(), cache)),
                Daemon::Absent => {
                    // What a wrapper leaves for its peers when the daemon does
                    // not answer: they compile without it.
                    let marker = cache.join("daemon.stalled");
                    std::fs::write(&marker, "").unwrap();
                    std::fs::set_permissions(&marker, PermissionsExt::from_mode(0o600)).unwrap();
                }
                Daemon::Kept | Daemon::Restarted => {}
            }
            let served = try_serve_cc(root, cache, &args);
            let right = served.as_ref().is_ok_and(|(served, ran)| served == result && runs.is_none_or(|runs| runs == *ran));
            if !right {
                wrong.push(format!("{what}, {step}: {served:?}"));
            }
            served.is_ok()
        };
        if !build("cold", "miss", None) {
            continue;
        }
        build("warm", "local_hit", Some(0));
        build("again", "local_hit", Some(0));
        appear(root);
        build("changed", "miss", None);
        build("warm after the change", "local_hit", Some(0));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A compiler that does not say where it searches is asked to preprocess every
/// time: no memo answers for it.
#[cfg(unix)]
#[test]
fn test_cc_without_a_search_list_always_preprocesses() {
    use std::os::unix::fs::PermissionsExt;
    build_kache();
    if common::skip_unless(common::tool_runs("gcc"), "gcc") {
        return;
    }
    let project = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
    let root = std::fs::canonicalize(project.path()).unwrap();
    std::fs::create_dir_all(root.join("include")).unwrap();
    std::fs::write(root.join("include/value.h"), "#define VALUE 1\n").unwrap();
    for (name, refusal, runs) in [("silent", "2>/dev/null", 1), ("failing", "; exit 1", 1), ("plain", "", 0)] {
        std::fs::write(
            root.join("unit.c"),
            format!("#include <value.h>\nint {name}(void) {{ return VALUE; }}\n"),
        )
        .unwrap();
        let compiler = root.join(format!("{name}/gcc"));
        std::fs::create_dir(compiler.parent().unwrap()).unwrap();
        std::fs::write(
            &compiler,
            format!("#!/bin/sh\nfor arg; do case \"$arg\" in -v) gcc \"$@\" {refusal}\nexit;; esac; done\nexec gcc \"$@\"\n"),
        )
        .unwrap();
        std::fs::set_permissions(&compiler, PermissionsExt::from_mode(0o755)).unwrap();
        let args = [compiler.to_str().unwrap(), "-O0", "-g0", "-Iinclude", "-c", "unit.c", "-o", "unit.o"];
        assert_eq!(serve_cc(&root, cache_dir.path(), &args, name).0, "miss", "{name}");
        assert_eq!(serve_cc(&root, cache_dir.path(), &args, name), ("local_hit".into(), runs), "{name}");
    }
}

/// GCC names a system header by its real path when that is shorter. The name
/// then says nothing of the build directory, so another one must not take it
/// for its own header.
#[test]
fn test_cc_shortened_system_header_names_stay_with_their_build_directory() {
    build_kache();
    for compiler in ["gcc", "clang"] {
        if common::skip_unless(common::tool_runs(compiler), compiler) {
            continue;
        }
        let project = TempDir::new().unwrap();
        let cache_dir = TempDir::new().unwrap();
        let _cache_dir_daemon = common::DaemonGuard::new(kache_binary(), cache_dir.path());
        let root = std::fs::canonicalize(project.path()).unwrap();
        for directory in ["out/first", "out/second", "obj/first", "out/sys", "obj/sys"] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
        }
        for sys in ["out/sys", "obj/sys"] {
            std::fs::write(root.join(sys).join("value.h"), "#define VALUE 1\n").unwrap();
        }
        let unit = root.join("unit.c");
        std::fs::write(&unit, "#include <value.h>\nint unit(void) { return VALUE; }\n").unwrap();
        let build = |directory: &str| {
            let cwd = root.join(directory);
            let generated = format!("-I{}/gen", cwd.display());
            let sys = format!("{}/../sys", cwd.display());
            let args = [compiler, "-O0", "-g0", &generated, "-isystem", &sys, "-c", unit.to_str().unwrap(), "-o", "unit.o"];
            serve_cc(&cwd, cache_dir.path(), &args, &format!("{compiler}, {directory}")).0
        };
        assert_eq!(build("out/first"), "miss");
        assert_eq!(build("out/second"), "local_hit", "{compiler}: beside the first");
        std::fs::write(root.join("obj/sys/value.h"), "#define VALUE 2\n").unwrap();
        assert_eq!(build("obj/first"), "miss", "{compiler}");
    }
}
