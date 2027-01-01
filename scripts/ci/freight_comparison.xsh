cli main(dir: Path) {
  let release = p"target/release"
  print "| Binary | Cargo bytes | Freight bytes | Freight / Cargo | Same bytes |"
  print "| --- | ---: | ---: | ---: | --- |"
  for name in ["kache", "kache-engine", "kache-scenario", "kache-cc-oracle", "e2e-fallback"] {
    let reference = (dir / name).read_bytes()?
    fail f"missing paired Cargo binary: {name}" when reference.len() == 0
    let built = release / name
    fail f"Freight did not build {name}" unless built.metadata()?.executable
    let elf = run.capture --text readelf -W -ld $built
    fail f"cannot inspect {name}: {elf.stderr}" unless elf.status.ok
    fail f"{name} has a dynamic ELF interpreter" when "INTERP" in elf.stdout
    fail f"{name} has dynamic dependencies" when "NEEDED" in elf.stdout
    let product = built.read_bytes()?
    let same = if reference == product { "yes" } else { "no" }
    let ratio = (product.len().float() / reference.len().float()).format(precision: 4)
    print f"| {name} | {reference.len()} | {product.len()} | {ratio} | {same} |"
  }
  print ""
  var receipts: Map[Str] = {}
  for name in ["cargo-seconds", "freight-seconds", "pair-cache", "pair-units"] {
    let value = (release / name).read_text()?
    fail f"missing paired evidence: {name}" when value == ""
    receipts[name] = value
  }
  let cargo = rx"\n+$".replace(receipts["cargo-seconds"], with: "")
  let freight = rx"\n+$".replace(receipts["freight-seconds"], with: "")
  let cache = rx"\n+$".replace(receipts["pair-cache"], with: "")
  let units = receipts["pair-units"]
  print f"Same runner and image. Cargo {cargo}s, Freight {freight}s. {cache}."
  io.write_stdout(units)
  print "These measurements cover the release profile. The shipping profile also rebuilds the standard library."
}
