use super::{common, hermetic_command, kache_binary, kache_report, run_kache_cc_with_env};
use std::fs;
use std::path::Path;
use tempfile::TempDir;

pub(super) fn compare(root: &Path, cache: &Path, args: &[&str], env: &[(&str, &Path)], seed: u32) {
    let object = root.join("unit.o");
    run_kache_cc_with_env(root, cache, args, env);
    let cached = fs::read(&object).unwrap();
    fs::remove_file(&object).unwrap();
    let raw = hermetic_command(args[0], cache, None)
        .current_dir(root)
        .args(&args[1..])
        .envs(env.iter().copied())
        .output()
        .unwrap();
    assert!(raw.status.success(), "seed={seed} {args:?}: {}", String::from_utf8_lossy(&raw.stderr));
    assert!(cached == fs::read(&object).unwrap(), "stale object: seed={seed} {root:?} {args:?} {env:?}");
    fs::remove_file(object).unwrap();
}

#[test]
fn cc_search_changes_match_the_raw_compiler() {
    for compiler in ["gcc", "clang", "g++", "clang++"] {
        if common::skip_unless(common::tool_runs(compiler), compiler) {
            continue;
        }
        let cache = TempDir::new().unwrap();
        let _daemon = common::DaemonGuard::new(kache_binary(), cache.path());
        let cpp = compiler.ends_with("++");
        let input = if cpp { "unit.cc" } else { "unit.c" };
        let language_path = if cpp { "CPLUS_INCLUDE_PATH" } else { "C_INCLUDE_PATH" };
        let routes = ["-I", "-isystem", "-include", "-iquote", "-idirafter", "CPATH", language_path];
        for seed in 118_u32..132 {
            let route = routes[(seed - 118) as usize % routes.len()];
            let tree = TempDir::new().unwrap();
            let bits = seed.wrapping_mul(0x9e37_79b9);
            let prefix = "sub/".repeat((bits >> 30) as usize);
            let name = format!("{prefix}value_{seed}.h");
            let source = if route == "-include" {
                String::new()
            } else if route != "-iquote" && bits & 1 == 0 {
                format!("#include <{name}>\n")
            } else {
                format!("#include \"{name}\"\n")
            };
            for checkout in ["first", "second"] {
                let root = tree.path().join(checkout);
                let early = root.join("early");
                let late = root.join("late");
                fs::create_dir_all(early.join(&prefix)).unwrap();
                fs::create_dir_all(late.join(&prefix)).unwrap();
                fs::write(
                    root.join(input),
                    format!("{source}int f(void) {{return VALUE;}}\nconst char *where = ORIGIN;\n"),
                ).unwrap();
                let define = format!("-DORIGIN=\"{}/input\"", root.display());
                let mapping = format!("-ffile-prefix-map={}=.", root.display());
                let header = |dir: &Path, value| fs::write(dir.join(&name), format!("#define VALUE {value}\n")).unwrap();
                header(&late, seed);
                let check = |a: &str, b: &str| {
                    let mut args = vec![compiler, "-c", input, "-o", "unit.o", &define, &mapping];
                    let paths = std::env::join_paths([a, b]).unwrap();
                    let mut env = Vec::new();
                    match route {
                        "CPATH" | "C_INCLUDE_PATH" | "CPLUS_INCLUDE_PATH" => {
                            env.push((route, Path::new(&paths)));
                        }
                        "-include" => args.extend(["-I", a, "-I", b, "-include", &name]),
                        _ => args.extend([route, a, route, b]),
                    }
                    compare(&root, cache.path(), &args, &env, seed);
                };
                check("early", "late");
                check("early", "late");
                if route == "-I" {
                    let report = kache_report(cache.path());
                    let event = report["all_events"].as_seq().unwrap().last().unwrap();
                    assert_eq!(event["result"].as_str(), Some("local_hit"), "{compiler} seed={seed}");
                }
                header(&early, seed + 1);
                check("early", "late");
                check("late", "early");
                if route == "-include" {
                    fs::create_dir_all(root.join(&prefix)).unwrap();
                    header(&root, seed + 2);
                    check("late", "early");
                }
            }
        }
    }
}

