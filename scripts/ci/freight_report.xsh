use freight_units as evidence

proc inspect(file: Path) -> Result[evidence.Profile, Error] {
  let report = run.capture --text LC_ALL=C readelf -W -hld $file
  fail f"cannot inspect {file}: {report.stderr}" unless report.status.ok
  evidence.protections(report.stdout)
}

cli main(dir: Path, compiler: Str) {
  for name in ["kache", "kache-engine", "kache-scenario", "kache-cc-oracle", "e2e-fallback"] {
    let cargo = inspect(dir / "cargo-target/release" / name)?
    let freight = inspect(p"target/release" / name)?
    fail f"{name}: ELF protections differ" unless freight == cargo
    print f"{name}: both builds use {freight}, RELRO and a non-executable stack"
    let digest = evidence.reproduced(p"target/release" / name, dir / "freight-observed/release" / name)?
    print f"Freight timed and replayed {name} SHA-256 {digest}"
  }
  var equivalent = true
  for package in ["kache", "kache-e2e"] {
    let artifacts = evidence.cargo((dir / f"cargo-{package}.jsonl").read_text()?)?
    let tasks = evidence.freight((dir / f"freight-{package}.log").read_text()?)?
    let cargo = evidence.executed((dir / f"cargo-{package}.trace").read_text()?, compiler)?
    let freight = evidence.executed((dir / f"freight-{package}.trace").read_text()?, compiler)?
    fail "missing Cargo compiler calls" when artifacts.compiled > 0 and cargo.crates.is_empty()
    let cargo_nested = evidence.launcher_calls(cargo)?
    let freight_nested = evidence.launcher_calls(freight)?
    for builder in [{name: "Cargo", calls: cargo}, {name: "Freight", calls: freight}] {
      for call in builder.calls.timings {
        print f"{package} {builder.name} traced replay rustc {call.name} elapsed {call.elapsed_us} us"
      }
    }
    let launchers = [task for task in tasks.scripts if rx"^kache-[0-9a-f]{16}$".matches(task)]
    fail f"{package}: expected {launchers.len() * 2} launcher calls, observed {freight_nested}" unless freight_nested == launchers.len() * 2
    fail f"{package}: observed {freight.crates.len()} compiler calls and {freight.scripts} scripts for {tasks.compiled.len()} compile tasks and {tasks.scripts.len()} script tasks" unless freight.crates.len() == tasks.compiled.len() + freight_nested and freight.scripts == tasks.scripts.len()
    print f"{package} untimed replay — Cargo rustc {cargo.crates.len()}, scripts {cargo.scripts}. Freight rustc {freight.crates.len()}, scripts {freight.scripts}. Direct builds, zero cache-wrapper calls."
    print f"Included in rustc totals from Kache's launcher build — Cargo {cargo_nested}, Freight {freight_nested}."
    if ! evidence.equivalent(cargo, freight) {
      equivalent = false
      print f"Cargo compiled {cargo.crates.join(", ")}"
      print f"Freight compiled {freight.crates.join(", ")}"
    }
    print f"{package} — Cargo artifacts built {artifacts.compiled}, fresh {artifacts.fresh}. Freight compile tasks {tasks.compiled.len()}, scripts run {tasks.scripts.len()}, tasks reused {tasks.reused.len()}."
  }
  if equivalent {
    print "Equivalent compiler and script work for both packages"
  }
}
