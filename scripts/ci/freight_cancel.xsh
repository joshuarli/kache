# The paired builder runs in a disposable container with its own PID namespace.
cli main(compiler: Str, ...command: List[Str]) {
  fail "missing Freight command" when command.is_empty()
  let before = [row.pid for row in process.list()?]
  let build = spawn process.command_argv(command[0], command)?
  var first = 0
  var active = 0
  for _ in range(6000) {
    let early = process.wait_timeout([build], 50ms)?
    fail "Freight exited before cancellation" when early != null
    let running = [row for row in process.list()? if row.pid not in before]
    continue when first in [row.pid for row in running]
    let compilers = [row.pid for row in running if row.argv.starts_with(f"{compiler} --crate-name ") and "--out-dir " in row.argv]
    continue when compilers.is_empty()
    if first == 0 {
      first = compilers[0]
      continue
    }
    active = compilers[0]
    break
  }
  process.kill(build.pid, "TERM")
  let ended = process.wait_timeout([build], 30s)?
  fail "Freight did not stop" when ended == null
  fail "did not observe successive compilers" when active == 0
  fail "Freight’s TERM handler did not exit 143" unless ended.status.exit_code()? == 143
  let left = [item.pid for item in process.list()? if item.pid not in before]
  fail f"processes survived cancellation: {json.encode(left)?}" unless left.is_empty()
  print f"Freight interrupted after rustc PID {first} exited, with rustc PID {active} active. Exit 143, no surviving processes."
}