#[test]
fn shadow_below_mapped_root_uses_full_include_name() {
    for compiler in ["gcc", "clang"] {
        if common::skip_unless(common::tool_runs(compiler), compiler) {
            continue;
        }
        let cache = TempDir::new().unwrap();
        let _daemon = common::DaemonGuard::new(kache_binary(), cache.path());
        let tree = TempDir::new().unwrap();
        let src = tree.path().join("src");
        let inc = tree.path().join("include");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(inc.join("src")).unwrap();
        fs::write(src.join("unit.c"), "#include <src/foo.h>\nint f(void) { return VALUE; }\n").unwrap();
        fs::write(src.join("foo.h"), "#define VALUE 1\n").unwrap();
        let root = tree.path().to_str().unwrap();
        let mapping = format!("-ffile-prefix-map={root}=.");
        let args = [compiler, "-I", inc.to_str().unwrap(), "-I", root, &mapping, "-c", "unit.c", "-o", "unit.o"];
        let check = || compare(&src, cache.path(), &args, &[], 125);
        check();
        check();
        fs::write(inc.join("src/foo.h"), "#define VALUE 2\n").unwrap();
        check();
        let report = kache_report(cache.path());
        let event = report["all_events"].as_seq().unwrap().last().unwrap();
        assert_eq!(event["result"].as_str(), Some("miss"), "{compiler}: {event:?}");
    }
}

#[test]
fn forced_header_in_working_directory_shadows_search_path() {
    for compiler in ["gcc", "clang"] {
        if common::skip_unless(common::tool_runs(compiler), compiler) {
            continue;
        }
        for flag in ["-include", "--include=", "-imacros"] {
            let cache = TempDir::new().unwrap();
            let _daemon = common::DaemonGuard::new(kache_binary(), cache.path());
            let tree = TempDir::new().unwrap();
            let root = tree.path();
            fs::create_dir(root.join("src")).unwrap();
            fs::create_dir(root.join("inc")).unwrap();
            fs::write(root.join("src/unit.c"), "int f(void) { return VALUE; }\n").unwrap();
            fs::write(root.join("inc/value.h"), "#define VALUE 1\n").unwrap();
            let forced = format!("{flag}value.h");
            let mut args = vec![compiler, "-Iinc"];
            if flag == "--include=" {
                args.push(&forced);
            } else {
                args.extend([flag, "value.h"]);
            }
            args.extend(["-c", "src/unit.c", "-o", "unit.o"]);
            compare(root, cache.path(), &args, &[], 120);
            compare(root, cache.path(), &args, &[], 120);
            let report = kache_report(cache.path());
            let event = report["all_events"].as_seq().unwrap().last().unwrap();
            assert_eq!(event["result"].as_str(), Some("local_hit"), "{compiler} {flag}");
            fs::write(root.join("value.h"), "#define VALUE 2\n").unwrap();
            compare(root, cache.path(), &args, &[], 120);
            let report = kache_report(cache.path());
            let event = report["all_events"].as_seq().unwrap().last().unwrap();
            assert_eq!(event["result"].as_str(), Some("miss"), "{compiler} {flag}");
        }
    }
}

#[cfg(unix)]
#[test]
fn system_header_symlink_retarget_matches_compiler() {
    for compiler in ["gcc", "clang"] {
        if common::skip_unless(common::tool_runs(compiler), compiler) {
            continue;
        }
        let cache = TempDir::new().unwrap();
        let _daemon = common::DaemonGuard::new(kache_binary(), cache.path());
        let tree = TempDir::new().unwrap();
        let root = tree.path();
        fs::create_dir(root.join("sys")).unwrap();
        fs::write(root.join("unit.c"), "#include <value.h>\nint f(void) { return VALUE; }\n").unwrap();
        fs::write(root.join("one.h"), "#define VALUE 1\n").unwrap();
        fs::write(root.join("two.h"), "#define VALUE 2\n").unwrap();
        std::os::unix::fs::symlink("../one.h", root.join("sys/value.h")).unwrap();
        let sys = root.join("sys");
        let args = [compiler, "-isystem", sys.to_str().unwrap(), "-c", "unit.c", "-o", "unit.o"];
        compare(root, cache.path(), &args, &[], 116);
        compare(root, cache.path(), &args, &[], 116);
        let report = kache_report(cache.path());
        let event = report["all_events"].as_seq().unwrap().last().unwrap();
        assert_eq!(event["result"].as_str(), Some("local_hit"), "{compiler}");
        fs::remove_file(root.join("sys/value.h")).unwrap();
        std::os::unix::fs::symlink("../two.h", root.join("sys/value.h")).unwrap();
        compare(root, cache.path(), &args, &[], 116);
        let report = kache_report(cache.path());
        let event = report["all_events"].as_seq().unwrap().last().unwrap();
        assert_eq!(event["result"].as_str(), Some("miss"), "{compiler}: {event:?}");
    }
}

