##! Qualify Kache as the artifact provider of a released Forge, on a generated workspace.
##! Each case compares a build through Kache with a build that uses no cache: the executable, the exit status and the diagnostics.
##! Usage: xsh scripts/ci/forge_provider.xsh --forge FORGE_DIR --kache KACHE --work NEW_DIR

const UNITS = 24
const TOOLCHAIN = "nightly-2026-11-09"

type Setup = {work: Path, source: Path, forge: Path, backend: Path, kache: Path, target: Str, trusted: Str}
type Platform = {target: Str, backend: Str}
type Options = {package: Str, flags: Str, timed: Bool}
type Running = {child: ProcessHandle, target: Path, app: Path, log: Path}
type Built = {code: Int, digest: Str, diagnostics: List[Str], warnings: List[Str], restored: Int, compiled: Int, added: Int, whole_restored: Bool}
type Event = {crate_name: Str, result: Str}
enum Damage: Str { Flipped = "flipped", Truncated = "truncated", Missing = "missing" }

const SUMMARY = rx"^forge: ([0-9]+) units? from the store.*, ([0-9]+) compiled \(([0-9]+) added to the store\)$"
const APP: Options = {package: "app", flags: "", timed: false}
const NATIVE: Options = {package: "native", flags: "", timed: false}
const BUILD_SCRIPT = """
use std::{env, path::Path, process::Command};

fn run(command: &mut Command) {
    assert!(command.status().unwrap().success());
}

fn main() {
    let out = env::var("OUT_DIR").unwrap();
    let object = Path::new(&out).join("value.o");
    run(Command::new("cc").args(["-O2", "-c", "value.c", "-o"]).arg(&object));
    run(Command::new("ar").arg("crs").arg(Path::new(&out).join("libvalue.a")).arg(&object));
    println!("cargo:rustc-link-search=native={out}\ncargo:rustc-link-lib=static=value");
}
"""

pure unit_source(index: Int, factor: Int) -> Str {
  "pub fn value(input: &[u64]) -> u64 {\n    let unused = 1;\n    input.iter().map(|v| v.rotate_left("
    + f"{index}) * {factor}"
    + ").sum()\n}\n"
}

pure manifest(name: Str) -> Str {
  f"[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"
}

proc generate(source: Path) [fs, error] {
  let units = [f"unit{index}" for index in range(UNITS)]
  let crates = units + ["app", "broken", "native"]
  let members = [f"\"{name}\"" for name in crates].join(", ")
  for name in crates { (source / name / "src").mkdir() }
  (source / "Cargo.toml").write(f"[workspace]\nresolver = \"3\"\nmembers = [{members}]\n[profile.release]\nlto = \"fat\"\ncodegen-units = 1\n")
  for index in range(UNITS) {
    (source / f"unit{index}" / "Cargo.toml").write(manifest(f"unit{index}"))
    (source / f"unit{index}" / "src/lib.rs").write(unit_source(index, 1))
  }
  var dependencies = "[dependencies]\n"
  for name in units { dependencies += name + " = { path = \"../" + name + "\" }\n" }
  let sum = [f"{name}::value(&data)" for name in units].join(" + ")
  (source / "app/Cargo.toml").write(manifest("app") + dependencies)
  (source / "app/src/main.rs").write("fn main() {\n    let data: Vec<u64> = (0..100).collect();\n    println!(\"{}\", " + sum + ");\n}\n")
  (source / "broken/Cargo.toml").write(manifest("broken"))
  (source / "broken/src/lib.rs").write("pub fn broken() -> u32 {\n    \"text\"\n}\n")
  (source / "native/Cargo.toml").write(manifest("native"))
  (source / "native/build.rs").write(BUILD_SCRIPT)
  (source / "native/value.c").write("#include \"value.h\"\nint value(void) { return VALUE; }\n")
  (source / "native/value.h").write("#define VALUE 1\n")
  (source / "native/src/main.rs").write("unsafe extern \"C\" { fn value() -> i32; }\nfn main() {\n    println!(\"{}\", unsafe { value() });\n}\n")
}

## The target Forge releases for this host, and the name of its rustc backend.
proc host() [env, error] -> Result[Platform, Error] {
  let uname = system.uname()?
  let arch = if uname.machine == "arm64" { "aarch64" } else { uname.machine }
  if uname.sysname == "Darwin" { return Ok({target: f"{arch}-apple-darwin", backend: "librustc_codegen_forge.dylib"}) }
  Ok({target: f"{arch}-unknown-linux-musl", backend: "librustc_codegen_forge.so"})
}

