//! End-to-end regression test for exact C/C++ passthrough arguments.
//!
//! A refused invocation must reach the selected compiler byte-for-byte at the
//! argument boundary: no cache-only prefix-map flags may be injected. The
//! `compose_cc_args` unit tests separately cover ordering on cacheable misses.
//!
//! Unix-only: it relies on a shell-script stand-in for the compiler. The
//! splice logic itself is also covered by the `compose_cc_args` unit
//! tests in `src/compiler/cc.rs`.

#![cfg(unix)]

use std::fs;
use std::process::Command;

mod common;

fn kache_binary() -> std::path::PathBuf {
    common::kache_binary()
}

struct FixtureDir(tempfile::TempDir);

impl FixtureDir {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }
    fn path(&self) -> &std::path::Path {
        self.0.path()
    }
    fn stop_daemon(&self) {
        Self::stop_daemon_at(self.path());
    }
    fn stop_daemon_at(root: &std::path::Path) {
        let cache = root.join("cache");
        let mut stop =
            common::hermetic_command(kache_binary(), &cache, Some(&root.join("kache.toml")));
        common::stop_daemon(stop.args(["daemon", "stop"]), &cache);
    }
}

impl Drop for FixtureDir {
    fn drop(&mut self) {
        self.stop_daemon();
    }
}