#[test]
fn macro_include_uses_conservative_fallback() {
    for compiler in ["gcc", "clang"] {
        if common::skip_unless(common::tool_runs(compiler), compiler) {
            continue;
        }
        let cache = TempDir::new().unwrap();
        let _daemon = common::DaemonGuard::new(kache_binary(), cache.path());
        let tree = TempDir::new().unwrap();
        let root = tree.path();
        fs::write(root.join("unit.c"), "#define HEADER \"value.h\"\n#include HEADER\nint f(void) { return VALUE; }\n").unwrap();
        fs::write(root.join("value.h"), "#define VALUE 1\n").unwrap();
        let args = [compiler, "-c", "unit.c", "-o", "unit.o"];
        compare(root, cache.path(), &args, &[], 127);
        compare(root, cache.path(), &args, &[], 127);
        let events = fs::read_to_string(cache.path().join("events.jsonl")).unwrap();
        assert!(!events.contains("\"result\":\"local_hit\""), "{compiler}");
        assert!(events.contains("unresolved include"), "{compiler}");
        fs::write(root.join("value.h"), "#define VALUE 2\n").unwrap();
        compare(root, cache.path(), &args, &[], 127);
    }
}

#[test]
fn system_search_paths_with_parent_components_track_shadowing() {
    for compiler in ["gcc", "clang"] {
        if common::skip_unless(common::tool_runs(compiler), compiler) {
            continue;
        }
        let cache = TempDir::new().unwrap();
        let _daemon = common::DaemonGuard::new(kache_binary(), cache.path());
        let tree = TempDir::new().unwrap();
        let root = tree.path();
        for directory in ["build", "first", "read"] {
            fs::create_dir(root.join(directory)).unwrap();
        }
        fs::write(root.join("unit.c"), "#include <value.h>\nint f(void) { return VALUE; }\n").unwrap();
        fs::write(root.join("read/value.h"), "#define VALUE 1\n").unwrap();
        let first = root.join("build/../first");
        let read = root.join("build/../read");
        let args = [compiler, "-isystem", first.to_str().unwrap(), "-isystem", read.to_str().unwrap(), "-c", "unit.c", "-o", "unit.o"];
        compare(root, cache.path(), &args, &[], 119);
        compare(root, cache.path(), &args, &[], 119);
        fs::write(root.join("first/value.h"), "#define VALUE 2\n").unwrap();
        compare(root, cache.path(), &args, &[], 119);
    }
}

#[test]
fn sysroot_default_search_directories_track_shadowing() {
    for compiler in ["gcc", "clang"] {
        if common::skip_unless(common::tool_runs(compiler), compiler) {
            continue;
        }
        let cache = TempDir::new().unwrap();
        let _daemon = common::DaemonGuard::new(kache_binary(), cache.path());
        let tree = TempDir::new().unwrap();
        let root = tree.path();
        fs::create_dir_all(root.join("sys/usr/include")).unwrap();
        fs::write(root.join("unit.c"), "#include <value.h>\nint f(void) { return VALUE; }\n").unwrap();
        fs::write(root.join("sys/usr/include/value.h"), "#define VALUE 1\n").unwrap();
        let sysroot = format!("--sysroot={}", root.join("sys").display());
        let args = [compiler, &sysroot, "-c", "unit.c", "-o", "unit.o"];
        compare(root, cache.path(), &args, &[], 121);
        compare(root, cache.path(), &args, &[], 121);
        let report = kache_report(cache.path());
        let event = report["all_events"].as_seq().unwrap().last().unwrap();
        assert_eq!(event["result"].as_str(), Some("local_hit"), "{compiler}");
        fs::create_dir_all(root.join("sys/usr/local/include")).unwrap();
        fs::write(root.join("sys/usr/local/include/value.h"), "#define VALUE 2\n").unwrap();
        compare(root, cache.path(), &args, &[], 121);
        let report = kache_report(cache.path());
        let event = report["all_events"].as_seq().unwrap().last().unwrap();
        assert_eq!(event["result"].as_str(), Some("miss"), "{compiler}");
        fs::create_dir_all(root.join("sys/one")).unwrap();
        fs::create_dir_all(root.join("sys/two")).unwrap();
        fs::write(root.join("sys/two/value.h"), "#define VALUE 3\n").unwrap();
        let mapped = [compiler, &sysroot, "-nostdinc", "-I=/one", "-I=/two", "-c", "unit.c", "-o", "unit.o"];
        compare(root, cache.path(), &mapped, &[], 121);
        compare(root, cache.path(), &mapped, &[], 121);
        fs::write(root.join("sys/one/value.h"), "#define VALUE 4\n").unwrap();
        compare(root, cache.path(), &mapped, &[], 121);
    }
}

