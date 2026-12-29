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