#[test]
fn refused_double_dash_invocation_is_exact_passthrough() {
    let dir = FixtureDir::new();

    // Fake compiler: dump every argument it receives, one per line, then
    // succeed. A real clang-cl would *fail* on this argv if a flag landed
    // after `--`; we assert the ordering directly instead of depending on
    // a real clang-cl being installed.
    // Named `cc` (no extension) so kache's wrapper recognizer accepts it
    // as a C compiler and a GNU dialect is inferred — the dialect that
    // injects `-ffile-prefix-map` today (clang-cl injection is gated by
    // #285).
    let argv_dump = dir.path().join("argv.txt");
    let fake = dir.path().join("cc");
    kache_fs::testutil::write_executable(
        &fake,
        format!(
            "#!/bin/sh\n: > '{dump}'\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> '{dump}'; done\nexit 0\n",
            dump = argv_dump.display()
        ),
    );

    // A real source keeps the invocation representative of cc-rs.
    let source = dir.path().join("windows.c");
    fs::write(&source, b"int main(void){return 0;}\n").unwrap();

    let cache_dir = dir.path().join("cache");
    let config = dir.path().join("kache.toml");

    // Mirror the cc-rs clang-cl shape: flags, an object output, then the
    // source behind a `--` separator. A GNU-dialect compiler name keeps
    // prefix-map injection enabled (clang-cl injection is gated by #285),
    // so this guards the argv ordering on the path that injects today.
    let output = Command::new(kache_binary())
        .args([
            fake.to_str().unwrap(),
            "-c",
            "-o",
            "windows.o",
            "--",
            source.to_str().unwrap(),
        ])
        .current_dir(dir.path())
        .env("KACHE_CACHE_DIR", &cache_dir)
        .env("KACHE_CONFIG", &config)
        .env("KACHE_BASE_DIR", dir.path())
        .env("KACHE_LOG", "kache=debug")
        .output()
        .expect("failed to run kache as a cc wrapper");

    assert!(
        output.status.success(),
        "kache cc passthrough should succeed; status={:?}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    let recorded = fs::read_to_string(&argv_dump).expect("fake compiler did not record argv");
    let args: Vec<&str> = recorded.lines().collect();

    assert_eq!(
        args,
        ["-c", "-o", "windows.o", "--", source.to_str().unwrap()],
        "refused passthrough must preserve the original argv without cache-only flags"
    );
}

/// Compile-first misses retain their initial store and parsed policy through
/// publication. Exercise the read-set memo, then invalidate it with an edit.
#[test]
fn deferred_cc_reuses_setup_and_still_invalidates_changed_headers() {
    fn read_events(path: &std::path::Path) -> String {
        match fs::read_to_string(path) {
            Ok(events) => events,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => panic!("reading {}: {error}", path.display()),
        }
    }

    let dir = FixtureDir::new();
    let root = dir.path().canonicalize().unwrap();
    let cache = root.join("cache");
    let config = root.join("kache.toml");
    fs::write(&config, "").unwrap();
    fs::write(
        root.join("unit.c"),
        "#include \"value.h\"\nint value(void) { return VALUE; }\n",
    )
    .unwrap();
    fs::write(root.join("value.h"), "#define VALUE 42\n").unwrap();
    fs::write(
        root.join("main.c"),
        "int value(void); int main(void) { return value(); }\n",
    )
    .unwrap();

    for (phase, expected, hit) in [
        ("cold", 42, false),
        ("warm", 42, true),
        ("edited", 17, false),
    ] {
        if phase == "edited" {
            fs::write(root.join("value.h"), "#define VALUE 17\n").unwrap();
        }
        let trace = root.join(phase);
        let event_path = cache.join("events.jsonl");
        let previous_events = read_events(&event_path).lines().count();
        let _ = fs::remove_file(root.join("unit.o"));
        let output = cacheable_cc_command(&root)
            .args(["cc", "-c", "unit.c", "-o", "unit.o"])
            .env("KACHE_PHASE_TRACE_DIR", &trace)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{phase}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let event: deser_value::Value = loop {
            let events = read_events(&event_path);
            if events.ends_with('\n')
                && let Some(line) = events.lines().nth(previous_events)
            {
                break deser_json::from_str(line).unwrap();
            }
            assert!(std::time::Instant::now() < deadline, "{phase}: event not published");
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert_eq!(event["result"] == "local_hit", hit, "{phase}: {event:?}");
        assert_eq!(event["compiler_runs"], u32::from(!hit), "{phase}: {event:?}");
        assert!(
            event
                .get("store_error")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .is_empty(),
            "{phase}: {event:?}"
        );
        let spans: Vec<deser_value::Value> = fs::read_dir(&trace)
            .unwrap()
            .flat_map(|entry| {
                let value: deser_value::Value =
                    deser_json::from_slice(&fs::read(entry.unwrap().path()).unwrap()).unwrap();
                value["traceEvents"].as_seq().unwrap().clone()
            })
            .collect();
        for name in ["cc_parse", "store_open"] {
            assert_eq!(
                spans.iter().filter(|span| span["name"] == name).count(),
                1,
                "{phase}: {name}"
            );
        }
        let status = common::hermetic_command(kache_binary(), &cache, Some(&config))
            .args(["daemon", "status", "--json"])
            .output()
            .unwrap();
        assert!(status.status.success(), "{status:?}");
        let status: deser_value::Value = deser_json::from_slice(&status.stdout).unwrap();
        assert_eq!(status["daemon_running"], true, "{status:?}");
        let state =
            std::path::Path::new(status["socket"].as_str().unwrap()).with_extension("state.json");
        let state: deser_value::Value = deser_json::from_slice(&fs::read(state).unwrap()).unwrap();
        let daemon_pid = state["pid"].as_u64().unwrap();
        let pipeline_pid = spans
            .iter()
            .find(|span| span["name"] == "cc_parse")
            .unwrap()["pid"]
            .as_u64()
            .unwrap();
        eprintln!("{phase}: pipeline pid={pipeline_pid}, daemon pid={daemon_pid}");
        // Sandboxed clients keep compilation local. They may still hand off
        // publication, while daemon-owned compilation must publish directly.
        if pipeline_pid == daemon_pid {
            assert!(
                !spans.iter().any(|span| matches!(
                    span["name"].as_str(),
                    Some("handoff_snapshot" | "handoff_event")
                )),
                "execution inside the daemon must not hand publication back to itself"
            );
            assert!(!cache.join("store/staging/handoff").exists());
        }
        if phase == "cold" {
            assert!(
                spans.iter().any(|span| span["name"] == "cc_capture"),
                "the test must exercise compile-first discovery"
            );
            // Opaque drivers may need a timestamp-detection preprocess after capture.
            assert!(matches!(event["preprocessor_runs"].as_u64(), Some(0 | 1)), "{event:?}");
        } else if phase == "warm" {
            assert_eq!(event["preprocessor_runs"], 0, "{event:?}");
        }
        assert!(
            Command::new("cc")
                .args(["main.c", "unit.o", "-o", "check-value"])
                .current_dir(&root)
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(
            Command::new(root.join("check-value"))
                .status()
                .unwrap()
                .code(),
            Some(expected)
        );
    }
}

#[test]
fn exchanged_header_contents_compile_current_output_and_keep_checkout_hits() {
    for discovery in ["0", "1"] {
        let dir = FixtureDir::new();
        let root = dir.path().canonicalize().unwrap();
        let cache = root.join("cache");
        fs::create_dir(root.join("home")).unwrap();
        let header = |value| format!("#undef VALUE\n#define VALUE {value}\n");
        for copy in ["a", "b"] {
            let clone = root.join(copy);
            fs::create_dir(&clone).unwrap();
            fs::write(clone.join("kache.toml"), "").unwrap();
            fs::write(clone.join("a.h"), header(11)).unwrap();
            fs::write(clone.join("b.h"), header(23)).unwrap();
            fs::write(
                clone.join("unit.c"),
                "#include \"a.h\"\n#include \"b.h\"\nint main(void) { return VALUE; }\n",
            )
            .unwrap();
        }
        for (phase, copy, expected, result) in [
            ("cold", "a", 23, "miss"),
            ("warm", "a", 23, "local_hit"),
            ("relocated", "b", 23, "local_hit"),
            ("exchanged", "a", 11, "miss"),
            ("exchanged-warm", "a", 11, "local_hit"),
            ("restored", "a", 23, "local_hit"),
        ] {
            let clone = root.join(copy);
            if phase == "exchanged" || phase == "restored" {
                let first = if phase == "exchanged" { 23 } else { 11 };
                fs::write(clone.join("a.h"), header(first)).unwrap();
                fs::write(clone.join("b.h"), header(expected)).unwrap();
            }
            let _ = fs::remove_file(clone.join("unit.o"));
            let event_path = cache.join("events.jsonl");
            let previous_events = match fs::read_to_string(&event_path) {
                Ok(events) => events.lines().count(),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
                Err(error) => panic!("reading {}: {error}", event_path.display()),
            };
            let compiled = cacheable_cc_command(&clone)
                .args(["cc", "-c", "unit.c", "-o", "unit.o"])
                .env("HOME", root.join("home"))
                .env("KACHE_CACHE_DIR", &cache)
                .env("KACHE_RUNTIME_DIR", &cache)
                .env("KACHE_DEFERRED_DISCOVERY", discovery)
                .env("KACHE_DAEMON_PUBLISH", "0")
                .env("KACHE_MIN_STORE_COMPILE_MS", "0")
                .env_remove("RUSTC_WRAPPER")
                .output()
                .unwrap();
            assert!(compiled.status.success(), "{phase}: {compiled:?}");
            let linked = common::hermetic_command("cc", &cache, None)
                .current_dir(&clone)
                .env("HOME", root.join("home"))
                .args(["unit.o", "-o", "check-value"])
                .output()
                .unwrap();
            assert!(linked.status.success(), "{phase}: {linked:?}");
            assert_eq!(
                Command::new(clone.join("check-value"))
                    .status()
                    .unwrap()
                    .code(),
                Some(expected),
                "{phase}: exchanging header contents must compile their current meaning \
                 (discovery={discovery})"
            );
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let event: deser_value::Value = loop {
                if let Ok(events) = fs::read_to_string(&event_path)
                    && events.ends_with('\n')
                    && let Some(line) = events.lines().nth(previous_events)
                {
                    break deser_json::from_str(line).unwrap();
                }
                assert!(std::time::Instant::now() < deadline, "{phase}: event not published");
                std::thread::sleep(std::time::Duration::from_millis(10));
            };
            assert_eq!(event["result"], result, "{phase}: {event:?}");
        }
    }
}

#[test]
fn changed_link_archives_use_current_code_and_explicit_files_keep_cache_hits() {
    for style in [
        "wl-rsp",
        "named",
        "forwarded",
        "xlinker",
        "response",
        "xl-rsp",
        "explicit",
        #[cfg(target_os = "linux")]
        "explicit-search-path",
        "default",
    ] {
        let dir = FixtureDir::new();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir(root.join("home")).unwrap();
        fs::write(root.join("kache.toml"), "").unwrap();
        let main = "int value(void); int main(void) { return value(); }\n";
        fs::write(root.join("main.c"), main).unwrap();
        let direct_cc = |args: &[&str]| {
            common::hermetic_command("cc", &root.join("cache"), None)
                .env("HOME", root.join("home"))
                .current_dir(&root)
                .args(args)
                .output()
                .unwrap()
        };
        let compile = direct_cc(&["-c", "main.c", "-o", "main.o"]);
        assert!(compile.status.success(), "{compile:?}");
        fs::write(root.join("link.rsp"), "main.o -L. \"-lvalue\" -o app\n").unwrap();
        fs::write(root.join("l.rsp"), "-lvalue\n").unwrap();
        let options: &[&str] = match style {
            "wl-rsp" => &["main.o", "-L.", "-Wl,@l.rsp", "-o", "app"],
            "xl-rsp" => &["main.o", "-L.", "-Xlinker", "@l.rsp", "-o", "app"],
            "forwarded" => &["main.o", "-L.", "-Wl,-lvalue", "-o", "app"],
            "xlinker" => &["main.o", "-L.", "-Xlinker", "-lvalue", "-o", "app"],
            "response" => &["@link.rsp", "-o", "app"],
            "explicit" => &["main.o", "libvalue.a", "-o", "app"],
            "explicit-search-path" => {
                &["main.o", "-Wl,--library-path=.", "libvalue.a", "-o", "app"]
            }
            _ => &["main.o", "-L.", "-lvalue", "-o", "app"],
        };
        let mut results = Vec::new();
        for (phase, expected) in [
            ("cold", 11),
            ("warm", 11),
            ("changed", 23),
            ("changed-warm", 23),
        ] {
            if phase == "cold" || phase == "changed" {
                let code = format!("int value(void) {{ return {expected}; }}\n");
                fs::write(root.join("value.c"), code).unwrap();
                let compile = direct_cc(&["-c", "value.c", "-o", "value.o"]);
                assert!(compile.status.success(), "{compile:?}");
                let _ = fs::remove_file(root.join("libvalue.a"));
                let archive = common::hermetic_command("ar", &root.join("cache"), None)
                    .env("HOME", root.join("home"))
                    .current_dir(&root)
                    .args(["rcs", "libvalue.a", "value.o"])
                    .output()
                    .unwrap();
                assert!(archive.status.success(), "{archive:?}");
            }
            let _ = fs::remove_file(root.join("app"));
            let linked = cacheable_cc_command(&root)
                .arg("cc")
                .args(options)
                .env("HOME", root.join("home"))
                .env("KACHE_DAEMON_PUBLISH", "0")
                .env("KACHE_MIN_STORE_COMPILE_MS", "0")
                .env_remove("RUSTC_WRAPPER")
                .output()
                .unwrap();
            assert!(linked.status.success(), "{style}/{phase}: {linked:?}");
            assert_eq!(
                Command::new(root.join("app")).status().unwrap().code(),
                Some(expected),
                "{style}/{phase}: a changed archive must run its current code"
            );
            results.push(last_cc_event(&root)["result"].clone());
        }
        let expected_results = vec!["passthrough"; 4];
        assert_eq!(
            results, expected_results,
            "{style}: all links pass through"
        );
        if root.join("cache/index.db").is_file() {
            assert_eq!(
                index_rows(&root, "entries"),
                0,
                "{style}: untracked or default links must not publish cache entries"
            );
        }
    }
}

#[test]
fn cc_header_availability_creation_uses_current_compiler_output() {
    for discovery in ["0", "1"] {
        for in_header in [false, true] {
            let dir = FixtureDir::new();
            let root = dir.path().canonicalize().unwrap();
            fs::write(root.join("kache.toml"), "").unwrap();
            fs::create_dir(root.join("home")).unwrap();
            let availability = "#if __has_include(\"optional.h\")\n\
                                #include \"optional.h\"\n\
                                #else\n#define VALUE 11\n#endif\n";
            let prefix = if in_header {
                fs::write(
                    root.join("availability.h"),
                    availability.replace("__has_include", "__has_inc\\\r\nlude"),
                )
                .unwrap();
                "#include \"availability.h\"\n"
            } else {
                availability
            };
            fs::write(
                root.join("unit.c"),
                format!("{prefix}int main(void) {{ return VALUE; }}\n"),
            )
            .unwrap();
            for (phase, expected) in [
                ("cold", 11),
                ("warm", 11),
                ("created", 23),
                ("created-warm", 23),
                ("modified", 31),
                ("modified-warm", 31),
                ("removed", 11),
                ("recreated", 47),
            ] {
                match phase {
                    "created" | "modified" | "recreated" => {
                        fs::write(
                            root.join("optional.h"),
                            format!("#define VALUE {expected}\n"),
                        )
                        .unwrap();
                    }
                    "removed" => fs::remove_file(root.join("optional.h")).unwrap(),
                    _ => {}
                }
                let _ = fs::remove_file(root.join("unit.o"));
                let compiled = cacheable_cc_command(&root)
                    .args(["/usr/bin/cc", "-c", "unit.c", "-o", "unit.o"])
                    .env("HOME", root.join("home"))
                    .env("KACHE_DEFERRED_DISCOVERY", discovery)
                    .env("KACHE_DAEMON_PUBLISH", "0")
                    .env("KACHE_MIN_STORE_COMPILE_MS", "0")
                    .output()
                    .unwrap();
                assert!(
                    compiled.status.success(),
                    "{phase}: {}",
                    String::from_utf8_lossy(&compiled.stderr)
                );
                let linked = common::hermetic_command(
                    "/usr/bin/cc",
                    &root.join("cache"),
                    Some(&root.join("kache.toml")),
                )
                .current_dir(&root)
                .args(["unit.o", "-o", "check-value"])
                .output()
                .unwrap();
                assert!(linked.status.success(), "{phase}: {linked:?}");
                assert_eq!(
                    Command::new(root.join("check-value"))
                        .status()
                        .unwrap()
                        .code(),
                    Some(expected),
                    "{phase}: __has_include must observe newly created headers \
                     (discovery={discovery}, in_header={in_header})"
                );
            }
        }
    }
}

/// Compile `unit.c` in `root` through kache with `args` before the source,
/// then link and run it. Returns the cache key the compile used and the
/// program's exit code.
fn compile_and_run_unit(root: &std::path::Path, discovery: &str, args: &[&str]) -> (String, i32) {
    let _ = fs::remove_file(root.join("unit.o"));
    let event_path = root.join("cache/events.jsonl");
    let previous_events = match fs::read_to_string(&event_path) {
        Ok(events) => events.lines().count(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(error) => panic!("reading {}: {error}", event_path.display()),
    };
    let compiled = cacheable_cc_command(root)
        .args(["/usr/bin/cc", "-c"])
        .args(args)
        .args(["unit.c", "-o", "unit.o"])
        .env("HOME", root.join("home"))
        .env("KACHE_DEFERRED_DISCOVERY", discovery)
        .env("KACHE_DAEMON_PUBLISH", "0")
        .env("KACHE_MIN_STORE_COMPILE_MS", "0")
        .output()
        .unwrap();
    assert!(
        compiled.status.success(),
        "{}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    // Daemon publishes events asynchronously after the compile returns.
    // Poll for a new line (as deferred_cc_reuses_setup does) instead of
    // stopping the daemon, which costs ~1s per restart.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let event: deser_value::Value = loop {
        if let Ok(events) = fs::read_to_string(&event_path)
            && events.ends_with('\n')
            && let Some(line) = events.lines().nth(previous_events)
        {
            break deser_json::from_str(line).unwrap();
        }
        assert!(std::time::Instant::now() < deadline, "event not published");
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    let linked = Command::new("/usr/bin/cc")
        .current_dir(root)
        .args(["unit.o", "-o", "check-value"])
        .status()
        .unwrap();
    assert!(linked.success());
    let value = Command::new(root.join("check-value"))
        .status()
        .unwrap()
        .code()
        .unwrap();
    (event["cache_key"].as_str().unwrap().to_string(), value)
}

/// Exercise the optional header lifecycle in both discovery modes. A newly
/// discovered header must join the memo read set so later edits invalidate it.
fn assert_probe_follows_optional_header(root: &std::path::Path, args: &[&str], absent: i32) {
    for discovery in ["0", "1"] {
        let _ = fs::remove_file(root.join("inc/optional.h"));
        FixtureDir::stop_daemon_at(root);
        let _ = fs::remove_dir_all(root.join("cache"));
        let (cold, value) = compile_and_run_unit(root, discovery, args);
        assert!(
            !cold.is_empty(),
            "discovery={discovery}: the unit must have a key"
        );
        assert_eq!(value, absent, "discovery={discovery}: cold");
        let (warm, value) = compile_and_run_unit(root, discovery, args);
        assert_eq!(warm, cold, "discovery={discovery}: the key must hold");
        assert_eq!(value, absent, "discovery={discovery}: warm");
        fs::write(root.join("inc/optional.h"), "#define VALUE 23\n").unwrap();
        let (created, value) = compile_and_run_unit(root, discovery, args);
        assert_ne!(
            created, cold,
            "discovery={discovery}: the probed header appearing must change the key"
        );
        assert_eq!(value, 23, "discovery={discovery}: created");
        fs::write(root.join("inc/optional.h"), "#define VALUE 31\n").unwrap();
        let (modified, value) = compile_and_run_unit(root, discovery, args);
        assert_ne!(
            modified, created,
            "the newly read header must enter the memo"
        );
        assert_eq!(value, 31);
        let (warm_modified, value) = compile_and_run_unit(root, discovery, args);
        assert_eq!(warm_modified, modified);
        assert_eq!(value, 31);
        assert_eq!(last_cc_event(root)["result"], "local_hit");
        fs::remove_file(root.join("inc/optional.h")).unwrap();
        let (_, value) = compile_and_run_unit(root, discovery, args);
        assert_eq!(
            value, absent,
            "removing the header must restore the fallback"
        );
        fs::write(root.join("inc/optional.h"), "#define VALUE 47\n").unwrap();
        let (recreated, value) = compile_and_run_unit(root, discovery, args);
        assert_ne!(recreated, created);
        assert_eq!(value, 47);
    }
}

/// A unit probes for a header that is absent. The header then appears in a
/// user `-I` directory. The key must change and the object must use it.
#[test]
fn cc_header_probe_keys_a_header_appearing_in_a_user_include_dir() {
    let dir = FixtureDir::new();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("kache.toml"), "").unwrap();
    fs::create_dir(root.join("home")).unwrap();
    fs::create_dir(root.join("inc")).unwrap();
    fs::write(
        root.join("unit.c"),
        "#if __has_include(<optional.h>)\n#include <optional.h>\n\
         #else\n#define VALUE 11\n#endif\n\
         int main(void) { return VALUE; }\n",
    )
    .unwrap();
    for args in [["-Iinc"], ["-isysteminc"], ["-idirafterinc"]] {
        assert_probe_follows_optional_header(&root, &args, 11);
    }
}

#[test]
fn absolute_angle_header_probe_follows_its_optional_header() {
    let dir = FixtureDir::new();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("kache.toml"), "").unwrap();
    fs::create_dir(root.join("home")).unwrap();
    fs::create_dir(root.join("inc")).unwrap();
    let optional = root.join("inc/optional.h");
    fs::write(
        root.join("unit.c"),
        format!(
            "#if __has_include(<{0}>)\n#include <{0}>\n\
             #else\n#define VALUE 11\n#endif\n\
             int main(void) {{ return VALUE; }}\n",
            optional.display()
        ),
    )
    .unwrap();
    assert_probe_follows_optional_header(&root, &[], 11);
}

/// A header outside every user directory, as a system header is, probes
/// for a header and carries the macOS SDK's fallback definition of the
/// operator. The unit keeps a key, and the key follows the probe when the
/// header appears in a user `-I` directory.
#[test]
fn cc_header_probe_outside_user_include_dirs_keys_the_unit() {
    let dir = FixtureDir::new();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("kache.toml"), "").unwrap();
    fs::create_dir(root.join("home")).unwrap();
    fs::create_dir(root.join("inc")).unwrap();
    fs::create_dir(root.join("system")).unwrap();
    fs::write(
        root.join("system/probing.h"),
        "#ifndef __has_include\n#define __has_include(x) 0\n#endif\n\
         #if defined(__has_include) && __has_include(<optional.h>)\n\
         #include <optional.h>\n#else\n#define VALUE 5\n#endif\n",
    )
    .unwrap();
    fs::write(
        root.join("unit.c"),
        "#include <probing.h>\nint main(void) { return VALUE; }\n",
    )
    .unwrap();
    assert_probe_follows_optional_header(&root, &["-isystem", "system", "-Iinc"], 5);
}

#[test]
fn cc_forwarded_header_probes_cache_and_follow_optional_header_changes() {
    for (definition, args) in [
        (
            "#ifdef __has_include\n#define HAS(x) __has_include(x)\n#else\n#define HAS(x) 0\n#endif\n",
            &["-Iinc"][..],
        ),
        (
            "#ifndef HAS\n#ifdef __has_include\n#define HAS __has_include\n#else\n#define HAS(x) 0\n#endif\n#endif\n",
            &["-Iinc"][..],
        ),
        ("", &["-Iinc", "-DHAS(x)=__has_include(x)"][..]),
        (
            "#define HAS(x) HAVE\n",
            &["-Iinc", "-DHAVE=__has_include(<optional.h>)"][..],
        ),
    ] {
        let dir = FixtureDir::new();
        let root = dir.path().canonicalize().unwrap();
        fs::write(root.join("kache.toml"), "").unwrap();
        fs::create_dir(root.join("home")).unwrap();
        fs::create_dir(root.join("inc")).unwrap();
        fs::write(root.join("aliases.h"), definition).unwrap();
        fs::write(
            root.join("use.h"),
            "#if HAS(<optional.h>)\n#include <optional.h>\n#else\n#define VALUE 11\n#endif\n",
        )
        .unwrap();
        fs::write(
            root.join("unit.c"),
            "#include \"aliases.h\"\n#include \"use.h\"\nint main(void) { return VALUE; }\n",
        )
        .unwrap();
        assert_probe_follows_optional_header(&root, args, 11);
    }
}

#[test]
fn cc_variadic_paste_with_fixed_prefix_keeps_header_probe_invalidation() {
    let dir = FixtureDir::new();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("kache.toml"), "").unwrap();
    fs::create_dir(root.join("home")).unwrap();
    fs::create_dir(root.join("inc")).unwrap();
    fs::write(
        root.join("unit.c"),
        "#define CAT_IMPL(a,...) a##__VA_ARGS__\n#define CAT(a,...) CAT_IMPL(a,__VA_ARGS__)\n\
         #define ID(x) CAT(FEATURE_ID_,x)\n#define FEATURE_IS(x) (ID(CURRENT)==ID(x))\n\
         #define CURRENT arm64\n#define FEATURE_ID_arm64 1\n\
         #if FEATURE_IS(arm64) && __has_include(<optional.h>)\n#include <optional.h>\n\
         #else\n#define VALUE 11\n#endif\nint main(void) { return VALUE; }\n",
    )
    .unwrap();
    assert_probe_follows_optional_header(&root, &["-Iinc"], 11);
}

#[test]
fn cc_forwarded_header_probes_with_cpp_standard_headers() {
    let dir = FixtureDir::new();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("kache.toml"), "").unwrap();
    fs::create_dir(root.join("home")).unwrap();
    fs::create_dir(root.join("inc")).unwrap();
    fs::write(
        root.join("unit.c"),
        "#include <cstddef>\n#include <type_traits>\n#include <string_view>\n\
         #define HAS(x) __has_include(x)\n\
         #if HAS(<optional.h>)\n#include <optional.h>\n#else\n#define VALUE 11\n#endif\n\
         static_assert(std::is_integral_v<int>);\n\
         int main() { return sizeof(std::string_view) ? VALUE : 255; }\n",
    )
    .unwrap();
    assert_probe_follows_optional_header(&root, &["-x", "c++", "-std=c++17", "-Iinc"], 11);
}