## Start one release build in an empty target directory. Forge's own store is new for each build, so only Kache can supply a unit.
proc launch(setup: Setup, name: Str, cache: Path?, options: Options) [fs, process, env, error] -> Result[Running, Error] {
  let target = setup.work / "targets" / name
  target.remove(missing_ok: true)
  target.mkdir()
  let log = target / "build.log"
  let environment = {
    CARGO_TARGET_DIR: f"{target}",
    CARGO_BUILD_RUSTC_WRAPPER: "",
    CARGO_INCREMENTAL: "0",
    CARGO_TERM_COLOR: "never",
    FORGE_BACKEND: f"{setup.backend}",
    FORGE_HOME: f"{setup.work}/home",
    FORGE_NO_LLVM_FALLBACK: "1",
    FORGE_STORE: f"{target}/forge-store",
    FORGE_STORE_INCREMENTAL: "0",
    FORGE_TIME: if options.timed { "1" } else { "0" },
    RUSTC_WRAPPER: "",
    RUSTFLAGS: options.flags,
    RUSTUP_TOOLCHAIN: TOOLCHAIN,
    TMPDIR: f"{setup.work}/tmp",
    FORGE_ARTIFACT_PROVIDER: if cache == null { "" } else { f"{setup.kache}" },
    KACHE_CACHE_DIR: f"{cache ?? setup.work}",
    KACHE_TRUSTED_BACKENDS: setup.trusted,
  }
  let argv: NonEmpty[Str] = [f"{setup.forge}/bin/forge", "build", "--release", "--offline", "--target", setup.target, "-p", options.package]
  let child = spawn process.command_argv(argv[0], argv, cwd: setup.source, env: environment, stdout: log, stderr: log)?
  Ok({child: child, target: target, app: target / setup.target / "release" / options.package, log: log})
}

## Paragraphs of compiler output in a stable order. Cargo prints units as they finish, and Forge's own lines differ with the cache.
pure paragraphs(text: Str) -> List[Str] {
  let kept = [line for line in text.lines() if !rx"^(forge:| +(Compiling|Finished|Blocking) |warning: .unit[0-9]+. \(lib\) generated )".matches(line)]
  [block.trim() for block in kept.join("\n").split("\n\n") if block.trim() != ""] |> sort()
}

proc finish(build: Running) [fs, process, error] -> Result[Built, Error] {
  let ended = process.wait_timeout([build.child], 120s)?
  fail f"{build.target} did not finish" when ended == null
  let text = build.log.read_text()?
  let summaries = [line for line in text.lines() if SUMMARY.matches(line)]
  let counts = if summaries.is_empty() { [0, 0, 0] } else { [number as Int for number in SUMMARY.captures(summaries[0])[1..]] }
  let digest = if build.app.exists() { hash.digest_file(build.app, "blake3")?.hex() } else { "" }
  Ok({
    code: ended.status.exit_code()?,
    digest: digest,
    diagnostics: paragraphs(text),
    warnings: [line for line in text.lines() if line.starts_with("forge: warning:")],
    restored: counts[0],
    compiled: counts[1],
    added: counts[2],
    whole_restored: "whole program from the store" in text,
  })
}

proc build(setup: Setup, name: Str, cache: Path?, options: Options) [fs, process, env, error] -> Result[Built, Error] {
  let built = finish(launch(setup, name, cache, options)?)?
  Ok(built)
}

## The parts of a build that a cache may not change.
pure agrees(label: Str, built: Built, reference: Built) -> Result[Unit, Error] {
  fail f"{label}: exit {built.code}, without a cache {reference.code}" unless built.code == reference.code
  fail f"{label}: a different executable" unless built.digest == reference.digest
  fail f"{label}: different diagnostics\n{built.diagnostics.join("\n\n")}" unless built.diagnostics == reference.diagnostics
  Ok(())
}

pure counts(label: Str, built: Built, restored: Int, compiled: Int) -> Result[Unit, Error] {
  fail f"{label}: {built.restored} restored and {built.compiled} compiled, expected {restored} and {compiled}" unless built.restored == restored and built.compiled == compiled
  fail f"{label}: {built.warnings[0]}" unless built.warnings.is_empty()
  Ok(())
}

## What Kache did with each C compile of the store, oldest first.
proc objects(cache: Path) [fs, error] -> Result[List[Str], Error] {
  let events = [json.decode(line)?.require(Event)? for line in (cache / "events.jsonl").read_lines()?]
  Ok([event.result for event in events if event.crate_name == "value.c"])
}

