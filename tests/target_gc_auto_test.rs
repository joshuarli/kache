#![cfg(unix)]

mod common;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const LOG_LINE: &str = "   0.022028000s DEBUG prepare_target{force=false package_id=app v0.1.0 (/w/app) target=\"app\"}: cargo::compiler::fingerprint: fingerprint at: /w/target/debug/build/app/79e076832f50e6da/fingerprint/bin-app\n";

struct Project {
    _daemon: common::DaemonGuard,
    temp: tempfile::TempDir,
    kache: PathBuf,
}

impl Project {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("cache")).unwrap();
        fs::create_dir_all(root.join("shims")).unwrap();
        let kache = common::kache_binary();
        std::os::unix::fs::symlink(&kache, root.join("shims/cargo")).unwrap();
        let project = Self { _daemon: common::DaemonGuard::new(&kache, root.join("cache")), temp, kache };
        project.write("kache.toml", "");
        project.write("ws/Cargo.toml", "[workspace]\nmembers = [\"app\", \"dep\", \"runner\"]\nresolver = \"2\"\n");
        project.write("ws/app/Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ndep = { path = \"../dep\" }\n");
        project.write("ws/app/src/main.rs", APP);
        project.write("ws/dep/Cargo.toml", &dep_manifest("0.1.0"));
        project.write("ws/dep/src/lib.rs", "pub fn value() -> u32 {\n    1\n}\n");
        project.write("ws/runner/Cargo.toml", "[package]\nname = \"runner\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
        project.write("ws/runner/src/main.rs", RUNNER);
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

    fn target(&self) -> PathBuf {
        self.root().join("target")
    }

    fn profile(&self) -> PathBuf {
        self.target().join("debug")
    }

    fn cache(&self) -> PathBuf {
        self.root().join("cache")
    }

    fn path_with(&self, cargo_dir: &Path) -> OsString {
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        let front = [self.root().join("shims"), cargo_dir.to_path_buf()];
        std::env::join_paths(front.into_iter().chain(std::env::split_paths(&inherited))).unwrap()
    }

    fn command(&self, program: impl AsRef<std::ffi::OsStr>, auto: Option<bool>) -> Command {
        let mut command = common::hermetic_command(program, &self.cache(), Some(&self.root().join("kache.toml")));
        command
            .current_dir(self.root().join("ws"))
            .env("PATH", self.path_with(Path::new(env!("CARGO")).parent().unwrap()))
            .env("RUSTC_WRAPPER", &self.kache)
            .env("CARGO_TARGET_DIR", self.target())
            .env("CARGO_TERM_COLOR", "never")
            .env("CARGO_INCREMENTAL", "1")
            .env_remove("CARGO")
            .env_remove("CARGO_BUILD_BUILD_DIR")
            .env_remove("CARGO_LOG")
            .env_remove("KACHE_CARGO_GC_NESTED")
            .env_remove("KACHE_REAL_CARGO")
            .env_remove("KACHE_CARGO_GC_TEST_FAULT");
        match auto {
            Some(true) => command.env("KACHE_CARGO_GC", "1"),
            Some(false) => command.env("KACHE_CARGO_GC", "0"),
            None => command.env_remove("KACHE_CARGO_GC"),
        };
        command
    }

    fn shim(&self, auto: Option<bool>, args: &[&str]) -> Command {
        let mut command = self.command(self.root().join("shims/cargo"), auto);
        command.args(args);
        command
    }

    fn cargo(&self, auto: Option<bool>, args: &[&str]) -> Output {
        bounded(self.shim(auto, args).arg("--offline"))
    }

    fn real_cargo(&self, args: &[&str]) -> Output {
        bounded(self.command(env!("CARGO"), None).args(args).arg("--offline"))
    }

    fn units(&self, target: &Path, package: &str) -> BTreeSet<String> {
        fs::read_dir(target.join("debug/build").join(package)).into_iter().flatten().flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).filter(|name| is_hash(name)).collect()
    }

    fn dep_hits(&self) -> usize {
        let events = fs::read_to_string(self.cache().join("events.jsonl")).unwrap_or_default();
        events.lines().filter_map(|line| deser_json::from_str::<deser_value::Value>(line).ok()).filter(|event| event["crate_name"] == "dep" && event["result"] == "local_hit").count()
    }

    fn fake_cargo(&self) -> PathBuf {
        let dir = self.root().join("fake");
        let script = format!(
            "#!/bin/sh\nprintf 'CARGO_LOG=%s|%s NESTED=%s|%s ARGS=%s\\n' \"${{CARGO_LOG+set}}\" \"${{CARGO_LOG-}}\" \"${{KACHE_CARGO_GC_NESTED+set}}\" \"${{KACHE_CARGO_GC_NESTED-}}\" \"$*\" >> '{record}'\nprintf 'out \\000\\377\\n'\nprintf '%s' '{log}' >&2\nprintf '\\033[1m\\033[92m   Compiling\\033[0m app\\n\\377\\376 tail' >&2\nexit 7\n",
            record = self.root().join("fake-record").display(),
            log = LOG_LINE,
        );
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("cargo"), script).unwrap();
        fs::set_permissions(dir.join("cargo"), fs::Permissions::from_mode(0o755)).unwrap();
        dir
    }

    fn fake_records(&self) -> Vec<String> {
        let records = fs::read_to_string(self.root().join("fake-record")).unwrap_or_default();
        fs::remove_file(self.root().join("fake-record")).ok();
        records.lines().map(str::to_owned).collect()
    }
}