#[test]
fn cc_opaque_header_probe_macros_remain_uncached() {
    for expression in ["HAS(HEADER)", "JOIN(H,AS)(<optional.h>)"] {
        let dir = FixtureDir::new();
        let root = dir.path().canonicalize().unwrap();
        fs::write(root.join("kache.toml"), "").unwrap();
        fs::create_dir(root.join("home")).unwrap();
        fs::create_dir(root.join("inc")).unwrap();
        fs::write(root.join("aliases.h"),
            "#define HAS(x) __has_include(x)\n#define HEADER <optional.h>\n#define JOIN(a,b) a##b\n").unwrap();
        fs::write(root.join("unit.c"), format!(
            "#include \"aliases.h\"\n#if {expression}\n#include <optional.h>\n#else\n#define VALUE 11\n#endif\nint main(void) {{ return VALUE; }}\n")).unwrap();
        for discovery in ["0", "1"] {
            let _ = fs::remove_file(root.join("inc/optional.h"));
            for expected in [11, 23] {
                if expected == 23 {
                    fs::write(root.join("inc/optional.h"), "#define VALUE 23\n").unwrap();
                }
                let (key, value) = compile_and_run_unit(&root, discovery, &["-Iinc"]);
                assert!(key.is_empty(), "{expression}: opaque probes must not cache");
                assert_eq!(value, expected);
            }
        }
    }
}

