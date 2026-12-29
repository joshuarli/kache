use freight_units as evidence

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
