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
