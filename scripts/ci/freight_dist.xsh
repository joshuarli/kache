proc bundle(target: Str) {
  let binary = fp"target/{target}/dist/kache"
  let engine = fp"target/{target}/dist/kache-engine"
  run make freight-release f"TARGET={target}"
  run make verify-release f"TARGET={target}"
  let before = run.text sha256sum $binary $engine
  run make test-release f"TARGET={target}"
  let tested = run.text sha256sum $binary $engine
  fail "test-release changed the dist products" unless before == tested
  let libc = (run.text clang -print-file-name=libc.a).trim()
  let revision = e"RELEASE_SHA"?
  let epoch = e"RELEASE_EPOCH"?
  run sh .work/release-notices/scripts/release-bundle --repository joshuarli/kache --revision $revision --epoch $epoch --package kache --target $target --std-features "" --libc $libc --output dist f"kache-{target}-static={binary}" f"kache-engine-{target}-static={engine}"
  let bundled = run.text sha256sum $binary $engine
  fail "bundling changed the dist products" unless before == bundled
  print $bundled
  run cmp $binary fp"dist/kache-{target}-static/kache-{target}-static"
  run cmp $engine fp"dist/kache-engine-{target}-static/kache-engine-{target}-static"
}

cli main(target: Str, platform: Str, in_image = false) {
  if in_image {
    bundle(target)
  } else {
    let builder = (run.text git -C .work/freight rev-parse HEAD).trim()
    fail "the Freight checkout differs from the release pin" unless builder == e"FREIGHT_REF"?
    let source = e"RELEASE_SHA"?
    fail "the source checkout differs from the release revision" unless source == (run.text git rev-parse HEAD).trim()
    print f"Freight {builder} builds {target} from {source}"
    run sh .work/release-notices/scripts/release-bundle --fetch
    let epoch = (run.text git log -1 --format=%ct).trim()
    let workspace = e"GITHUB_WORKSPACE"?
    run docker run --rm --init --platform $platform -e CI -e RELEASE_SHA -e f"RELEASE_EPOCH={epoch}" -e RUNNER_TEMP=/kache/.work/freight-runtime -v f"{workspace}:/kache" -w /kache f"kache-builder:{target}" sh .work/freight/bootstrap/buildlib-tasks scripts/ci/freight_dist.xsh $target $platform --in-image
  }
}
