mod common;

use common::{hermetic_command, without_cargo_shims};
#[cfg(target_os = "linux")]
use common::{DaemonGuard, isolated_config_path, kache_binary, patient_command, settle_writes};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

fn resolve(program: &OsStr, path: &OsStr) -> PathBuf {
    let program = Path::new(program);
    if program.is_absolute() {
        return program.to_owned();
    }
    std::env::split_paths(path)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
        .expect("program is on the path")
}

#[test]
fn a_cargo_link_to_an_installed_kache_is_dropped_from_the_path() {
    let root = tempfile::tempdir().unwrap();
    let [shim, engine, real, other] = ["shim", "engine", "real", "other"].map(|name| {
        let dir = root.path().join(name);
        std::fs::create_dir(&dir).unwrap();
        dir
    });
    for name in ["cargo", "kache", "kache-engine"] {
        std::fs::write(real.join(name), "").unwrap();
    }
    std::os::unix::fs::symlink(real.join("kache"), shim.join("cargo")).unwrap();
    std::os::unix::fs::symlink(real.join("kache-engine"), engine.join("cargo")).unwrap();
    std::os::unix::fs::symlink(real.join("cargo"), other.join("cargo")).unwrap();
    let path = std::env::join_paths([&shim, &real, &engine, &other]).unwrap();
    assert_eq!(
        without_cargo_shims(&path),
        std::env::join_paths([&real, &other]).unwrap()
    );
}

#[test]
fn hermetic_cargo_is_never_an_installed_kache() {
    let cache = tempfile::tempdir().unwrap();
    let command = hermetic_command("cargo", cache.path(), None);
    let path = command
        .get_envs()
        .find_map(|(name, value)| (name == "PATH").then_some(value).flatten())
        .map(OsStr::to_owned)
        .or_else(|| std::env::var_os("PATH"))
        .unwrap();
    let cargo = resolve(command.get_program(), &path).canonicalize().unwrap();
    let name = cargo.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        !name.starts_with("kache"),
        "a test's cargo resolved to {}",
        cargo.display()
    );
}

#[cfg(target_os = "linux")]
fn processes_carrying(cache: &Path) -> Vec<(u32, PathBuf)> {
    let wanted = format!("KACHE_CACHE_DIR={}", cache.display());
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(environ) = std::fs::read(entry.path().join("environ")) else {
            continue;
        };
        if environ.split(|&byte| byte == 0).any(|var| var == wanted.as_bytes())
            && let Ok(exe) = std::fs::read_link(entry.path().join("exe"))
        {
            found.push((pid, exe));
        }
    }
    found
}

#[cfg(target_os = "linux")]
#[test]
fn a_fixtures_daemon_runs_the_build_under_test_and_is_gone_when_its_guard_drops() {
    let project = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    std::fs::write(project.path().join("unit.c"), "int unit(void) { return 1; }\n").unwrap();
    settle_writes(&[project.path()]);
    let under_test = kache_binary().parent().unwrap().to_owned();
    {
        let _guard = DaemonGuard::new(kache_binary(), cache.path());
        let mut command = hermetic_command(
            kache_binary(),
            cache.path(),
            Some(&isolated_config_path(cache.path())),
        );
        let status = patient_command(&mut command)
            .args(["cc", "-c", "unit.c", "-o", "unit.o"])
            .current_dir(project.path())
            .status()
            .unwrap();
        assert!(status.success());
        let daemons = processes_carrying(cache.path());
        assert!(!daemons.is_empty(), "the compile started no daemon");
        for (pid, exe) in daemons {
            assert!(
                exe.starts_with(&under_test),
                "process {pid} runs {}, not the build under test",
                exe.display()
            );
        }
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !processes_carrying(cache.path()).is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "a daemon survived its guard: {:?}",
            processes_carrying(cache.path())
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}