## Remove a cache that a build used. Its daemon would write to the directory while it goes away.
proc discard(setup: Setup, cache: Path) [fs, process, env, error] {
  return unless cache.exists()
  env ({KACHE_CACHE_DIR: f"{cache}"}) { run $setup.kache daemon stop }?
  cache.remove()
}

proc damage(file: Path, kind: Damage) [fs, error] {
  if kind == Missing {
    file.remove()
    return
  }
  let data = file.read_bytes()?
  file.chmod(0o644)
  if kind == Truncated {
    file.write(data[0..data.len() / 2])
    return
  }
  let at = data.len() / 2
  let flipped = bytes.from_ints([if data.byte_at(at) == 0 { 1 } else { 0 }])?
  file.write(bytes.concat([data[0..at], flipped, data[at + 1..data.len()]]))
}

cli main(forge: Path = p"", kache: Path = p"", work: Path = p"") [fs, process, env, time, error, io] {
  fail "usage: forge_provider.xsh --forge FORGE_DIR --kache KACHE --work NEW_DIR" when p"" in [forge, kache, work]
  fail f"{work} already exists" when work.exists()
  let source = work / "source"
  (work / "tmp").mkdir()
  generate(source)
  let platform = host()?
  # Forge loads only a plugin that root or its own user owns, in directories they own. A container mount has the host's owner.
  let scratch = fs.tempdir()?
  defer scratch.close()
  let installed = scratch.host_path()? / "forge"
  run cp "-R" $forge $installed
  let backend = installed / "lib" / platform.backend
  let setup: Setup = {
    work: work,
    source: source,
    forge: installed,
    backend: backend,
    kache: kache,
    target: platform.target,
    trusted: f"forge:blake3-{hash.digest_file(backend, "blake3")?.hex()},forge:llvm",
  }
  env ({RUSTUP_TOOLCHAIN: TOOLCHAIN}) { run cargo generate-lockfile "--offline" "--manifest-path" $source/Cargo.toml }?

  let total = UNITS + 1
  let reference = build(setup, "reference", null, APP)?
  fail f"the reference build failed\n{(work / "targets/reference/build.log").read_text()?}" unless reference.code == 0 and reference.digest != ""
  fail "the reference build did not warn for each unit" unless [block for block in reference.diagnostics if "unused variable" in block].len() == UNITS
  let cache = work / "cache"
  let filled = build(setup, "fill", cache, APP)?
  agrees("fill", filled, reference)
  counts("fill", filled, 0, total)
  let warm = build(setup, "warm", cache, APP)?
  agrees("warm", warm, reference)
  counts("warm", warm, total, 0)
  print f"restore: {total} of {total} units, same executable, same {reference.diagnostics.len()} warnings"

  let main = source / "app/src/main.rs"
  let program = main.read_text()?
  main.write(program + "// A comment changes the crate's key and no code.\n")
  # Forge's times mix with the diagnostics, so this build compares only its executable.
  let commented = build(setup, "comment", cache, {...APP, timed: true})?
  main.write(program)
  fail "comment: a different executable" unless commented.digest == reference.digest
  counts("comment", commented, total - 1, 1)
  fail "the whole program was optimized again" unless commented.whole_restored
  print "whole program: a new comment compiled one crate and restored the optimized program"

  let broken: Options = {...APP, package: "broken"}
  let error = build(setup, "broken-reference", null, broken)?
  fail "the broken crate compiled" when error.code == 0
  for attempt in range(2) {
    let failed = build(setup, f"broken-{attempt}", cache, broken)?
    agrees("failed crate", failed, error)
    fail "a failed crate was stored" unless failed.restored == 0 and failed.added == 0
  }
  print f"failed crate: exit {error.code} and the same errors twice, nothing stored"

  let objects_cache = work / "objects"
  let plain = build(setup, "native-reference", null, NATIVE)?
  fail "the crate with a C object did not compile" when plain.digest == ""
  # With GCC, Kache keys the environment, so a C object is reused only for the same target directory.
  for _ in range(2) { agrees("C object", build(setup, "native", objects_cache, NATIVE)?, plain) }
  (source / "native/value.h").write("#define VALUE 2\n")
  let header = build(setup, "native", objects_cache, NATIVE)?
  agrees("C header edit", header, build(setup, "native-edit-reference", null, NATIVE)?)
  fail "the header edit did not change the executable" when header.digest == plain.digest
  let found = objects(objects_cache)?
  fail f"C object: {found.join(", ")}" unless found == ["miss", "local_hit", "miss"]
  print "C object: compiled once, restored for the next build, compiled again after a header edit"

  let flagged: Options = {...APP, flags: "-Cdebuginfo=1"}
  let flags = build(setup, "flags", cache, flagged)?
  agrees("flag change", flags, build(setup, "flags-reference", null, flagged)?)
  counts("flag change", flags, 0, total)
  (source / "unit3/src/lib.rs").write(unit_source(3, 5))
  let edited = build(setup, "edit", cache, APP)?
  let edited_reference = build(setup, "edit-reference", null, APP)?
  (source / "unit3/src/lib.rs").write(unit_source(3, 1))
  agrees("edit", edited, edited_reference)
  counts("edit", edited, total - 2, 2)
  fail "the edit did not change the executable" when edited.digest == reference.digest
  let aged_at = time.monotonic()?
  print f"invalidation: a new flag reused nothing, an edited crate recompiled 2 of {total} units"

  let pristine = work / "pristine"
  let _ = build(setup, "pristine", pristine, APP)?
  let files = [entry.path.relative_to(pristine) for entry in fs.walk(pristine, gitignore: false, hidden: true)? if entry.kind == "file" and entry.size > 0]
  var cases = 0
  var recompiled = 0
  for file in files {
    for kind in [Flipped, Truncated, Missing] {
      let label = f"{kind} {file}"
      let hurt = work / "hurt"
      discard(setup, hurt)
      run cp "-a" $pristine $hurt
      damage(hurt / file, kind)
      let first = build(setup, "hurt", hurt, APP)?
      agrees(label, first, reference)
      fail f"{label}: {first.restored} restored and {first.compiled} compiled" unless first.restored + first.compiled == total
      let second = build(setup, "hurt", hurt, APP)?
      agrees(f"{label}, second build", second, reference)
      if second.restored != total { print f"  {label}: second build restored {second.restored}, {second.warnings.len()} warnings" }
      cases += 1
      if first.compiled > 0 { recompiled += 1 }
    }
  }
  print f"damage: {cases} cases over {files.len()} files, {recompiled} recompiled, every executable correct"

  for round in range(3) {
    let shared = work / f"shared-{round}"
    let builds = [launch(setup, f"shared-{round}-{index}", shared, APP)? for index in range(8)]
    for started in builds {
      let built = finish(started)?
      agrees("concurrent", built, reference)
      fail f"concurrent: {built.warnings[0]}" unless built.warnings.is_empty()
    }
    counts("after concurrent builds", build(setup, "shared-after", shared, APP)?, total, 0)
  }
  print "concurrent: 3 rounds of 8 builds filled one empty store, no warning, then a full restore"

  var killed = 0
  for step in range(40) {
    let cut = work / "cut"
    discard(setup, cut)
    let started = launch(setup, "cut", cut, APP)?
    if process.wait_timeout([started.child], step * 12ms)? == null {
      process.kill_group(started.child.pid, "KILL")
      killed += 1
      let _ = process.wait_timeout([started.child], 30s)?
    }
    let after = build(setup, "cut-after", cut, APP)?
    agrees(f"killed after {step * 12} ms", after, reference)
    counts("after a killed build", build(setup, "cut-again", cut, APP)?, total, 0)
  }
  print f"interrupted: {killed} builds killed, each next build correct and each store complete after it"

  # Kache keeps entries used in the last two minutes. Nothing has used this store since the edit case.
  while time.monotonic()? - aged_at < 130000000000 { time.sleep(1s) }
  var reused = 0
  for step in range(20) {
    let evicted = work / "evicted"
    discard(setup, evicted)
    run cp "-a" $cache $evicted
    let started = launch(setup, "evicted", evicted, APP)?
    time.sleep(step * 10ms)
    env ({KACHE_CACHE_DIR: f"{evicted}", KACHE_MAX_SIZE: "200KiB"}) { run.text $kache gc }?
    let built = finish(started)?
    agrees("eviction", built, reference)
    fail f"eviction: {built.warnings[0]}" unless built.warnings.is_empty()
    reused += built.restored
    # `kache gc` leaves a daemon running for the store.
    env ({KACHE_CACHE_DIR: f"{evicted}"}) { run.text $kache daemon stop }?
  }
  fail "nothing was evicted" when reused == 20 * total
  print f"eviction: kache gc ran during 20 builds, {reused} of {20 * total} units reused, every executable correct"
}