#[test]
fn cc_quoted_header_probe_macro_expands_in_the_callers_directory() {
    for body in ["__has_include(\"optional.h\")", "HAS(\"optional.h\")"] {
        let dir = FixtureDir::new();
        let root = dir.path().canonicalize().unwrap();
        fs::write(root.join("kache.toml"), "").unwrap();
        for path in ["home", "defs", "caller"] {
            fs::create_dir(root.join(path)).unwrap();
        }
        fs::write(
            root.join("defs/probes.h"),
            format!("#define HAS(x) __has_include(x)\n#define HAVE {body}\n"),
        )
        .unwrap();
        fs::write(
            root.join("caller/use.h"),
            "#if HAVE\n#define VALUE 23\n#else\n#define VALUE 11\n#endif\n",
        )
        .unwrap();
        fs::write(root.join("unit.c"),
            "#include \"defs/probes.h\"\n#include \"caller/use.h\"\nint main(void) { return VALUE; }\n"
        ).unwrap();
        for discovery in ["0", "1"] {
            let _ = fs::remove_file(root.join("caller/optional.h"));
            for (present, expected) in [
                (false, 11),
                (false, 11),
                (true, 23),
                (true, 23),
                (false, 11),
            ] {
                if present {
                    fs::write(root.join("caller/optional.h"), "").unwrap();
                } else {
                    let _ = fs::remove_file(root.join("caller/optional.h"));
                }
                let (key, value) = compile_and_run_unit(&root, discovery, &[]);
                assert!(
                    key.is_empty(),
                    "{body}: unknown macro expansion sites must not cache"
                );
                assert_eq!(value, expected, "{body}: discovery={discovery}");
            }
        }
    }
}

#[test]
fn quoted_header_probe_outside_user_dirs_follows_its_local_header() {
    let dir = FixtureDir::new();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("kache.toml"), "").unwrap();
    fs::create_dir(root.join("home")).unwrap();
    fs::create_dir(root.join("inc")).unwrap();
    fs::create_dir(root.join("elsewhere")).unwrap();
    fs::write(root.join("elsewhere/probe.h"),
        "#if __has_include(\"optional.h\")\n#include \"optional.h\"\n#else\n#define VALUE 11\n#endif\n").unwrap();
    fs::write(
        root.join("unit.c"),
        "#include \"elsewhere/probe.h\"\nint main(void) { return VALUE; }\n",
    )
    .unwrap();
    for discovery in ["0", "1"] {
        let _ = fs::remove_file(root.join("elsewhere/optional.h"));
        dir.stop_daemon();
        let _ = fs::remove_dir_all(root.join("cache"));
        assert_eq!(compile_and_run_unit(&root, discovery, &[]).1, 11);
        assert_eq!(compile_and_run_unit(&root, discovery, &[]).1, 11);
        for value in [23, 31] {
            fs::write(
                root.join("elsewhere/optional.h"),
                format!("#define VALUE {value}\n"),
            )
            .unwrap();
            assert_eq!(compile_and_run_unit(&root, discovery, &[]).1, value);
        }
        fs::remove_file(root.join("elsewhere/optional.h")).unwrap();
        assert_eq!(compile_and_run_unit(&root, discovery, &[]).1, 11);
    }
}

#[test]
fn a_header_created_after_preprocessing_cannot_publish_an_incomplete_read_set() {
    let dir = FixtureDir::new();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("kache.toml"), "").unwrap();
    fs::create_dir(root.join("home")).unwrap();
    fs::create_dir(root.join("inc")).unwrap();
    fs::write(root.join("unit.c"),
        "#if __has_include(<optional.h>)\n#include <optional.h>\n#else\n#define VALUE 11\n#endif\nint main(void) { return VALUE; }\n").unwrap();
    let compiler = root.join("cc");
    kache_fs::testutil::write_executable(
        &compiler,
        concat!(
            "#!/bin/sh\n",
            "preprocess=0; unit=0\n",
            "for arg in \"$@\"; do case \"$arg\" in -E) preprocess=1;; unit.c) unit=1;; esac; done\n",
            "/usr/bin/cc \"$@\"\nstatus=$?\n",
            "if [ \"$status:$preprocess:$unit\" = '0:1:1' ]; then\n",
            "  printf '#define VALUE 23\n' > inc/optional.h\n",
            "  : > injected\nfi\nexit \"$status\"\n",
        ),
    );
    let compiled = cacheable_cc_command(&root)
        .args([
            compiler.to_str().unwrap(),
            "-c",
            "-MMD",
            "unit.c",
            "-Iinc",
            "-o",
            "unit.o",
        ])
        .env("HOME", root.join("home"))
        .env("KACHE_DAEMON_PUBLISH", "0")
        .env("KACHE_MIN_STORE_COMPILE_MS", "0")
        .output()
        .unwrap();
    assert!(compiled.status.success(), "{compiled:?}");
    assert!(
        root.join("injected").is_file(),
        "the header must appear after the unit's preprocess"
    );
    assert_eq!(index_rows(&root, "cc_preprocess_memos"), 0);
    assert_eq!(index_rows(&root, "entries"), 0);
}

fn cacheable_cc_command(root: &std::path::Path) -> Command {
    common::settle_writes(&[root]);
    let mut command = Command::new(kache_binary());
    command
        .current_dir(root)
        .env("KACHE_CACHE_DIR", root.join("cache"))
        .env("KACHE_RUNTIME_DIR", root.join("cache"))
        .env("KACHE_CONFIG", root.join("kache.toml"))
        .env("KACHE_HOST_CONFIG", "")
        .env("KACHE_BASE_DIR", root)
        .env("KACHE_LOCAL_ONLY", "1")
        .env("KACHE_DEFERRED_DISCOVERY", "1")
        .env("KACHE_DAEMON_PUBLISH", "1")
        .env_remove("OUT_DIR")
        .env_remove("KACHE_ACTIVE")
        .env_remove("KACHE_SOCKET_PATH");
    command
}

#[test]
fn compiled_forwarding_wrappers_key_arbitrary_environment() {
    for compiler in ["gcc", "clang"] {
        if !Command::new(compiler).arg("--version").output()
            .is_ok_and(|output| output.status.success()) {
            eprintln!("skipping forwarding wrapper: {compiler} unavailable");
            continue;
        }
        for (discovery, preserve_argv0) in [("0", false), ("0", true), ("1", false), ("1", true)] {
            let dir = FixtureDir::new();
            let root = dir.path().canonicalize().unwrap();
            fs::write(root.join("kache.toml"), "").unwrap();
            fs::write(root.join("unit.c"), "int char_is_signed(void) { return (char)-1 < 0; }\n").unwrap();
            let backend_dir = if compiler == "gcc" {
                let backend = Command::new(compiler).arg("-print-prog-name=cc1").output().unwrap();
                assert!(backend.status.success(), "{backend:?}");
                Some(std::path::PathBuf::from(String::from_utf8(backend.stdout).unwrap().trim()).parent().unwrap().to_path_buf())
            } else { None };
            fs::write(root.join("wrap.c"), r#"
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
int main(int argc, char **argv) {
    const char *variant = getenv("BUILD_VARIANT");
    char **args = calloc(argc + 2, sizeof *args);
    const char *compiler = "@COMPILER@";
    args[0] = @ARGV0@;
    args[1] = variant && !strcmp(variant, "unsigned") ? "-funsigned-char" : "-fsigned-char";
    for (int i = 1; i < argc; ++i) args[i + 1] = argv[i];
    execvp(compiler, args);
    return 127;
}
"#.replace("@COMPILER@", compiler)
   .replace("@ARGV0@", if preserve_argv0 { "argv[0]" } else { "(char *)compiler" })).unwrap();
            let built = Command::new(compiler).current_dir(&root)
                .args(["wrap.c", "-o", "mycc"]).output().unwrap();
            assert!(built.status.success(), "{built:?}");
            let raw = |variant: &str| {
                let output = Command::new("./mycc").current_dir(&root)
                    .envs(backend_dir.as_ref().map(|path| ("COMPILER_PATH", path)))
                    .env("BUILD_VARIANT", variant).env("SOURCE_DATE_EPOCH", "0")
                    .args(["-O2", "-c", "unit.c", "-o", "unit.o"]).output().unwrap();
                assert!(output.status.success(), "{output:?}");
                fs::read(root.join("unit.o")).unwrap()
            };
            let signed = raw("signed");
            let unsigned = raw("unsigned");
            assert_ne!(signed, unsigned);
            for (variant, expected, result) in [
                ("signed", &signed, "miss"),
                ("signed", &signed, "local_hit"),
                ("unsigned", &unsigned, "miss"),
                ("signed", &signed, "local_hit"),
            ] {
                fs::remove_file(root.join("unit.o")).unwrap();
                let output = cacheable_cc_command(&root)
                    .args(["./mycc", "-O2", "-c", "unit.c", "-o", "unit.o"])
                    .envs(backend_dir.as_ref().map(|path| ("COMPILER_PATH", path)))
                    .env("BUILD_VARIANT", variant).env("SOURCE_DATE_EPOCH", "0")
                    .env("KACHE_DEFERRED_DISCOVERY", discovery)
                    .env("KACHE_CC_PATH_NORMALIZE", "0")
                    .output().unwrap();
                assert!(output.status.success(), "{output:?}");
                let event = last_cc_event(&root);
                if result == "miss" {
                    assert!(!matches!(event["result"].as_str(), Some("local_hit" | "remote_hit")), "{compiler}, discovery={discovery}, preserve_argv0={preserve_argv0}, {variant}: {event:?}");
                } else {
                    assert_eq!(event["result"].as_str().unwrap(), result, "{compiler}, discovery={discovery}, preserve_argv0={preserve_argv0}, {variant}: {event:?}");
                }
                assert_eq!(&fs::read(root.join("unit.o")).unwrap(), expected, "{compiler}, {variant}");
            }
        }
    }
}

