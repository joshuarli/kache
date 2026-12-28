use freight_units as evidence

cli main(dir: Path) {
  for package in ["kache", "kache-e2e"] {
    let artifacts = evidence.cargo((dir / f"cargo-{package}.jsonl").read_text()?)?
    let tasks = evidence.freight((dir / f"freight-{package}.log").read_text()?)?
    print f"{package} — Cargo artifacts built {artifacts.compiled}, fresh {artifacts.fresh}. Freight compiler commands {tasks.compiled.len()}, scripts run {tasks.scripts.len()}, tasks reused {tasks.reused.len()}."
  }
}
