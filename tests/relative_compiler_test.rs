//! A relatively spelled compiler must be launched by that spelling.
#![cfg(unix)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn passthrough_keeps_a_relative_compiler_spelling() {
    let root = tempfile::tempdir().unwrap();
    let toolchain = root.path().join("toolchain");
    let out = root.path().join("out");
    std::fs::create_dir_all(&toolchain).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    let compiler = toolchain.join("clang");
    std::fs::write(&compiler, "#!/bin/sh\nprintf %s \"$0\" > invoked\n").unwrap();
    std::fs::set_permissions(&compiler, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(out.join("unit.c"), "int unit;\n").unwrap();
    let runtime = root.path().join("run");
    let _daemon = common::DaemonGuard::new(common::kache_binary(), &runtime);

    let status = Command::new(common::kache_binary())
        .args(["../toolchain/clang", "-fmodules", "-c", "unit.c", "-o", "unit.o"])
        .current_dir(&out)
        .env("KACHE_CACHE_DIR", root.path().join("cache"))
        .env("KACHE_CONFIG", root.path().join("config.toml"))
        .env("KACHE_HOST_CONFIG", "")
        .env("KACHE_RUNTIME_DIR", &runtime)
        .env("KACHE_DISABLED", "0")
        .env_remove("KACHE_ACTIVE")
        .env_remove("KACHE_SOCKET_PATH")
        .status()
        .unwrap();

    assert!(status.success());
    assert_eq!(std::fs::read_to_string(out.join("invoked")).unwrap(), "../toolchain/clang");
}

/// The first compile with a compiler runs probes from temporary directories.
/// Only the compiler the invocation named may run, and the real compile must
/// still receive the relative spelling.
#[test]
fn a_cached_compile_never_runs_a_compiler_found_from_a_temporary_directory() {
    let root = tempfile::tempdir().unwrap();
    let create = |name: &str| {
        let path = root.path().join(name);
        std::fs::create_dir_all(&path).unwrap();
        path
    };
    let out = create("work/out");
    let temp = create("tmp");
    let spellings = root.path().join("spellings");
    let decoy_ran = root.path().join("decoy-ran");
    let script = |path: std::path::PathBuf, body: String| {
        kache_fs::testutil::write_executable(&path, body);
    };
    script(
        create("work/toolchain").join("clang"),
        format!("#!/bin/sh\nprintf '%s\\n' \"$0\" >> '{}'\nexec cc \"$@\"\n", spellings.display()),
    );
    script(
        create("tmp/toolchain").join("clang"),
        format!("#!/bin/sh\n: > '{}'\nexit 1\n", decoy_ran.display()),
    );
    std::fs::write(out.join("unit.c"), "int unit;\n").unwrap();
    let cache = root.path().join("cache");
    let _daemon = common::DaemonGuard::new(common::kache_binary(), &cache);
    let compile = || {
        common::settle_writes(&[root.path()]);
        let output = common::hermetic_command(common::kache_binary(), &cache, None)
            .args(["../toolchain/clang", "-c", "unit.c", "-o", "unit.o"])
            .current_dir(&out)
            .env("TMPDIR", &temp)
            .env("KACHE_DISABLED", "0")
            .env("KACHE_DAEMON_PUBLISH", "0")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };

    compile();
    compile();

    assert!(!decoy_ran.exists(), "a probe ran the compiler below the temporary directory");
    let spellings = std::fs::read_to_string(spellings).unwrap();
    assert!(spellings.lines().any(|line| line == "../toolchain/clang"), "{spellings}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let events = std::fs::read_to_string(cache.join("events.jsonl")).unwrap_or_default();
        if events.contains(r#""result":"miss""#) && events.contains(r#""result":"local_hit""#) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "no miss and hit in: {events}");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