#[test]
fn coverage_preprocess_fallback_restores_object_and_notes() {
    if !Command::new("clang")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
    {
        assert!(
            !cfg!(target_os = "linux") || std::env::var_os("CI").is_none(),
            "Linux CI must provide clang"
        );
        eprintln!("skipping coverage regression: clang unavailable");
        return;
    }
    for discovery in ["0", "1"] {
        let dir = FixtureDir::new();
        let root = dir.path().canonicalize().unwrap();
        fs::write(root.join("kache.toml"), "").unwrap();
        fs::write(root.join("unit.c"), "int square(int x) { return x * x; }\n").unwrap();
        let compile = || {
            let output = cacheable_cc_command(&root)
                .args(["clang", "--coverage", "-c", "unit.c", "-o", "unit.o"])
                .env("KACHE_DEFERRED_DISCOVERY", discovery)
                .env_remove("KACHE_CC_PATH_NORMALIZE")
                .env_remove("KACHE_CC_SOURCE_DATE_EPOCH")
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            last_cc_event(&root)
        };
        let first = compile();
        assert_eq!(first["result"], "miss", "discovery={discovery}: {first:?}");
        let object = fs::read(root.join("unit.o")).unwrap();
        let notes = fs::read(root.join("unit.gcno")).unwrap();
        fs::remove_file(root.join("unit.o")).unwrap();
        fs::write(root.join("unit.gcno"), "stale notes\n").unwrap();
        let restored = compile();
        assert_eq!(restored["result"], "local_hit", "discovery={discovery}: {restored:?}");
        assert_eq!(restored["compiler_runs"], 0, "{restored:?}");
        assert_eq!(restored["cache_key"], first["cache_key"]);
        assert_eq!(fs::read(root.join("unit.o")).unwrap(), object);
        assert_eq!(fs::read(root.join("unit.gcno")).unwrap(), notes);
    }
}

#[test]
fn cc_passthrough_epoch_reuses_time_free_header_scan() {
    if !Command::new("clang").arg("--version").output().is_ok_and(|output| output.status.success()) {
        eprintln!("skipping time-free memo regression: clang unavailable");
        return;
    }
    // This test requires the native driver. macOS /usr/bin/clang is a launcher.
    let compiler = if cfg!(target_os = "macos") {
        let output = Command::new("xcrun").args(["--find", "clang"]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    } else {
        "clang".to_owned()
    };
    let dir = FixtureDir::new();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("kache.toml"), "").unwrap();
    fs::write(root.join("unit.c"), "#include \"value.h\"\nint value = VALUE;\n").unwrap();
    fs::write(root.join("value.h"), "#define VALUE 42\n").unwrap();
    // Apple Clang otherwise adds SDKSettings.json to the dependency scan.
    fs::create_dir(root.join("sysroot")).unwrap();
    let compile = || {
        cacheable_cc_command(&root)
            .args([&compiler, "-isysroot", "sysroot", "-c", "unit.c", "-o", "unit.o"])
            .env_remove("SOURCE_DATE_EPOCH")
            .env("KACHE_CC_SOURCE_DATE_EPOCH", "passthrough")
            .env("KACHE_CC_PATH_NORMALIZE", "0")
            .output()
            .unwrap()
    };
    for expected in ["miss", "local_hit"] {
        let output = compile();
        assert!(output.status.success(), "{output:?}");
        let event = last_cc_event(&root);
        assert_eq!(event["result"], expected, "{event:?}");
        if expected == "local_hit" {
            assert_eq!(event["preprocessor_runs"], 0, "{event:?}");
        }
    }
    fs::write(root.join("value.h"), "#define VALUE 77\n").unwrap();
    let output = compile();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(last_cc_event(&root)["result"], "miss");
}

#[test]
fn cc_passthrough_epoch_never_reuses_time_macro_in_header() {
    if !Command::new("clang").arg("--version").output().is_ok_and(|output| output.status.success()) {
        eprintln!("skipping time-macro regression: clang unavailable");
        return;
    }
    let dir = FixtureDir::new();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("kache.toml"), "").unwrap();
    fs::write(root.join("unit.c"), "#include \"value.h\"\nconst char value[] = VALUE;\n").unwrap();
    fs::write(root.join("value.h"), "#define VALUE __TIME__\n").unwrap();
    let compile = || {
        let output = cacheable_cc_command(&root)
            .args(["clang", "-c", "unit.c", "-o", "unit.o"])
            .env_remove("SOURCE_DATE_EPOCH")
            .env("KACHE_CC_SOURCE_DATE_EPOCH", "passthrough")
            .env("KACHE_CC_PATH_NORMALIZE", "0")
            .output().unwrap();
        assert!(output.status.success(), "{output:?}");
        (last_cc_event(&root), fs::read(root.join("unit.o")).unwrap())
    };
    let (_, first) = compile();
    std::thread::sleep(std::time::Duration::from_secs(2));
    fs::remove_file(root.join("unit.o")).unwrap();
    let (event, second) = compile();
    assert_ne!(first, second, "{event:?}");
    assert_ne!(event["result"], "local_hit", "{event:?}");
}

#[test]
fn cc_ignoring_source_date_epoch_does_not_restore_a_stale_time() {
    let dir = FixtureDir::new();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("kache.toml"), "").unwrap();
    fs::write(
        root.join("unit.c"),
        "#define CAT_(a,b) a##b\n#define CAT(a,b) CAT_(a,b)\n\
         const char *build_time = CAT(__TI,ME__);\n\
         const char *build_date = __DATE__;\n\
         const char *build_stamp = __TIMESTAMP__;\n",
    )
    .unwrap();
    let compiler = root.join("cc");
    kache_fs::testutil::write_executable(
        &compiler,
        "#!/bin/sh\nunset SOURCE_DATE_EPOCH\nexec cc \"$@\"\n",
    );
    for discovery in ["0", "1"] {
        let compile = || {
            let output = cacheable_cc_command(&root)
                .arg(&compiler)
                .args(["-c", "unit.c", "-o", "unit.o"])
                .env("SOURCE_DATE_EPOCH", "1700000000")
                .env("KACHE_CC_PATH_NORMALIZE", "0")
                .env("KACHE_CC_SOURCE_DATE_EPOCH", "passthrough")
                .env("KACHE_DEFERRED_DISCOVERY", discovery)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            fs::read(root.join("unit.o")).unwrap()
        };
        let first = compile();
        std::thread::sleep(std::time::Duration::from_secs(2));
        fs::remove_file(root.join("unit.o")).unwrap();
        let second = compile();
        assert_ne!(
            first, second,
            "discovery={discovery}: wall-clock time must advance"
        );
        assert_eq!(last_cc_event(&root)["result"], "passthrough");
    }
    fs::write(root.join("unit.c"), "int x;\n").unwrap();
    for expected in ["miss", "local_hit"] {
        let output = cacheable_cc_command(&root)
            .arg(&compiler)
            .args(["-c", "unit.c", "-o", "unit.o"])
            .env("SOURCE_DATE_EPOCH", "1700000000")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let event = last_cc_event(&root);
        assert_eq!(event["result"], expected);
        if expected == "miss" {
            assert_eq!(event["preprocessor_runs"], 2, "{event:?}");
        }
    }
}