const APP: &str = "use std::io::Write;\nfn main() {\n    match std::env::args().nth(1).as_deref() {\n        Some(\"exit3\") => std::process::exit(3),\n        Some(\"term\") => {\n            let _ = std::process::Command::new(\"sh\").arg(\"-c\").arg(format!(\"kill -TERM {}\", std::process::id())).status();\n            std::thread::sleep(std::time::Duration::from_secs(30));\n        }\n        _ => {}\n    }\n    std::io::stdout().write_all(b\"known \\x00\\xff bytes\\n\").unwrap();\n    print!(\"{} without a newline\", dep::value());\n    eprintln!(\"app wrote to stderr\");\n}\n";

const RUNNER: &str = "fn main() {\n    let status = std::process::Command::new(\"cargo\").args([\"build\", \"--offline\", \"-p\", \"app\"]).status().unwrap();\n    assert!(status.success());\n    let units = std::fs::read_dir(std::path::Path::new(&std::env::var(\"CARGO_TARGET_DIR\").unwrap()).join(\"debug/build/dep\")).unwrap().count();\n    println!(\"dep units while the outer cargo ran: {units}\");\n}\n";

const NEST_BUILD: &str = "fn main() {\n    let inner = std::env::var(\"NEST_INNER\").unwrap();\n    let output = std::process::Command::new(\"cargo\").args([\"build\", \"--offline\", \"--manifest-path\", &format!(\"{inner}/Cargo.toml\"), \"--target-dir\", &std::env::var(\"NEST_TARGET\").unwrap()]).output().unwrap();\n    std::fs::write(std::env::var(\"NEST_LOG\").unwrap(), &output.stderr).unwrap();\n    assert!(output.status.success(), \"{}\", String::from_utf8_lossy(&output.stderr));\n    println!(\"cargo:rerun-if-changed=build.rs\");\n}\n";

fn dep_manifest(version: &str) -> String {
    format!("[package]\nname = \"dep\"\nversion = \"{version}\"\nedition = \"2021\"\n")
}

fn inner_manifest(version: &str) -> String {
    format!("[package]\nname = \"inner\"\nversion = \"{version}\"\nedition = \"2021\"\n\n[workspace]\n")
}

