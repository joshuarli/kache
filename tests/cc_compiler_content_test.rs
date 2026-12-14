//! A compiler replaced in place must not reuse the old compiler's objects.
#![cfg(unix)]

mod common;

#[test]
fn a_replaced_compiler_with_the_same_version_recompiles() {
    let root = tempfile::tempdir().unwrap();
    let cache = root.path().join("cache");
    let compiler = root.path().join("cc");
    std::fs::write(root.path().join("unit.c"), "int unit;\n").unwrap();
    let _daemon = common::DaemonGuard::new(common::kache_binary(), &cache);

    let install = |build: &str| {
        kache_fs::testutil::write_executable(&compiler, format!("#!/bin/sh\n# {build}\nexec cc \"$@\"\n"));
    };
    let events = || std::fs::read_to_string(cache.join("events.jsonl")).unwrap_or_default();
    let compile = || {
        common::settle_writes(&[root.path()]);
        let seen = events().lines().count();
        let output = common::hermetic_command(common::kache_binary(), &cache, None)
            .arg(&compiler)
            .args(["-MMD", "-c", "unit.c", "-o", "unit.o"])
            .current_dir(root.path())
            .env("KACHE_DISABLED", "0")
            .env("KACHE_DAEMON_PUBLISH", "0")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let published = loop {
            let published = events();
            if published.ends_with('\n') && published.lines().count() > seen {
                break published;
            }
            assert!(std::time::Instant::now() < deadline, "no event was published");
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let event: deser_value::Value = deser_json::from_str(published.lines().last().unwrap()).unwrap();
        event["result"].as_str().unwrap().to_owned()
    };

    install("build 1");
    assert_eq!(compile(), "miss");
    assert_eq!(compile(), "local_hit");
    install("build 2");
    assert_ne!(compile(), "local_hit");
    assert_eq!(compile(), "local_hit");
}