fn unpinned_cc_driver(root: &std::path::Path) -> std::path::PathBuf {
    fs::write(root.join("driver.c"), r#"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
int main(int argc, char **argv) {
    unsetenv("SOURCE_DATE_EPOCH");
    int probing = 0;
    for (int i = 1; i < argc; i++)
        if (!strcmp(argv[i], "-###") || !strcmp(argv[i], "--version")) probing = 1;
    if (!probing && access("fail-deps.txt", F_OK) == 0) {
        for (int i = 1; i + 1 < argc; i++) {
            if (!strcmp(argv[i], "-MF")) {
                FILE *deps = fopen(argv[i + 1], "w");
                if (!deps) return 2;
                fputs("out: unit.c\n", deps);
                fclose(deps);
                return 1;
            }
        }
    }
    FILE *clock = probing ? NULL : fopen("clock.txt", "r");
    char value[32], definitions[3][128];
    char *args[argc + 5];
    int n = 0;
    args[n++] = "cc";
    if (clock) {
        if (fscanf(clock, "%31s", value) != 1) return 2;
        fclose(clock);
        const char *names[] = {"__DATE__", "__TIME__", "__TIMESTAMP__"};
        args[n++] = "-Wno-builtin-macro-redefined";
        for (int i = 0; i < 3; i++) {
            snprintf(definitions[i], sizeof definitions[i], "-D%s=\"%s\"", names[i], value);
            args[n++] = definitions[i];
        }
    }
    for (int i = 1; i < argc; i++) args[n++] = argv[i];
    args[n] = NULL;
    execvp(args[0], args);
    return 127;
}
"#).unwrap();
    let compiler = root.join("cc");
    let output = Command::new("cc").current_dir(root)
        .args(["driver.c", "-o", "cc"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    compiler
}

#[test]
fn cc_time_macro_scan_preserves_volatile_direct_header_and_command_line_inputs() {
    let cases: &[(&str, &str, &str, &[&str])] = &[
        ("date", "const char value[] = __DATE__;\n", "", &[]),
        ("time", "const char value[] = __TIME__;\n", "", &[]),
        ("timestamp", "const char value[] = __TIMESTAMP__;\n", "", &[]),
        ("paste", "#include \"value.h\"\nconst char value[] = VALUE;\n",
         "#define CAT_(a,b) a##b\n#define CAT(a,b) CAT_(a,b)\n#define VALUE CAT(__TI,ME__)\n", &[]),
        ("define", "const char value[] = VALUE;\n", "", &["-DVALUE=__TIME__"]),
        ("response", "const char value[] = VALUE;\n", "", &["@flags.rsp"]),
        ("forced", "const char value[] = VALUE;\n", "#define VALUE __TIME__\n", &["-include", "value.h"]),
        ("spliced", "const char value[] = __TI\\\nME__;\n", "", &[]),
        ("partial-deps", "#include \"value.h\"\nconst char value[] = VALUE;\n",
         "#define VALUE __TIME__\n", &[]),
    ];
    for (name, source, header, args) in cases {
        let dir = FixtureDir::new();
        let root = dir.path().canonicalize().unwrap();
        fs::write(root.join("kache.toml"), "").unwrap();
        fs::write(root.join("unit.c"), source).unwrap();
        fs::write(root.join("value.h"), header).unwrap();
        fs::write(root.join("flags.rsp"), "-DVALUE=__TIME__\n").unwrap();
        if *name == "partial-deps" {
            fs::write(root.join("fail-deps.txt"), "").unwrap();
        }
        let compiler = unpinned_cc_driver(&root);
        let mut objects = Vec::new();
        for clock in ["one", "two"] {
            fs::write(root.join("clock.txt"), clock).unwrap();
            let output = cacheable_cc_command(&root).arg(&compiler)
                .args(["-c", "unit.c", "-o", "unit.o"]).args(*args)
                .env("KACHE_CC_PATH_NORMALIZE", "0").output().unwrap();
            assert!(output.status.success(), "{name}: {output:?}");
            objects.push(fs::read(root.join("unit.o")).unwrap());
        }
        assert_ne!(objects[0], objects[1], "{name}: a stale object was restored");
        let event = last_cc_event(&root);
        assert_eq!(event["result"], "passthrough", "{name}: {event:?}");
        let expected_runs = if *name == "partial-deps" { 3 } else { 2 };
        assert_eq!(event["preprocessor_runs"], expected_runs, "{name}: {event:?}");
    }
}

#[test]
fn cc_time_macro_scan_checks_expansion_for_an_ordinary_opaque_unit() {
    let dir = FixtureDir::new();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("kache.toml"), "").unwrap();
    fs::write(root.join("unit.c"), "#include \"value.h\"\nint value = VALUE;\n").unwrap();
    fs::write(root.join("value.h"), "#define VALUE 42\n").unwrap();
    let compiler = unpinned_cc_driver(&root);
    // Apple Clang's default SDK adds escaped SDKSettings.json metadata to the read set.
    let compile = || {
        let output = cacheable_cc_command(&root).arg(&compiler)
            .args(["-c", "unit.c", "-o", "unit.o"])
            .arg("-isysroot").arg(&root).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        last_cc_event(&root)
    };
    let cold = compile();
    assert_eq!(cold["result"], "miss", "{cold:?}");
    assert_eq!(cold["preprocessor_runs"], 2, "{cold:?}\n{}", cc_time_macro_scan_diagnostics(&root, &compiler));
    let object = fs::read(root.join("unit.o")).unwrap();
    fs::remove_file(root.join("unit.o")).unwrap();
    let warm = compile();
    assert_eq!(warm["result"], "local_hit", "{warm:?}");
    assert_eq!(warm["preprocessor_runs"], 0, "{warm:?}");
    assert_eq!(fs::read(root.join("unit.o")).unwrap(), object);
}

fn cc_time_macro_scan_diagnostics(root: &std::path::Path, compiler: &std::path::Path) -> String {
    let mut details = String::new();
    if let Ok(entries) = fs::read_dir(root.join("cache/probes")) {
        for entry in entries.flatten() {
            if let Ok(record) = fs::read_to_string(entry.path()) {
                details.push_str(&format!("probe: {record}\n"));
            }
        }
    }
    for args in [
        &["-###", "-c", "unit.c"][..],
        &["-E", "-H", "-MD", "-MF", "diagnostic.d", "unit.c"][..],
    ] {
        let output = Command::new(compiler).current_dir(root).args(args).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        details.push_str(&format!("{args:?}: {}\n{stderr}\n", output.status));
        for line in stderr.lines().filter(|line| line.starts_with('.')) {
            let path = line.trim_start_matches('.').trim();
            if let Ok(bytes) = fs::read(root.join(path)) {
                let hazards: Vec<_> = ["__DATE__", "__TIME__", "__TIMESTAMP__", "##", "%:", "??", "\\"]
                    .into_iter().filter(|needle| bytes.windows(needle.len()).any(|w| w == needle.as_bytes())).collect();
                details.push_str(&format!("header: {path}, hazards: {hazards:?}\n"));
            }
        }
    }
    details.push_str(&format!("dependencies: {:?}\n", fs::read_to_string(root.join("diagnostic.d"))));
    details
}

#[test]
fn pinned_timestamp_detection_uses_one_preprocess() {
    if !Command::new("gcc").arg("--version").output().is_ok_and(|o| o.status.success()) {
        return;
    }
    for source in ["int value = 42;\n", "const char *stamp = __TIMESTAMP__;\n"] {
        let dir = FixtureDir::new();
        let root = dir.path().canonicalize().unwrap();
        fs::write(root.join("kache.toml"), "").unwrap();
        fs::write(root.join("unit.c"), source).unwrap();
        let output = cacheable_cc_command(&root)
            .args(["gcc", "-MMD", "-c", "unit.c", "-o", "unit.o"])
            .env("SOURCE_DATE_EPOCH", "946684800")
            .env("KACHE_DEFERRED_DISCOVERY", "0").output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let event = last_cc_event(&root);
        assert_eq!(event["result"], "miss", "{event:?}");
        assert_eq!(event["preprocessor_runs"], 1, "{event:?}");
    }
}

#[test]
fn cc_token_pasted_timestamp_mtime_changes_miss() {
    if Command::new("gcc").arg("--version").output().is_err() {
        return;
    }
    for discovery in ["0", "1"] {
        for variant in ["source", "header", "commandline"] {
            let dir = FixtureDir::new();
            let root = dir.path().canonicalize().unwrap();
            fs::write(root.join("kache.toml"), "").unwrap();
            let definitions = "#define LEFT __TIME\n#define RIGHT STAMP__\n";
            fs::write(root.join("parts.h"), definitions).unwrap();
            let pieces = match variant {
                "source" => definitions,
                "header" => "#include \"parts.h\"\n",
                _ => "",
            };
            fs::write(root.join("unit.c"), format!(
                "#define JOIN_INNER(a,b) a##b\n#define JOIN(a,b) JOIN_INNER(a,b)\n{pieces}const char *stamp = JOIN(LEFT, RIGHT);\n"
            )).unwrap();
            let extra: &[&str] = if variant == "commandline" {
                &["-DLEFT=__TIME", "-DRIGHT=STAMP__"]
            } else { &[] };
            let discovery_args: &[&str] = if discovery == "0" { &["-MMD"] } else { &[] };
            let touch = |seconds| {
                fs::File::open(root.join("unit.c")).unwrap().set_modified(
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds),
                ).unwrap();
            };
            let compile = || {
                let _ = fs::remove_file(root.join("unit.o"));
                let output = cacheable_cc_command(&root).arg("gcc").args(extra)
                    .args(discovery_args)
                    .arg(format!("-ffile-prefix-map={}=/portable", root.display()))
                    .args(["-c", "unit.c", "-o", "unit.o"])
                    .env("SOURCE_DATE_EPOCH", "946684800")
                    .env("TZ", "UTC").env("KACHE_CC_PATH_NORMALIZE", "1")
                    .env("KACHE_DEFERRED_DISCOVERY", discovery).output().unwrap();
                assert!(output.status.success(), "{output:?}");
                fs::read(root.join("unit.o")).unwrap()
            };
            touch(978_307_200);
            let first = compile();
            assert_eq!(last_cc_event(&root)["result"], "miss");
            assert_eq!(first, compile());
            assert_eq!(last_cc_event(&root)["result"], "local_hit");
            assert_eq!(index_rows(&root, "cc_preprocess_memos"), 1);
            assert_eq!(last_cc_event(&root)["preprocessor_runs"], 0, "{variant} {discovery}");
            touch(1_012_608_000);
            let changed = compile();
            let event = last_cc_event(&root);
            let raw = Command::new("gcc").current_dir(&root).args(extra)
                .arg(format!("-ffile-prefix-map={}=/portable", root.display()))
                .args(["-c", "unit.c", "-o", "expected.o"])
                .env("SOURCE_DATE_EPOCH", "946684800").env("TZ", "UTC").output().unwrap();
            assert!(raw.status.success(), "{raw:?}");
            let expected = fs::read(root.join("expected.o")).unwrap();
            if first != expected {
                assert!(!matches!(event["result"].as_str(), Some("local_hit" | "remote_hit")), "{variant}, discovery={discovery}: {event:?}");
            }
            assert_eq!(changed, expected);
        }
    }
}

#[test]
fn cc_timestamp_header_addition_and_mtime_change_do_not_restore_stale_objects() {
    let dir = FixtureDir::new();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("kache.toml"), "").unwrap();
    let source = root.join("unit.c");
    let header = root.join("stamp.h");
    fs::write(&source, "#include \"stamp.h\"\nconst char *stamp = STAMP;\n").unwrap();
    fs::write(&header, "#define STAMP \"ordinary\"\n").unwrap();
    let touch = |seconds| {
        fs::File::open(&source).unwrap().set_modified(
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds),
        ).unwrap();
    };
    touch(1_700_000_000);
    let compile = || {
        let _ = fs::remove_file(root.join("unit.o"));
        let output = cacheable_cc_command(&root).args(["cc", "-c", "unit.c", "-o", "unit.o"])
            .env("SOURCE_DATE_EPOCH", "0").output().unwrap();
        assert!(output.status.success(), "{output:?}");
        fs::read(root.join("unit.o")).unwrap()
    };
    let ordinary = compile();
    assert_eq!(ordinary, compile());
    fs::write(&header, "#define STAMP __TIMESTAMP__\n").unwrap();
    let stamped = compile();
    assert_ne!(ordinary, stamped, "adding a timestamp macro must rekey");
    assert_eq!(stamped, compile());
    assert_eq!(stamped, compile());
    touch(1_700_086_400);
    let restored = compile();
    let raw = Command::new("cc").current_dir(&root)
        .args(["-c", "unit.c", "-o", "expected.o"])
        .env("SOURCE_DATE_EPOCH", "0").output().unwrap();
    assert!(raw.status.success(), "{raw:?}");
    assert_eq!(restored, fs::read(root.join("expected.o")).unwrap(), "stale timestamp object restored");
}