fn is_hash(name: &str) -> bool {
    name.len() == 16 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

fn bounded(command: &mut Command) -> Output {
    let out = tempfile::tempdir().unwrap();
    let (stdout, stderr) = (out.path().join("stdout"), out.path().join("stderr"));
    command.process_group(0).stdin(Stdio::null()).stdout(fs::File::create(&stdout).unwrap()).stderr(fs::File::create(&stderr).unwrap());
    let mut child = command.spawn().unwrap();
    let timeout = Duration::from_secs(240);
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            // SAFETY: the child is not reaped yet, so its pid still names its process group.
            unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
            child.wait().unwrap();
            panic!("still running after {timeout:?}, killed its process group. stderr:\n{}", fs::read_to_string(&stderr).unwrap_or_default());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Output { status, stdout: fs::read(&stdout).unwrap(), stderr: fs::read(&stderr).unwrap() }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn ok(output: Output) -> Output {
    assert!(output.status.success(), "failed: {}\n{}\n{}", output.status, text(&output.stdout), text(&output.stderr));
    output
}

fn warnings(output: &Output) -> Vec<String> {
    text(&output.stderr).lines().filter(|line| line.starts_with("warning: kache cargo-gc:")).map(str::to_owned).collect()
}

fn lines_of(stderr: &[u8]) -> Vec<String> {
    text(stderr).lines().filter(|line| line.trim_start() != "Blocking waiting for file lock on package cache").map(str::to_owned).collect()
}

fn cargo_part(stderr: &[u8]) -> String {
    let text = text(stderr);
    let cargo: Vec<&str> = text.lines().filter(|line| !line.starts_with("warning: kache cargo-gc:")).collect();
    without_timing(format!("{}\n", cargo.join("\n")).as_bytes())
}

fn without_timing(stderr: &[u8]) -> String {
    lines_of(stderr).iter().map(|line| match line.split_once(" target(s) in ") {
        Some((head, _)) => format!("{head} target(s) in <time>"),
        None => line.clone(),
    }).collect::<Vec<_>>().join("\n")
}

#[test]
fn plain_cargo_build_through_the_shim_collects_an_outdated_dependency_and_the_revert_is_a_kache_hit() {
    let project = Project::new();
    ok(project.cargo(None, &["build"]));
    let target = project.target();
    let (old_dep, old_app) = (project.units(&target, "dep"), project.units(&target, "app"));
    assert_eq!((old_dep.len(), old_app.len()), (1, 1), "{old_dep:?} {old_app:?}");
    assert!(project.profile().join(".kache-gc/state.json").is_file());

    project.write("ws/dep/Cargo.toml", &dep_manifest("0.2.0"));
    let bumped = ok(project.cargo(None, &["build"]));
    let stderr = text(&bumped.stderr);
    assert!(stderr.contains("Compiling dep v0.2.0"), "{stderr}");
    let collected: Vec<&str> = stderr.lines().filter(|line| line.contains("Collected")).collect();
    assert_eq!(collected.len(), 1, "{stderr}");
    assert!(collected[0].trim_start().starts_with("Collected 2 stale units") && collected[0].ends_with("target/debug"), "{stderr}");
    assert!(!stderr.contains("fingerprint at:") && warnings(&bumped).is_empty(), "{stderr}");
    let (new_dep, new_app) = (project.units(&target, "dep"), project.units(&target, "app"));
    assert!(new_dep.len() == 1 && new_dep.is_disjoint(&old_dep), "the 0.1.0 unit of dep is still there: {new_dep:?}");
    assert!(new_app.len() == 1 && new_app.is_disjoint(&old_app), "the app unit built on dep 0.1.0 is still there: {new_app:?}");

    let hits = project.dep_hits();
    project.write("ws/dep/Cargo.toml", &dep_manifest("0.1.0"));
    let reverted = ok(project.cargo(None, &["build"]));
    assert!(text(&reverted.stderr).contains("Compiling dep v0.1.0"), "{}", text(&reverted.stderr));
    assert_eq!(project.units(&target, "dep"), old_dep, "{}", text(&reverted.stderr));
    assert_eq!(project.units(&target, "app"), old_app, "{}", text(&reverted.stderr));
    assert!(project.dep_hits() > hits, "dep 0.1.0 was not restored from the kache cache");
}

#[test]
fn with_auto_off_cargo_sees_its_own_environment_and_its_output_is_untouched() {
    let project = Project::new();
    let fake = project.fake_cargo();
    let direct = bounded(project.command(fake.join("cargo"), None).args(["build", "--offline"]));
    assert_eq!(direct.status.code(), Some(7));
    assert!(text(&direct.stderr).contains("fingerprint at:"));
    let direct_record = project.fake_records();
    assert_eq!(direct_record, ["CARGO_LOG=| NESTED=| ARGS=build --offline"]);
    for (config, auto) in [("", Some(false)), ("[cargo_gc]\nauto = false\n", None), ("[cargo_gc]\nauto = true\n", Some(false))] {
        project.write("kache.toml", config);
        let mut shim = project.shim(auto, &["build", "--offline"]);
        shim.env("PATH", project.path_with(&fake));
        let through = bounded(&mut shim);
        assert_eq!((through.status.code(), &through.stdout, &through.stderr), (direct.status.code(), &direct.stdout, &direct.stderr), "{config:?} {auto:?}: {}", text(&through.stderr));
        assert_eq!(project.fake_records(), direct_record, "{config:?} {auto:?}");
    }

    project.write("kache.toml", "[cargo_gc]\nauto = false\n");
    ok(project.cargo(None, &["build"]));
    let through = ok(project.cargo(None, &["build"]));
    let plain = ok(project.real_cargo(&["build"]));
    assert_eq!(without_timing(&through.stderr), without_timing(&plain.stderr));
    assert!(!project.profile().join(".kache-gc").exists(), "auto off wrote collector state");
}

#[test]
fn with_auto_on_stdout_of_cargo_run_and_of_json_messages_is_byte_identical() {
    let project = Project::new();
    ok(project.cargo(Some(true), &["build"]));
    let expected = b"known \x00\xff bytes\n1 without a newline";
    let plain = ok(project.real_cargo(&["run", "-q", "-p", "app"]));
    assert_eq!(plain.stdout, expected);
    assert!(text(&plain.stderr).ends_with("app wrote to stderr\n"), "{}", text(&plain.stderr));
    for auto in [Some(false), Some(true)] {
        let run = ok(project.cargo(auto, &["run", "-q", "-p", "app"]));
        assert_eq!(run.stdout, expected, "{auto:?}");
        assert_eq!(text(&run.stderr), text(&plain.stderr), "{auto:?}: stderr differs from plain Cargo's");
    }
    let off = ok(project.cargo(Some(false), &["build", "--message-format", "json"]));
    let on = ok(project.cargo(Some(true), &["build", "--message-format", "json"]));
    assert!(text(&off.stdout).contains("\"reason\":\"build-finished\""), "{}", text(&off.stdout));
    assert_eq!(text(&on.stdout), text(&off.stdout));
    assert_eq!(without_timing(&on.stderr), without_timing(&off.stderr));
}

#[test]
fn with_auto_on_exit_codes_and_signals_are_cargos() {
    let project = Project::new();
    ok(project.cargo(Some(true), &["build"]));
    for auto in [Some(false), Some(true)] {
        let exit3 = project.cargo(auto, &["run", "-q", "-p", "app", "--", "exit3"]);
        assert_eq!(exit3.status.code(), Some(3), "{auto:?}: {}", text(&exit3.stderr));
        let term = project.cargo(auto, &["run", "-q", "-p", "app", "--", "term"]);
        assert_eq!(term.status.signal(), Some(libc::SIGTERM), "{auto:?}: {} {}", term.status, text(&term.stderr));
    }
    project.write("ws/dep/src/lib.rs", "pub fn value() -> u32 {\n    not valid rust\n}\n");
    common::settle_writes(&[&project.root().join("ws")]);
    let off = project.cargo(Some(false), &["build"]);
    let on = project.cargo(Some(true), &["build"]);
    assert_eq!(off.status.code(), Some(101), "{}", text(&off.stderr));
    assert_eq!(on.status.code(), Some(101), "{}", text(&on.stderr));
    assert!(text(&on.stderr).contains("error") && warnings(&on).is_empty() && !text(&on.stderr).contains("fingerprint at:"), "{}", text(&on.stderr));
}

#[derive(Debug, Clone, Copy)]
enum Breakage {
    FileInPlace,
    ReadOnly,
}

impl Breakage {
    fn apply(self, gc_dir: &Path) {
        match self {
            Breakage::FileInPlace => {
                fs::remove_dir_all(gc_dir).unwrap();
                fs::write(gc_dir, b"").unwrap();
            }
            Breakage::ReadOnly => fs::set_permissions(gc_dir, fs::Permissions::from_mode(0o500)).unwrap(),
        }
    }

    fn mend(self, gc_dir: &Path) {
        match self {
            Breakage::FileInPlace => {
                fs::remove_file(gc_dir).unwrap();
                fs::create_dir(gc_dir).unwrap();
            }
            Breakage::ReadOnly => fs::set_permissions(gc_dir, fs::Permissions::from_mode(0o755)).unwrap(),
        }
    }
}

#[test]
fn a_collector_that_cannot_write_its_state_warns_once_and_keeps_cargos_success() {
    let project = Project::new();
    ok(project.cargo(Some(true), &["build"]));
    let plain = without_timing(&ok(project.real_cargo(&["build"])).stderr);
    let gc_dir = project.profile().join(".kache-gc");
    let mut cases = vec![Breakage::FileInPlace];
    if !common::running_as_root() {
        cases.push(Breakage::ReadOnly);
    }
    for name in cases {
        name.apply(&gc_dir);
        let run = project.cargo(Some(true), &["build"]);
        name.mend(&gc_dir);
        assert_eq!(run.status.code(), Some(0), "{name:?}: {}", text(&run.stderr));
        let lines = lines_of(&run.stderr);
        let warned = warnings(&run);
        assert_eq!(warned.len(), 1, "{name:?}: {lines:?}");
        assert_eq!(cargo_part(&run.stderr), plain, "{name:?}: Cargo's output plus one warning: {lines:?}");
        assert!(plain.lines().last().is_some_and(|line| line.trim_start().starts_with("Finished")), "{plain}");
    }
    let mended = ok(project.cargo(Some(true), &["build"]));
    assert!(warnings(&mended).is_empty(), "{}", text(&mended.stderr));
}

#[test]
fn a_cargo_nested_in_a_build_script_or_a_program_never_collects_while_the_outer_one_runs() {
    let project = Project::new();
    ok(project.cargo(Some(true), &["build"]));
    project.write("ws/dep/Cargo.toml", &dep_manifest("0.2.0"));
    let run = ok(project.cargo(Some(true), &["run", "-q", "-p", "runner"]));
    assert_eq!(text(&run.stdout), "dep units while the outer cargo ran: 2\n", "{}", text(&run.stderr));
    let stderr = text(&run.stderr);
    assert!(!stderr.contains("fingerprint at:") && warnings(&run).is_empty(), "{stderr}");
    assert!(stderr.lines().any(|line| line.trim_start().starts_with("Collected 2 stale units")), "{stderr}");
    let target = project.target();
    assert_eq!((project.units(&target, "dep").len(), project.units(&target, "app").len()), (1, 1));

    let inner = project.root().join("inner");
    let inner_target = project.root().join("inner-target");
    project.write("inner/Cargo.toml", &inner_manifest("0.1.0"));
    project.write("inner/src/lib.rs", "pub fn inner() {}\n");
    project.write("ws/nest/Cargo.toml", "[package]\nname = \"nest\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    project.write("ws/nest/src/lib.rs", "");
    project.write("ws/nest/build.rs", NEST_BUILD);
    project.write("ws/Cargo.toml", "[workspace]\nmembers = [\"app\", \"dep\", \"runner\", \"nest\"]\nresolver = \"2\"\n");
    common::settle_writes(&[&project.root().join("ws"), &inner]);
    ok(bounded(project.shim(Some(true), &["build", "--offline", "--manifest-path"]).arg(inner.join("Cargo.toml")).arg("--target-dir").arg(&inner_target)));
    let inner_state = fs::read(inner_target.join("debug/.kache-gc/state.json")).unwrap();
    project.write("inner/Cargo.toml", &inner_manifest("0.2.0"));
    let nest_log = project.root().join("nest-log");
    let mut outer = project.shim(Some(true), &["build", "--offline", "-p", "nest"]);
    outer.env("NEST_INNER", &inner).env("NEST_TARGET", &inner_target).env("NEST_LOG", &nest_log);
    ok(bounded(&mut outer));
    let nested = fs::read_to_string(&nest_log).unwrap();
    assert!(nested.contains("Compiling inner v0.2.0") && !nested.contains("fingerprint at:"), "{nested}");
    assert_eq!(project.units(&inner_target, "inner").len(), 2, "the nested cargo collected: {nested}");
    assert_eq!(fs::read(inner_target.join("debug/.kache-gc/state.json")).unwrap(), inner_state, "the nested cargo observed");
    ok(bounded(project.shim(Some(true), &["build", "--offline", "--manifest-path"]).arg(inner.join("Cargo.toml")).arg("--target-dir").arg(&inner_target)));
    assert_eq!(project.units(&inner_target, "inner").len(), 1);
}

#[test]
fn with_auto_on_commands_that_build_nothing_pass_through_untouched() {
    let project = Project::new();
    let fake = project.fake_cargo();
    for args in [&["metadata", "--format-version", "1"][..], &["fmt"], &["--version"], &["install", "ripgrep"], &["publish"], &["xtask", "build"], &["build", "--help"], &["--list"]] {
        let direct = bounded(project.command(fake.join("cargo"), None).args(args));
        let direct_record = project.fake_records();
        let mut shim = project.shim(Some(true), args);
        shim.env("PATH", project.path_with(&fake));
        let through = bounded(&mut shim);
        assert_eq!((through.status.code(), &through.stdout, &through.stderr), (direct.status.code(), &direct.stdout, &direct.stderr), "{args:?}");
        assert_eq!(project.fake_records(), direct_record, "{args:?}");
    }
    let mut observed = project.shim(Some(true), &["build", "--offline"]);
    observed.env("PATH", project.path_with(&fake));
    let observed = bounded(&mut observed);
    assert_eq!(observed.status.code(), Some(7));
    assert!(!text(&observed.stderr).contains("fingerprint at:"), "{}", text(&observed.stderr));
    let record = project.fake_records();
    assert!(record.len() == 1 && record[0].starts_with("CARGO_LOG=set|cargo::") && record[0].contains("NESTED=set|"), "{record:?}");
    for (args, observed) in [(&["cargo", "--", "build", "--offline"][..], true), (&["cargo", "--", "metadata"], false)] {
        let mut proxy = project.command(&project.kache, Some(true));
        proxy.args(args).env("KACHE_REAL_CARGO", fake.join("cargo"));
        let run = bounded(&mut proxy);
        assert_eq!(run.status.code(), Some(7), "{args:?}");
        assert_eq!(text(&run.stderr).contains("fingerprint at:"), !observed, "{args:?}: {}", text(&run.stderr));
        let record = project.fake_records();
        assert_eq!(record.len(), 1, "{args:?}");
        assert_eq!(record[0].starts_with("CARGO_LOG=set|"), observed, "{args:?}: {record:?}");
    }

    let through = ok(project.cargo(Some(true), &["metadata", "--format-version", "1"]));
    let plain = ok(project.real_cargo(&["metadata", "--format-version", "1"]));
    assert_eq!((&through.stdout, &through.stderr), (&plain.stdout, &plain.stderr));
    assert!(!project.target().exists(), "cargo metadata through the shim wrote to the build directory");
}

#[test]
fn a_profile_another_cargo_holds_is_skipped_quietly_within_a_second() {
    let project = Project::new();
    ok(project.cargo(Some(true), &["build"]));
    project.write("ws/dep/Cargo.toml", &dep_manifest("0.2.0"));
    ok(project.cargo(Some(false), &["build"]));
    let target = project.target();
    assert_eq!(project.units(&target, "dep").len(), 2);
    let ws = project.root().join("ws");
    let newest = |package: &str| {
        let dir = target.join("debug/build").join(package);
        project.units(&target, package).into_iter().max_by_key(|hash| fs::metadata(dir.join(hash).join("fingerprint/invoked.timestamp")).unwrap().modified().unwrap()).unwrap()
    };
    let line = |package: &str, version: &str, hash: &str, kind: &str| format!("   0.1s DEBUG prepare_target{{force=false package_id={package} v{version} ({}) target=\"{package}\"}}: cargo::compiler::fingerprint: fingerprint at: {}\n", ws.join(package).display(), target.join("debug/build").join(package).join(hash).join("fingerprint").join(format!("{kind}-{package}")).display());
    let log = format!("{}{}", line("dep", "0.2.0", &newest("dep"), "lib"), line("app", "0.1.0", &newest("app"), "bin"));
    let fake = project.root().join("busy");
    fs::create_dir_all(&fake).unwrap();
    fs::write(project.root().join("busy-log"), log).unwrap();
    fs::write(fake.join("cargo"), format!("#!/bin/sh\ncat '{}' >&2\necho '    Finished' >&2\n", project.root().join("busy-log").display())).unwrap();
    fs::set_permissions(fake.join("cargo"), fs::Permissions::from_mode(0o755)).unwrap();

    let held = fs::File::options().read(true).write(true).open(target.join("debug/.cargo-build-lock")).unwrap();
    held.lock().unwrap();
    let mut busy = project.shim(Some(true), &["build", "--offline"]);
    busy.env("PATH", project.path_with(&fake));
    let started = Instant::now();
    let skipped = ok(bounded(&mut busy));
    let waited = started.elapsed();
    drop(held);
    assert_eq!(text(&skipped.stderr), "    Finished\n", "a busy profile is skipped without a word");
    assert!(waited >= Duration::from_secs(1) && waited < Duration::from_secs(8), "{waited:?}");
    assert_eq!(project.units(&target, "dep").len(), 2, "nothing is removed while Cargo holds the profile");

    let collected = ok(project.cargo(Some(true), &["build"]));
    assert!(text(&collected.stderr).lines().any(|line| line.trim_start().starts_with("Collected 2 stale units")), "{}", text(&collected.stderr));
    assert_eq!(project.units(&target, "dep").len(), 1);
}

#[test]
fn a_config_that_exists_but_cannot_be_read_turns_collection_off_through_the_shim() {
    let project = Project::new();
    ok(project.cargo(Some(false), &["build"]));
    let plain = without_timing(&ok(project.real_cargo(&["build"])).stderr);
    let state = project.profile().join(".kache-gc/state.json");
    let unreadable = project.root().join("kache.toml.d");
    fs::create_dir(&unreadable).unwrap();
    for (case, config) in [
        ("an opt-out followed by a syntax error", Some("[cargo_gc]\nauto = false\n\n[broken\n")),
        ("a cargo_gc that is not a table", Some("cargo_gc = true\n")),
        ("a config path that cannot be read", None),
    ] {
        let mut shim = project.shim(None, &["build", "--offline"]);
        match config {
            Some(config) => project.write("kache.toml", config),
            None => {
                shim.env("KACHE_CONFIG", &unreadable);
            }
        }
        let run = ok(bounded(&mut shim));
        let warned = warnings(&run);
        assert_eq!(warned.len(), 1, "{case}: {}", text(&run.stderr));
        assert!(warned[0].ends_with("build-directory collection is off"), "{case}: {warned:?}");
        assert_eq!(cargo_part(&run.stderr), plain, "{case}");
        assert!(!state.exists(), "{case}: collected although the config could not be read");
    }
}
