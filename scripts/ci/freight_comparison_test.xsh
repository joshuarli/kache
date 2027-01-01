test comparison_requires_products_and_receipts [fs, process, env, error] { |ctx|
  let root = ctx.temp_root
  let bootstrap = path.absolute(p"../../.work/freight/bootstrap/buildlib-tasks")?
  let program = path.absolute(p"freight_comparison.xsh")?
  let source = root / "main.c"
  source.write("void _start(void) {}\n")
  let static_elf = root / "static"
  let dynamic_elf = root / "dynamic"
  let needed_elf = root / "needed"
  let library = root / "libneeded.so"
  run cc -nostdlib -static $source -o $static_elf
  run cc -nostdlib -pie $source -o $dynamic_elf
  run cc -nostdlib -shared $source -o $library
  run cc -nostdlib -pie -Wl,--no-dynamic-linker -Wl,--no-as-needed "-L$root" $source -lneeded -o $needed_elf
  let cargo = root / "cargo binaries"
  let release = root / "target/release"
  cargo.mkdir()
  release.mkdir()
  let names = ["kache", "kache-engine", "kache-scenario", "kache-cc-oracle", "e2e-fallback"]
  for name in names {
    static_elf.copy(to: cargo / name)
    static_elf.copy(to: release / name)
  }
  (release / "cargo-seconds").write("12\n")
  (release / "freight-seconds").write("13\n")
  (release / "pair-cache").write("Both cold\n")
  (release / "pair-units").write("Equivalent compiler and script work for both packages\n")
  cd (root) {
    let result = run.capture --text sh $bootstrap $program $cargo
    assert result.status.ok
    assert "| Binary | Cargo bytes | Freight bytes | Freight / Cargo | Same bytes |" in result.stdout
    for name in names {
      assert f"| {name} |" in result.stdout
    }
    assert "| 1.0000 | yes |" in result.stdout
    assert "Same runner and image. Cargo 12s, Freight 13s. Both cold." in result.stdout
    assert "Equivalent compiler and script work for both packages\nThese measurements cover the release profile." in result.stdout
    (cargo / "kache").write("different")
    let different = run.capture --text sh $bootstrap $program $cargo
    assert different.status.ok
    assert " | no |" in different.stdout
    (cargo / "kache").write("")
    assert !(run.capture --text sh $bootstrap $program $cargo).status.ok
    static_elf.copy(to: cargo / "kache", overwrite: true)
    (release / "kache").chmod(0o644)
    assert !(run.capture --text sh $bootstrap $program $cargo).status.ok
    (release / "kache").chmod(0o755)
    dynamic_elf.copy(to: release / "kache", overwrite: true)
    assert !(run.capture --text sh $bootstrap $program $cargo).status.ok
    needed_elf.copy(to: release / "kache", overwrite: true)
    let needed = run.capture --text sh $bootstrap $program $cargo
    assert !needed.status.ok
    assert "has dynamic dependencies" in needed.stderr
    static_elf.copy(to: release / "kache", overwrite: true)
    for receipt in ["cargo-seconds", "freight-seconds", "pair-cache", "pair-units"] {
      let file = release / receipt
      let contents = file.read_text()?
      file.write("")
      assert !(run.capture --text sh $bootstrap $program $cargo).status.ok
      file.write(contents)
    }
    (release / "e2e-fallback").remove()
    assert !(run.capture --text sh $bootstrap $program $cargo).status.ok
  }
}