#[test]
fn deferred_cc_does_not_publish_inputs_changed_during_the_compile() {
    let dir = FixtureDir::new();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("kache.toml"), "").unwrap();
    fs::write(
        root.join("unit.c"),
        "#include \"value.h\"\nint value(void) { return VALUE; }\n",
    )
    .unwrap();
    fs::write(root.join("value.h"), "#define VALUE 42\n").unwrap();
    fs::write(
        root.join("main.c"),
        "int value(void); int main(void) { return value(); }\n",
    )
    .unwrap();
    let compiler = root.join("cc");
    kache_fs::testutil::write_executable(
        &compiler,
        r#"#!/bin/sh
for argument in "$@"; do
    case "$argument" in -###|--version|-E) exec cc "$@" ;; esac
done
cc "$@"
status=$?
if [ "$status" = 0 ]; then
    case " $* " in *" unit.c "*) printf '#define VALUE 17\n' > value.h ;; esac
fi
exit "$status"
"#,
    );
    let output = cacheable_cc_command(&root)
        .arg(&compiler)
        .args(["-c", "unit.c", "-o", "unit.o"])
        .env("KACHE_LOG", "kache=debug")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(root.join("value.h")).unwrap(),
        "#define VALUE 17\n"
    );
    assert!(
        Command::new("cc")
            .args(["main.c", "unit.o", "-o", "check-value"])
            .current_dir(&root)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(
        Command::new(root.join("check-value"))
            .status()
            .unwrap()
            .code(),
        Some(42)
    );
    let db = rusqlite::Connection::open(root.join("cache/index.db")).unwrap();
    for table in ["entries", "cc_preprocess_memos"] {
        let count: i64 = db
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 0, "a changed input must not populate {table}");
    }
}

/// A key taken before the compile hashed `value.h`, and the header was
/// saved before the compiler read it. The object holds the new value under
/// the old header's key, so neither the entry nor the memo may be stored.
#[test]
fn key_first_cc_does_not_store_an_input_changed_before_the_compile_read_it() {
    let dir = FixtureDir::new();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("kache.toml"), "").unwrap();
    fs::write(
        root.join("unit.c"),
        "#include \"value.h\"\nint value(void) { return VALUE; }\n",
    )
    .unwrap();
    fs::write(root.join("value.h"), "#define VALUE 42\n").unwrap();
    fs::write(
        root.join("main.c"),
        "int value(void); int main(void) { return value(); }\n",
    )
    .unwrap();
    let compiler = root.join("cc");
    kache_fs::testutil::write_executable(
        &compiler,
        r#"#!/bin/sh
for argument in "$@"; do
    case "$argument" in -###|--version|-E) exec cc "$@" ;; esac
done
case " $* " in *" unit.c "*) printf '#define VALUE 17\n' > value.h ;; esac
exec cc "$@"
"#,
    );
    let output = cacheable_cc_command(&root)
        .arg(&compiler)
        .args(["-c", "-MMD", "unit.c", "-o", "unit.o"])
        .env("KACHE_LOG", "kache=debug")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(last_cc_event(&root)["preprocessor_runs"], 1, "keyed first with timestamp check");
    assert!(
        Command::new("cc")
            .args(["main.c", "unit.o", "-o", "check-value"])
            .current_dir(&root)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(
        Command::new(root.join("check-value"))
            .status()
            .unwrap()
            .code(),
        Some(17),
        "the compile read the saved header"
    );
    let db = rusqlite::Connection::open(root.join("cache/index.db")).unwrap();
    for table in ["entries", "cc_preprocess_memos"] {
        let count: i64 = db
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 0, "a changed input must not populate {table}");
    }
}

/// A key taken before the compile hashes the files the preprocessor
/// reported. A header saved between that read and the key's own changes
/// which files the compile reads, while every file the key hashed stays as
/// the key saw it. Only the header's stamp, from after the build started,
/// shows the save. Stored, the object would come back after an edit to the
/// header it now includes.
#[test]
fn key_first_cc_does_not_store_a_header_saved_while_it_was_keyed() {
    let dir = FixtureDir::new();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("kache.toml"), "").unwrap();
    fs::write(
        root.join("unit.c"),
        "#include \"value.h\"\nint value(void) { return VALUE; }\n",
    )
    .unwrap();
    fs::write(root.join("value.h"), "#include \"a.h\"\n").unwrap();
    fs::write(root.join("a.h"), "#define VALUE 1\n").unwrap();
    fs::write(root.join("b.h"), "#define VALUE 2\n").unwrap();
    fs::write(
        root.join("main.c"),
        "int value(void); int main(void) { return value(); }\n",
    )
    .unwrap();
    let compiler = root.join("cc");
    kache_fs::testutil::write_executable(
        &compiler,
        r#"#!/bin/sh
for argument in "$@"; do
    case "$argument" in
        -###|--version) exec cc "$@" ;;
        -E) cc "$@"; status=$?; printf '#include "b.h"\n' > value.h; exit "$status" ;;
    esac
done
exec cc "$@"
"#,
    );

    for (phase, expected) in [("saved while keyed", 2), ("included header edited", 3)] {
        if expected == 3 {
            fs::write(root.join("b.h"), "#define VALUE 3\n").unwrap();
        }
        let _ = fs::remove_file(root.join("unit.o"));
        let output = cacheable_cc_command(&root)
            .arg(&compiler)
            .args(["-c", "-MMD", "unit.c", "-o", "unit.o"])
            .env("KACHE_LOG", "kache=debug")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{phase}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            last_cc_event(&root)["preprocessor_runs"],
            1,
            "{phase}: keyed first with timestamp check"
        );
        assert!(
            Command::new("cc")
                .args(["main.c", "unit.o", "-o", "check-value"])
                .current_dir(&root)
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(
            Command::new(root.join("check-value"))
                .status()
                .unwrap()
                .code(),
            Some(expected),
            "{phase}"
        );
        for table in ["entries", "cc_preprocess_memos"] {
            assert_eq!(index_rows(&root, table), 0, "{phase}: {table}");
        }
    }
}

/// A header stamped an hour ahead, as a skewed file server or a
/// future-dated checkout leaves it, was not written during the build. A
/// key taken before the compile stores the result, and the next run hits.
#[test]
fn key_first_cc_caches_a_header_stamped_ahead_of_the_clock() {
    let dir = FixtureDir::new();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("kache.toml"), "").unwrap();
    fs::write(
        root.join("unit.c"),
        "#include \"value.h\"\nint value(void) { return VALUE; }\n",
    )
    .unwrap();
    fs::write(root.join("value.h"), "#define VALUE 42\n").unwrap();
    let ahead = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    filetime::set_file_mtime(
        root.join("value.h"),
        filetime::FileTime::from_system_time(ahead),
    )
    .unwrap();

    for expected in ["miss", "local_hit"] {
        let _ = fs::remove_file(root.join("unit.o"));
        let output = cacheable_cc_command(&root)
            .args(["cc", "-c", "-MMD", "unit.c", "-o", "unit.o"])
            .env("KACHE_LOG", "kache=debug")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{expected}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(root.join("unit.o").is_file(), "{expected}");
        let event = last_cc_event(&root);
        assert_eq!(event["result"], expected, "{event:?}");
    }
}

fn index_rows(root: &std::path::Path, table: &str) -> i64 {
    let index = rusqlite::Connection::open_with_flags(
        root.join("cache/index.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    // Passthrough may open the hash memo without initializing entry tables.
    let exists: bool = index
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [table],
            |row| row.get(0),
        )
        .unwrap();
    if !exists {
        return 0;
    }
    index
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
}

fn last_cc_event(root: &std::path::Path) -> deser_value::Value {
    // Local fallback may return before the daemon publishes its event.
    FixtureDir::stop_daemon_at(root);
    let events = fs::read_to_string(root.join("cache/events.jsonl")).unwrap();
    deser_json::from_str(events.lines().last().unwrap()).unwrap()
}

fn cc_memo_count(root: &std::path::Path) -> i64 {
    rusqlite::Connection::open(root.join("cache/index.db"))
        .unwrap()
        .query_row("SELECT COUNT(*) FROM cc_preprocess_memos", [], |row| {
            row.get(0)
        })
        .unwrap()
}

/// A compile-first miss that finds its entry already committed leaves that
/// entry alone but still records its memo, so the next run hits.
#[test]
fn deferred_cc_records_its_memo_when_the_entry_already_exists() {
    let dir = FixtureDir::new();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("kache.toml"), "").unwrap();
    fs::write(
        root.join("unit.c"),
        "int square(int value) { return value * value; }\n",
    )
    .unwrap();
    let compile = |deferred: &str| {
        let output = cacheable_cc_command(&root)
            .args(["cc", "-c", "unit.c", "-o", "unit.o"])
            .env("KACHE_DEFERRED_DISCOVERY", deferred)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        last_cc_event(&root)
    };

    let seeded = compile("0");
    assert_eq!(seeded["result"], "miss", "{seeded:?}");
    // A memo pruned or retired while its entry stays.
    rusqlite::Connection::open(root.join("cache/index.db"))
        .unwrap()
        .execute_batch("DELETE FROM cc_memo_input_refs; DELETE FROM cc_preprocess_memos;")
        .unwrap();

    let deferred = compile("1");
    assert_eq!(deferred["result"], "miss", "{deferred:?}");
    assert_eq!(deferred["compiler_runs"], 1, "{deferred:?}");
    assert_eq!(deferred["cache_key"], seeded["cache_key"]);
    assert_eq!(
        cc_memo_count(&root),
        1,
        "the deferred compile records its memo"
    );

    let next = compile("1");
    assert_eq!(next["result"], "local_hit", "{next:?}");
    assert_eq!(next["compiler_runs"], 0, "{next:?}");
}

