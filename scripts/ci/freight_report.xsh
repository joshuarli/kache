use freight_units as evidence

cli main(dir: Path, compiler: Str) {
  for package in ["kache", "kache-e2e"] {
    let artifacts = evidence.cargo((dir / f"cargo-{package}.jsonl").read_text()?)?
    let tasks = evidence.freight((dir / f"freight-{package}.log").read_text()?)?
    let cargo = evidence.executed((dir / f"cargo-{package}.trace").read_text()?, compiler)?
    let freight = evidence.executed((dir / f"freight-{package}.trace").read_text()?, compiler)?
    fail "missing Cargo compiler calls" when artifacts.compiled > 0 and cargo.crates.is_empty()
    fail "Freight execution disagrees with its unit report" unless freight.crates.len() == tasks.compiled.len() and freight.scripts == tasks.scripts.len()
    print f"{package} untimed replay — Cargo rustc {cargo.crates.len()}, scripts {cargo.scripts}. Freight rustc {freight.crates.len()}, scripts {freight.scripts}. Direct builds, zero cache-wrapper calls."
    if cargo.crates != freight.crates {
      print f"Cargo compiled {cargo.crates.join(", ")}"
      print f"Freight compiled {freight.crates.join(", ")}"
    }
    print f"{package} — Cargo artifacts built {artifacts.compiled}, fresh {artifacts.fresh}. Freight compiler commands {tasks.compiled.len()}, scripts run {tasks.scripts.len()}, tasks reused {tasks.reused.len()}."
  }
}
