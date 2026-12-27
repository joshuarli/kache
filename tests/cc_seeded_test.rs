#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::process::Command;

mod common;

#[derive(deser::Deserialize)]
struct Report { summary: Summary }

#[derive(deser::Deserialize)]
struct Summary { local_hits: u64 }

fn hits(bin: &Path, cache: &Path) -> u64 {
    let output = common::hermetic_command(bin, cache, Some(&cache.join("config.toml")))
        .args(["report", "--format", "json", "--since", "1h"])
        .output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let report: Report = deser_json::from_slice(&output.stdout).unwrap();
    report.summary.local_hits
}

fn write(root: &Path, path: &str, content: &str, stamp: &mut i64) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, content).unwrap();
    filetime::set_file_mtime(&path, filetime::FileTime::from_unix_time(*stamp, 0)).unwrap();
    *stamp += 1;
}

fn next_seed(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn compile(cc: &str, kache: Option<&Path>, root: &Path, cache: &Path, args: &[String], epoch: &str, include_env: &str) -> Vec<u8> {
    match fs::remove_file(root.join("unit.o")) {
        Ok(()) => (),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => panic!("remove previous object: {error}"),
    }
    let mut cmd = if let Some(binary) = kache {
        let mut cmd = common::hermetic_command(binary, cache, Some(&cache.join("config.toml")));
        cmd.arg(cc).env("KACHE_MIN_STORE_COMPILE_MS", "0");
        cmd
    } else {
        Command::new(cc)
    };
    let output = cmd.current_dir(root).args(args).args(["-c", "unit.c", "-o", "unit.o"])
        .env("CPATH", root.join(include_env))
        .env("C_INCLUDE_PATH", root.join("c_env"))
        .env("SOURCE_DATE_EPOCH", epoch)
        .env_remove("CPLUS_INCLUDE_PATH")
        .output().unwrap();
    assert!(output.status.success(), "{cc}: {}", String::from_utf8_lossy(&output.stderr));
    fs::read(root.join("unit.o")).unwrap()
}

fn exercise(cc: &str, seed: u32) {
    let scratch = tempfile::tempdir().unwrap();
    let cache = scratch.path().join("cache");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("config.toml"), "[cache]\n").unwrap();
    let bin = common::kache_binary();
    let _daemon = common::DaemonGuard::new(&bin, &cache);
    let mut stamp = 1_500_000_000 + i64::from(seed) * 100;
    let mut graph = ["zero", "one", "two"];
    let mut graph_seed = u64::from(seed);
    for i in (1..graph.len()).rev() {
        let j = (next_seed(&mut graph_seed) % (i as u64 + 1)) as usize;
        graph.swap(i, j);
    }
    for tree in ["a", "b"] {
        let root = scratch.path().join(tree);
        for (path, name, value) in [("quote/q.h", "QUOTE", 11), ("first/order.h", "ORDER", 13), ("second/order.h", "ORDER", 17), ("system/s.h", "SYSTEM", 19), ("after/a.h", "AFTER", 23), ("after/seeded_hidden.h", "HIDDEN", 59), ("env/e.h", "ENV", 29), ("env2/e.h", "ENV", 47), ("c_env/c.h", "C_ENV", 61), ("forced/f.h", "FORCED", 31), ("forced/macros.h", "IMACROS", 67), ("macro/m.h", "MACRO", 37), ("macro/other.h", "MACRO", 53), ("sysroot/include/seeded_sysroot.h", "SYSROOT", 71)] {
            write(&root, path, &format!("#define {name} {}\n", value + seed), &mut stamp);
        }
        write(&root, "next1/seeded_next.h", "#include_next <seeded_next.h>\n#define NEXT_FIRST 73\n", &mut stamp);
        write(&root, "next2/seeded_next.h", "#define NEXT_SECOND 79\n", &mut stamp);
        write(&root, "sysroot/usr/include/seeded_builtin.h", &format!("#define BUILTIN {}\n", 113 + seed), &mut stamp);
        let (graph_root, graph_first) = if seed % 3 == 1 {
            (format!("#include \"{}.h\"\n#include \"{}.h\"\n", graph[0], graph[1]), "#define GRAPH_FIRST 83\n".to_owned())
        } else {
            (format!("#include \"{}.h\"\n", graph[0]), format!("#include \"{}.h\"\n#define GRAPH_FIRST 83\n", graph[1]))
        };
        write(&root, "graph/root.h", &graph_root, &mut stamp);
        write(&root, &format!("graph/{}.h", graph[0]), &graph_first, &mut stamp);
        write(&root, &format!("graph/{}.h", graph[1]), &format!("#include \"{}.h\"\n#define GRAPH_SECOND 89\n", graph[2]), &mut stamp);
        write(&root, &format!("graph/{}.h", graph[2]), &format!("#define GRAPH_LEAF {}\n", 97 + seed), &mut stamp);
        write(&root, "unit.c", "#include \"q.h\"\n#include \"graph/root.h\"\n#include <order.h>\n#include <seeded_next.h>\n#include <s.h>\n#include <a.h>\n#include <seeded_hidden.h>\n#include <seeded_sysroot.h>\n#include <seeded_builtin.h>\n#include <e.h>\n#include <c.h>\n#include HEADER\nconst char *date = __DATE__;\nconst char *location = LOCATION;\nint f(void) { return QUOTE + ORDER + NEXT_FIRST + NEXT_SECOND + GRAPH_FIRST + GRAPH_SECOND + GRAPH_LEAF + SYSTEM + AFTER + HIDDEN + SYSROOT + BUILTIN + ENV + C_ENV + FORCED + IMACROS + MACRO + VALUE; }\n", &mut stamp);
    }
    let mut args: Vec<String> = ["-iquote", "quote", "-I", "first", "-I", "second", "-isystem", "system", "-idirafter", "after", "-include", "forced/f.h", "-I", "macro", "-DHEADER=\"m.h\"", "-DVALUE=41"].into_iter().map(String::from).collect();
    let a = scratch.path().join("a");
    let b = scratch.path().join("b");
    args.push(format!("-DLOCATION=\"{}\"", a.display()));
    args.push(format!("-ffile-prefix-map={}=/mapped", a.display()));
    args.extend(["-imacros".into(), "forced/macros.h".into()]);
    if cfg!(target_os = "macos") {
        args.extend(["-isystem".into(), "sysroot/include".into()]);
        args.extend(["-isystem".into(), "sysroot/usr/include".into()]);
    } else {
        args.extend([format!("--sysroot={}", a.join("sysroot").display()), "-I=/include".into()]);
    }
    args.extend(["-I".into(), "next1".into(), "-I".into(), "next2".into()]);
    let raw = compile(cc, None, &a, &cache, &args, "946684800", "env");
    let cold = compile(cc, Some(&bin), &a, &cache, &args, "946684800", "env");
    assert_eq!(cold, raw, "seed {seed} {cc} cold");
    let before_hit = hits(&bin, &cache);
    let warm = compile(cc, Some(&bin), &a, &cache, &args, "946684800", "env");
    assert_eq!(warm, raw, "seed {seed} {cc} warm");
    assert_eq!(hits(&bin, &cache), before_hit + 1, "seed {seed} {cc}");
    args[16] = format!("-DLOCATION=\"{}\"", b.display());
    args[17] = format!("-ffile-prefix-map={}=/mapped", b.display());
    if !cfg!(target_os = "macos") {
        args[20] = format!("--sysroot={}", b.join("sysroot").display());
    }
    let raw_b = compile(cc, None, &b, &cache, &args, "946684800", "env");
    assert_ne!(raw, raw_b, "{cc}: checkout path must change raw output");
    assert_eq!(compile(cc, Some(&bin), &b, &cache, &args, "946684800", "env"), raw_b);
    let before_hit = hits(&bin, &cache);
    assert_eq!(compile(cc, Some(&bin), &b, &cache, &args, "946684800", "env"), raw_b);
    assert_eq!(hits(&bin, &cache), before_hit + 1);
    write(&b, "system/seeded_hidden.h", &format!("#define HIDDEN {}\n", seed + 107), &mut stamp);
    let raw_b = check_transition(cc, &bin, &b, &cache, &args, "946684800", "env", &raw_b);
    write(&b, &format!("graph/{}.h", graph[2]), &format!("#define GRAPH_LEAF {}\n", 500 + seed), &mut stamp);
    let raw_b = check_transition(cc, &bin, &b, &cache, &args, "946684800", "env", &raw_b);
    write(&b, "next2/seeded_next.h", &format!("#define NEXT_SECOND {}\n", 600 + seed), &mut stamp);
    let raw_b = check_transition(cc, &bin, &b, &cache, &args, "946684800", "env", &raw_b);
    write(&b, "sysroot/include/seeded_sysroot.h", &format!("#define SYSROOT {}\n", 700 + seed), &mut stamp);
    let raw_b = check_transition(cc, &bin, &b, &cache, &args, "946684800", "env", &raw_b);
    write(&b, "sysroot/usr/include/seeded_builtin.h", &format!("#define BUILTIN {}\n", 800 + seed), &mut stamp);
    let raw_b = check_transition(cc, &bin, &b, &cache, &args, "946684800", "env", &raw_b);
    let mut headers = [("first/order.h", "ORDER"), ("quote/q.h", "QUOTE"), ("system/s.h", "SYSTEM"), ("after/a.h", "AFTER"), ("env/e.h", "ENV"), ("c_env/c.h", "C_ENV"), ("forced/f.h", "FORCED"), ("forced/macros.h", "IMACROS"), ("macro/m.h", "MACRO")];
    let mut state = u64::from(seed);
    for i in (1..headers.len()).rev() {
        let j = (next_seed(&mut state) % (i as u64 + 1)) as usize;
        headers.swap(i, j);
    }
    let mut changed_header = raw_b;
    for (path, name) in headers {
        write(&b, path, &format!("#define {name} {}\n", 1000 + next_seed(&mut state) % 1000), &mut stamp);
        changed_header = check_transition(cc, &bin, &b, &cache, &args, "946684800", "env", &changed_header);
    }
    args[15] = "-DVALUE=43".into();
    let changed_flag = check_transition(cc, &bin, &b, &cache, &args, "946684800", "env", &changed_header);
    args.swap(3, 5);
    let changed_order = check_transition(cc, &bin, &b, &cache, &args, "946684800", "env", &changed_flag);
    let changed_env = check_transition(cc, &bin, &b, &cache, &args, "946684800", "env2", &changed_order);
    let changed_clock = check_transition(cc, &bin, &b, &cache, &args, "978307200", "env2", &changed_env);
    args[14] = "-DHEADER=\"other.h\"".into();
    check_transition(cc, &bin, &b, &cache, &args, "978307200", "env2", &changed_clock);
}

fn check_transition(cc: &str, bin: &Path, root: &Path, cache: &Path, args: &[String], epoch: &str, include_env: &str, previous: &[u8]) -> Vec<u8> {
    let expected = compile(cc, None, root, cache, args, epoch, include_env);
    assert_ne!(expected, previous, "{cc}: transition must change raw output");
    assert!(compile(cc, Some(bin), root, cache, args, epoch, include_env) == expected, "{cc}: stale object in {}", root.display());
    let before_hit = hits(bin, cache);
    let warm = compile(cc, Some(bin), root, cache, args, epoch, include_env);
    assert_eq!(warm, expected);
    assert_eq!(hits(bin, cache), before_hit + 1, "{cc}: unchanged compile must hit");
    expected
}

#[test]
fn seeded_compiles_match_raw_compilers() {
    for cc in ["gcc", "clang"] {
        if common::skip_unless(common::tool_runs(cc), cc) { continue; }
        for seed in [1, 7, 29] { exercise(cc, seed); }
    }
}