/// Two byte-identical sources are still two translation units: each object
/// spells its own path, so they must not share an entry.
#[test]
fn identical_sources_at_different_paths_get_their_own_entries() {
    let dir = FixtureDir::new();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("kache.toml"), "").unwrap();
    let unit = "const char *unit_file(void) { return __FILE__; }\n";
    for copy in ["a", "b"] {
        fs::create_dir(root.join(copy)).unwrap();
        fs::write(root.join(copy).join("unit.c"), unit).unwrap();
    }
    fs::write(
        root.join("main.c"),
        "#include <stdio.h>\nconst char *unit_file(void);\nint main(void) { puts(unit_file()); return 0; }\n",
    )
    .unwrap();

    for deferred in ["0", "1"] {
        dir.stop_daemon();
        let _ = fs::remove_dir_all(root.join("cache"));
        let mut keys = Vec::new();
        for copy in ["a", "b", "b"] {
            let output = cacheable_cc_command(&root)
                .args(["cc", "-c", &format!("{copy}/unit.c"), "-o", "unit.o"])
                .env("KACHE_DEFERRED_DISCOVERY", deferred)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            keys.push(last_cc_event(&root)["cache_key"].clone());
        }
        assert_ne!(
            keys[0], keys[1],
            "deferred={deferred}: the copies share a key"
        );
        assert_eq!(keys[1], keys[2], "deferred={deferred}: b's key is stable");
        assert!(
            Command::new("cc")
                .args(["main.c", "unit.o", "-o", "which-file"])
                .current_dir(&root)
                .status()
                .unwrap()
                .success()
        );
        let printed = Command::new(root.join("which-file")).output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&printed.stdout).trim(),
            "b/unit.c",
            "deferred={deferred}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn clang_runtime_driver_flags_cache_without_hiding_warning_errors() {
    let dir = FixtureDir::new();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("kache.toml"), "").unwrap();
    fs::write(root.join("unit.c"), "#include \"value.h\"\nint value(void) { return VALUE; }\n").unwrap();
    fs::write(root.join("value.h"), "#define VALUE 42\n").unwrap();
    let compile = |extra: &[&str]| {
        let _ = fs::remove_file(root.join("unit.o"));
        cacheable_cc_command(&root)
            .args(["clang", "-c", "-MD", "-fuse-ld=lld", "--rtlib=compiler-rt", "--unwindlib=libunwind"])
            .args(extra)
            .args(["unit.c", "-o", "unit.o"])
            .env("KACHE_MIN_STORE_COMPILE_MS", "0")
            .output()
            .unwrap()
    };
    for expected in ["miss", "local_hit"] {
        let output = compile(&[]);
        assert!(output.status.success(), "{expected}: {}", String::from_utf8_lossy(&output.stderr));
        let event = last_cc_event(&root);
        assert_eq!(event["result"], expected, "{event:?}");
    }
    let previous = fs::read(root.join("unit.o")).unwrap();
    fs::write(root.join("value.h"), "#define VALUE 43\n").unwrap();
    let output = compile(&[]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_ne!(previous, fs::read(root.join("unit.o")).unwrap());
    assert_eq!(last_cc_event(&root)["result"], "miss");
    let output = compile(&["-Werror=unused-command-line-argument"]);
    assert!(!output.status.success());
}

#[test]
fn quoted_root_macros_compile_each_checkouts_text_from_a_shared_cache() {
    if !Command::new("clang").arg("--version").output().is_ok_and(|output| output.status.success()) {
        eprintln!("skipping quoted root macros: clang unavailable");
        return;
    }
    for (discovery, epoch) in [("1", None), ("1", Some("0")), ("0", None)] {
        for (body, relocated) in [
            ("int main(void) { return sizeof(ROOT_TEXT); }\n", "miss"),
            ("int main(void) { return 0; }\n", "local_hit"),
        ] {
            let dir = FixtureDir::new();
            let root = dir.path().canonicalize().unwrap();
            let cache = root.join("cache");
            let event_path = cache.join("events.jsonl");
            fs::create_dir(root.join("home")).unwrap();
            let checkouts = ["a", "checkout-with-a-longer-root"];
            for copy in checkouts {
                let clone = root.join(copy);
                fs::create_dir(&clone).unwrap();
                fs::write(clone.join("kache.toml"), "").unwrap();
                fs::write(clone.join("unit.c"), body).unwrap();
            }
            let run = |clone: &std::path::Path, wrapped: bool| {
                let _ = fs::remove_file(clone.join("unit.o"));
                let previous_events = match fs::read_to_string(&event_path) {
                    Ok(events) => events.lines().count(),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
                    Err(error) => panic!("reading {}: {error}", event_path.display()),
                };
                let define = format!("-DROOT_TEXT=\"{}/asset\"", clone.display());
                let mut command = if wrapped {
                    let mut command = cacheable_cc_command(clone);
                    command.arg("clang");
                    command
                } else {
                    common::hermetic_command("clang", &cache, None)
                };
                command
                    .current_dir(clone)
                    .args(["-c", "unit.c", "-o", "unit.o", &define])
                    .env("HOME", root.join("home"))
                    .env("KACHE_CACHE_DIR", &cache)
                    .env("KACHE_RUNTIME_DIR", &cache)
                    .env("KACHE_DEFERRED_DISCOVERY", discovery)
                    .env("KACHE_DAEMON_PUBLISH", "0")
                    .env("KACHE_MIN_STORE_COMPILE_MS", "0")
                    .env_remove("RUSTC_WRAPPER");
                match epoch {
                    Some(epoch) => command.env("SOURCE_DATE_EPOCH", epoch),
                    None => command.env_remove("SOURCE_DATE_EPOCH"),
                };
                let compiled = command.output().unwrap();
                assert!(compiled.status.success(), "{compiled:?}");
                let linked = common::hermetic_command("clang", &cache, None)
                    .current_dir(clone)
                    .env("HOME", root.join("home"))
                    .args(["unit.o", "-o", "path-size"])
                    .output()
                    .unwrap();
                assert!(linked.status.success(), "{linked:?}");
                let code = Command::new(clone.join("path-size")).status().unwrap().code().unwrap();
                if !wrapped {
                    return (code, String::new());
                }
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                let event: deser_value::Value = loop {
                    if let Ok(events) = fs::read_to_string(&event_path)
                        && events.ends_with('\n')
                        && let Some(line) = events.lines().nth(previous_events)
                    {
                        break deser_json::from_str(line).unwrap();
                    }
                    assert!(std::time::Instant::now() < deadline, "event not published");
                    std::thread::sleep(std::time::Duration::from_millis(10));
                };
                (code, event["result"].as_str().unwrap().to_string())
            };
            for (index, copy) in checkouts.into_iter().enumerate() {
                let clone = root.join(copy);
                let (expected, _) = run(&clone, false);
                let cold = if index == 0 { "miss" } else { relocated };
                for (phase, result) in [("cold", cold), ("warm", "local_hit")] {
                    assert_eq!(
                        run(&clone, true),
                        (expected, result.to_string()),
                        "{copy} {phase}: kache must compile this checkout's root text \
                         (discovery={discovery}, epoch={epoch:?}, body={body:?})"
                    );
                }
            }
        }
    }
}

#[test]
fn a_compiler_killed_by_a_signal_dies_of_it_and_is_never_cached() {
    let dir = FixtureDir::new();
    let root = dir.path().canonicalize().unwrap();
    fs::create_dir(root.join("bin")).unwrap();
    let Some(real_cc) = ["/usr/bin/cc", "/usr/bin/clang", "/usr/bin/gcc"].into_iter().find(|cc| std::path::Path::new(cc).exists()) else {
        eprintln!("skipping: no system C compiler");
        return;
    };
    kache_fs::testutil::write_executable(
        &root.join("bin/cc"),
        format!(
            "#!/bin/sh\ncase \" $* \" in *\" -E \"*|*-###*|*--version*|*\" -v \"*|*-dumpversion*|*-dumpmachine*) exec {real_cc} \"$@\";; esac\n\
             for a; do case \"$a\" in *unit.c) kill -SEGV $$;; esac; done\nexec {real_cc} \"$@\"\n"
        ),
    );
    fs::write(root.join("kache.toml"), "").unwrap();
    fs::write(root.join("unit.c"), "int main(void) { return 0; }\n").unwrap();
    let event_path = root.join("cache/events.jsonl");
    for run in ["first", "second"] {
        let _ = fs::remove_file(root.join("unit.o"));
        let compiled = cacheable_cc_command(&root)
            .arg(root.join("bin/cc"))
            .args(["-c", "unit.c", "-o", "unit.o"])
            .env("HOME", &root)
            .env("KACHE_DAEMON_PUBLISH", "0")
            .env("KACHE_MIN_STORE_COMPILE_MS", "0")
            .env_remove("RUSTC_WRAPPER")
            .output()
            .unwrap();
        assert!(!compiled.status.success(), "{run}: a compiler killed by SIGSEGV must not look successful: {compiled:?}");
        {
            use std::os::unix::process::ExitStatusExt as _;
            assert_eq!(compiled.status.signal(), Some(libc::SIGSEGV), "{run}: kache must die of the compiler's signal: {compiled:?}");
        }
        assert!(!root.join("unit.o").exists(), "{run}: no object may appear for a killed compile");
    }
    let events = fs::read_to_string(&event_path).unwrap_or_default();
    assert!(
        !events.contains("\"local_hit\"") && !events.contains("\"miss\""),
        "a killed compile must never be stored or restored: {events}"
    );
}

#[test]
fn unknown_mllvm_pair_passes_through_unchanged() {
    let dir = FixtureDir::new();
    let fake = dir.path().join("cc");
    let dump = dir.path().join("argv.txt");
    kache_fs::testutil::write_executable(
        &fake,
        format!("#!/bin/sh\n: > '{}'\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> '{}'; done\n", dump.display(), dump.display()),
    );
    fs::write(dir.path().join("unit.c"), "int x;\n").unwrap();
    let args = ["-mllvm", "-vp-counters-per-site=1", "-c", "unit.c", "-o", "unit.o"];
    let output = Command::new(kache_binary())
        .arg(&fake)
        .args(args)
        .current_dir(dir.path())
        .env("KACHE_CACHE_DIR", dir.path().join("cache"))
        .env("KACHE_CONFIG", dir.path().join("kache.toml"))
        .output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(fs::read_to_string(dump).unwrap().lines().collect::<Vec<_>>(), args);
}
