use freight_units as evidence

test paired_work_includes_duplicate_compilers_and_scripts {
  let calls = {crates: ["app", "app"], scripts: 1}
  assert evidence.equivalent(calls, calls)
  assert ! evidence.equivalent(calls, {crates: ["app"], scripts: 1})
  assert ! evidence.equivalent(calls, {crates: ["app", "dep"], scripts: 1})
  assert ! evidence.equivalent(calls, {crates: calls.crates, scripts: 0})
}

test replay_requires_identical_products [fs, error] { |ctx|
  let timed = ctx.temp_root / "timed"
  let replay = ctx.temp_root / "replayed"
  timed.write("abc")
  assert evidence.reproduced(timed, replay) is Err(_)
  replay.write("abd")
  assert evidence.reproduced(timed, replay) is Err(_)
  replay.write("abc")
  assert evidence.reproduced(timed, replay)? == "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
}

test launcher_is_a_pair_inside_one_script {
  let pair = ["kache_build_script_launcher", "kache_personality_probe"]
  assert evidence.launcher_calls({crates: ["app", @pair], scripts: 1})? == 2
  assert evidence.launcher_calls({crates: ["app"], scripts: 0})? == 0
  assert evidence.launcher_calls({crates: pair, scripts: 0}) is Err(_)
  assert evidence.launcher_calls({crates: [pair[0]], scripts: 1}) is Err(_)
  assert evidence.launcher_calls({crates: [@pair, @pair], scripts: 2}) is Err(_)
}

test counts_executed_compilers_and_scripts_only {
  let trace = r"""
1 1798575741.000001 execve("/bin/cargo", ["cargo", "build"], 0x10 /* 10 vars */) = 0
2 1798575741.000002 execve("/tool/bin/rustc", ["rustc", "-vV"], 0x10 /* 10 vars */) = 0
3 1798575741.000003 execve("/tool/bin/rustc", ["rustc", "-", "--crate-name", "___", "--print=file-names"], 0x10 /* 10 vars */) = 0
4 1798575741.000004 execve("/tool/bin/rustc", ["rustc", "--crate-name", "app"], 0x10 /* 10 vars */) = 0
5 1798575741.000005 execve("/tool/bin/rustc", ["rustc", "--crate-name", "app"], 0x10 /* 10 vars */) = 0
6 1798575741.000006 execve("/target/build/foo/key/out/build_script_build", ["build_script_build"], 0x10 /* 10 vars */) = 0
7 1798575741.000007 execve("/usr/bin/clang", ["clang", "--crate-name", "other"], 0x10 /* 10 vars */) = 0
9 1798575741.000011 +++ exited with 0 +++
5 1798575741.000012 +++ exited with 0 +++
4 1798575742.000001 +++ exited with 0 +++
"""
  let counts = evidence.executed(trace, "/tool/bin/rustc")?
  assert counts.crates == ["app", "app"] and counts.scripts == 1
  assert counts.timings == [{name: "app", elapsed_us: 7}, {name: "app", elapsed_us: 999997}]
  for invalid in ["4 bogus", "4 1798575740.000001", "8 1798575742.000001", "4 1798575742.000001 +++ exited with 1 +++\n4 1798575742.000001"] {
    assert evidence.executed(trace.replace("4 1798575742.000001", with: invalid), "/tool/bin/rustc") is Err(_)
  }
  for invalid in ["", trace.replace("/tool/bin/rustc", with: "/other/rustc"), trace.replace("/bin/cargo", with: "/bin/kache"), trace.replace(" = 0", with: " = -1 ENOENT")] {
    assert evidence.executed(invalid, "/tool/bin/rustc") is Err(_)
  }
}

test invalid_trace_identifies_file_and_line [fs, error] { |ctx|
  let file = ctx.temp_root / "freight-kache.trace"
  file.write("1 1798575741.000001 execve(broken) = 0\n")
  if let Err(error) = evidence.executed_file(file, "/tool/bin/rustc") {
    assert error.message == f"{file}: trace line 1: incomplete execution trace: 1 1798575741.000001 execve(broken) = 0"
  } else {
    fail "malformed execution was accepted"
  }
}

test require_complete_unit_evidence {
  let built = "{\"reason\":\"compiler-artifact\",\"fresh\":false}\n"
  let done = "{\"reason\":\"build-finished\",\"success\":true}\n"
  let artifacts = evidence.cargo(built + built.replace("false", with: "true") + done)?
  assert artifacts.compiled == 1 and artifacts.fresh == 1
  for bad in [done, built, built + done + done, built + done.replace("true", with: "false"), built + "{\"reason\":\"unknown\"}\n" + done, built.replace("fresh", with: "other") + done] {
    assert evidence.cargo(bad) is Err(_)
  }
  let report = "{\"version\":1,\"compiled\":[\"a\"],\"scripts\":[\"b\"],\"reused\":[\"c\"]}\n3 units are complete\n"
  assert evidence.freight(report)?.reused == ["c"]
  for bad in ["", report + report, report.replace("3 units", with: "2 units"), report.replace("\"c\"", with: "\"a\"")] {
    assert evidence.freight(bad) is Err(_)
  }
}

test require_the_cargo_elf_protections {
  let pie = """  Type: DYN (Position-Independent Executable file)
  Machine: Advanced Micro Devices X86-64
  GNU_RELRO 0x1
  GNU_STACK 0x0 0x0 0x0 0x0 0x0 RW 0
 0x1 (FLAGS_1) Flags: NOW PIE
"""
  let arm = pie.replace("Advanced Micro Devices X86-64", with: "AArch64")
  let fixed = arm.replace("DYN", with: "EXEC").replace("NOW PIE", with: "")
  assert evidence.protections(pie)? == .X86Pie
  assert evidence.protections(arm)? == .ArmPie
  assert evidence.protections(fixed)? == .ArmExec
  for source in [pie, fixed] {
    for bad in [
      source + " INTERP ", source + " (NEEDED) ", source + " LOAD 0x0 RWE 0",
      source.replace("GNU_RELRO", with: "NOTE"), source.replace(" RW ", with: " RWE "),
      source.replace("GNU_STACK", with: "NOTE"),
    ] {
      assert evidence.protections(bad) is Err(_)
    }
  }
  assert evidence.protections(pie.replace("NOW PIE", with: "PIE")) is Err(_)
  assert evidence.protections(pie.replace("DYN", with: "EXEC")) is Err(_)
}
