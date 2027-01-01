##! Summarize the two release invocations, preserving the difference between Cargo artifacts and Freight tasks.
type Units = {version: Int, compiled: List[Str], scripts: List[Str], reused: List[Str]}
type Artifacts = {compiled: Int, fresh: Int}
enum Reason: Str {
  Artifact = "compiler-artifact",
  Diagnostic = "compiler-message",
  Script = "build-script-executed",
  Finished = "build-finished",
}
type Event = {reason: Reason}
type ArtifactEvent = {fresh: Bool}
type FinishEvent = {success: Bool}
type Compilation = {name: Str, start: Int}
type Counts = {crates: List[Str], scripts: Int}
type Timing = {name: Str, elapsed_us: Int}
type Executions = {crates: List[Str], scripts: Int, timings: List[Timing]}

## Traces retain sorted crate names with multiplicity, including nested compiler calls.
export pure equivalent(cargo: Counts, freight: Counts) -> Bool {
  cargo.scripts == freight.scripts and cargo.crates == freight.crates
}

## Static Linux release profiles, from GNU readelf -W -hld.
export enum Profile: Str {
  X86Pie = "x86_64 static PIE",
  ArmPie = "aarch64 static PIE",
  ArmExec = "aarch64 static EXEC",
}

## Reject incomplete reports and require the static protections of the corresponding Cargo target.
export pure protections(headers: Str) -> Result[Profile, Error] {
  fail "expected a static executable" when "INTERP" in headers or "(NEEDED)" in headers
  fail "missing RELRO" unless rx"(?m)^ +GNU_RELRO +".matches(headers)
  fail "executable or missing stack" unless rx"(?m)^ +GNU_STACK +(?:0x[0-9a-f]+ +){5}RW +".matches(headers)
  fail "writable executable segment" when rx"(?m)^ +LOAD .* RWE ".matches(headers)
  let arm = rx"(?m)^ +Machine: +AArch64$".matches(headers)
  return Ok(.ArmExec) when arm and rx"(?m)^ +Type: +EXEC ".matches(headers)
  fail "unexpected architecture" unless arm or rx"(?m)^ +Machine: +Advanced Micro Devices X86-64$".matches(headers)
  fail "unexpected executable type" unless rx"(?m)^ +Type: +DYN ".matches(headers)
  fail "missing immediate binding or PIE" unless rx"(?m)\(FLAGS_1\) +Flags: NOW PIE$".matches(headers)
  if arm { Ok(.ArmPie) } else { Ok(.X86Pie) }
}

## Compare the timed output with a second build from its pre-timing dependency snapshot.
export proc reproduced(timed: Path, replay: Path) -> Result[Str, Error] {
  let digest = hash.digest_file(timed, "sha256")?
  fail f"Freight replay differs for {timed}" unless digest == hash.digest_file(replay, "sha256")?
  digest.hex()
}

enum LauncherUnit: Str {
  Launcher = "kache_build_script_launcher",
  Personality = "kache_personality_probe",
}

## Kache's build.rs compiles the personality probe and the embedded launcher outside the unit graph.
export pure launcher_calls(calls: Counts) -> Result[Int, Error] {
  let nested: List[LauncherUnit] = collect {
    for name in calls.crates {
      if let Ok(unit) = name.require(LauncherUnit) { yield unit }
    }
  }
  return Ok(0) when nested.is_empty()
  fail "incomplete launcher compilation" unless calls.scripts > 0 and nested == [Launcher, Personality]
  nested.len()
}

## Count successful execve calls from the direct, unwrapped builder replay.
export pure executed(trace: Str, compiler: Str) -> Result[Executions, Error] {
  var scripts = 0
  fail "missing execution trace" when trace.trim() == ""
  var timings: List[Timing] = []
  var active: Map[Compilation] = {}
  var line_number = 0
  for line in trace.lines() {
    line_number += 1
    let words = line.words()
    fail f"trace line {line_number}: missing process or timestamp: {line}" unless words.len() >= 3 and rx"^[0-9]+$".matches(words[0]) and rx"^[0-9]{10}\.[0-9]{6}$".matches(words[1])
    let pid = words[0]
    let now = words[1].replace(".", with: "") as Int
    if pid in active {
      let call = active[pid]
      fail f"trace line {line_number}: incomplete compiler run for {call.name}: {line}" unless line.ends_with(" +++ exited with 0 +++") and now >= call.start
      timings += [{name: call.name, elapsed_us: now - call.start}]
      active = active.remove(pid)
      continue
    }
    continue when words[2] == "+++"
    let fields = line.split("\"")
    fail f"trace line {line_number}: incomplete execution trace: {line}" unless fields.len() >= 3 and fields[0].ends_with("execve(") and line.ends_with("= 0")
    let program = Path(fields[1])
    let name = program.name()
    fail f"trace line {line_number}: unexpected cache wrapper in direct build: {line}" when name in ["kache", "kache-engine", "sccache", "ccache"]
    if name == "rustc" {
      let parts = line.split("\"--crate-name\", \"")
      if parts.len() > 1 {
        let crate = parts[1].split("\"")[0]
        fail f"trace line {line_number}: unexpected compiler or crate: {line}" unless fields[1] == compiler and parts.len() == 2 and crate != ""
        active[pid] = {name: crate, start: now} unless crate == "___"
      }
    } else if name.starts_with("build_script_") and program.parent().name() == "out" {
      scripts += 1
    }
  }
  fail "missing compiler exits" unless active.is_empty()
  {crates: [call.name for call in timings] |> sort |> collect(), scripts, timings}
}

## Read and identify a trace when its execution evidence is invalid.
export proc executed_file(file: Path, compiler: Str) -> Result[Executions, Error] {
  match executed(file.read_text()?, compiler) {
    Ok(calls) => Ok(calls)
    Err(error) => fail f"{file}: {error.message}"
  }
}

## Count completed Cargo artifacts by their fresh flag.
export pure cargo(source: Str) -> Result[Artifacts, Error] {
  var compiled = 0
  var fresh = 0
  var complete = false
  for line in source.lines() {
    fail "unexpected event after Cargo finished" when complete
    let row = json.decode(line)?
    let reason = row.require(Event)?.reason
    if reason == Artifact {
      if row.require(ArtifactEvent)?.fresh {
        fresh += 1
      } else {
        compiled += 1
      }
    } else if reason == Finished {
      fail "Cargo build failed" unless row.require(FinishEvent)?.success
      complete = true
    }
  }
  fail "missing Cargo build evidence" unless complete and compiled + fresh > 0
  {compiled, fresh}
}

## Check that the partition accounts for every completed Freight unit.
export pure freight(source: Str) -> Result[Units, Error] {
  let reports = [line for line in source.lines() if line.starts_with("{")]
  fail "expected one Freight unit report" unless reports.len() == 1
  let units = json.decode(reports[0])?.require(Units)?
  let all = [@units.compiled, @units.scripts, @units.reused]
  fail "invalid Freight units" unless units.version == 1 and ! all.is_empty() and "" not in all and set.from(all).len() == all.len()
  fail "incomplete Freight graph" unless source.trim().ends_with(f"\n{all.len()} units are complete")
  units
}