#[test]
fn implicit_pch_appearance_uses_compiler() {
    if common::skip_unless(common::tool_runs("gcc"), "gcc") {
        return;
    }
    let cache = TempDir::new().unwrap();
    let _daemon = common::DaemonGuard::new(kache_binary(), cache.path());
    let tree = TempDir::new().unwrap();
    let root = tree.path();
    fs::create_dir(root.join("inc")).unwrap();
    fs::write(root.join("unit.c"), "#include <value.h>\nint f(void) { return VALUE; }\n").unwrap();
    fs::write(root.join("inc/value.h"), "#define VALUE 1\n").unwrap();
    let args = ["gcc", "-Iinc", "-c", "unit.c", "-o", "unit.o"];
    compare(root, cache.path(), &args, &[], 123);
    compare(root, cache.path(), &args, &[], 123);
    let report = kache_report(cache.path());
    let event = report["all_events"].as_seq().unwrap().last().unwrap();
    assert_eq!(event["result"].as_str(), Some("local_hit"));
    fs::write(root.join("inc/value.h"), "#define VALUE 2\n").unwrap();
    let build = std::process::Command::new("gcc").current_dir(root)
        .args(["-x", "c-header", "inc/value.h", "-o", "inc/value.h.gch"]).output().unwrap();
    assert!(build.status.success(), "{}", String::from_utf8_lossy(&build.stderr));
    fs::write(root.join("inc/value.h"), "#define VALUE 1\n").unwrap();
    compare(root, cache.path(), &args, &[], 123);
    let events = fs::read_to_string(cache.path().join("events.jsonl")).unwrap();
    assert!(events.contains("possible precompiled header"));
}

#[test]
fn absolute_include_without_search_directories_hits_and_invalidates() {
    for compiler in ["gcc", "clang"] {
        if common::skip_unless(common::tool_runs(compiler), compiler) {
            continue;
        }
        let cache = TempDir::new().unwrap();
        let _daemon = common::DaemonGuard::new(kache_binary(), cache.path());
        let tree = TempDir::new().unwrap();
        let root = tree.path();
        let header = root.join("value.h");
        fs::write(&header, "#define VALUE 1\n").unwrap();
        fs::write(root.join("unit.c"), format!("#include \"{}\"\nint f(void) {{ return VALUE; }}\n", header.display())).unwrap();
        let args = [compiler, "-nostdinc", "-c", "unit.c", "-o", "unit.o"];
        compare(root, cache.path(), &args, &[], 127);
        compare(root, cache.path(), &args, &[], 127);
        let report = kache_report(cache.path());
        let event = report["all_events"].as_seq().and_then(|events| events.last())
            .unwrap_or_else(|| panic!("{compiler}: missing cache event"));
        assert_eq!(event["result"].as_str(), Some("local_hit"), "{compiler}");
        fs::write(&header, "#define VALUE 2\n").unwrap();
        compare(root, cache.path(), &args, &[], 127);
        let report = kache_report(cache.path());
        let event = report["all_events"].as_seq().unwrap().last().unwrap();
        assert_eq!(event["result"].as_str(), Some("miss"), "{compiler}");
    }
}
