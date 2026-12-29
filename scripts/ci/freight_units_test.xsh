use freight_units as evidence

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
1 execve("/bin/cargo", ["cargo", "build"], 0x10 /* 10 vars */) = 0
2 execve("/tool/bin/rustc", ["rustc", "-vV"], 0x10 /* 10 vars */) = 0
3 execve("/tool/bin/rustc", ["rustc", "-", "--crate-name", "___", "--print=file-names"], 0x10 /* 10 vars */) = 0
4 execve("/tool/bin/rustc", ["rustc", "--crate-name", "app"], 0x10 /* 10 vars */) = 0
5 execve("/tool/bin/rustc", ["rustc", "--crate-name", "app"], 0x10 /* 10 vars */) = 0
6 execve("/target/build/foo/key/out/build_script_build", ["build_script_build"], 0x10 /* 10 vars */) = 0
7 execve("/usr/bin/clang", ["clang", "--crate-name", "other"], 0x10 /* 10 vars */) = 0
"""
  let counts = evidence.executed(trace, "/tool/bin/rustc")?
  assert counts.crates == ["app", "app"] and counts.scripts == 1
  for invalid in ["", trace.replace("/tool/bin/rustc", with: "/other/rustc"), trace.replace("/bin/cargo", with: "/bin/kache"), trace.replace(" = 0", with: " = -1 ENOENT")] {
    assert evidence.executed(invalid, "/tool/bin/rustc") is Err(_)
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
