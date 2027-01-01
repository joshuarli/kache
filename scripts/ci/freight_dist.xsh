proc build_dist(target: Str) {
  fail "run dist in the native builder image" unless p"/.dockerenv".kind(follow_symlinks: true)? == "file"
  fail "dist requires an empty build workspace" when p"target".exists(follow_symlinks: false)
  let host = (run.text rustc --print host-tuple).trim()
  fail f"the native builder targets {host}, not {target}" unless target == host
  let arch = match host {
    "x86_64-unknown-linux-musl" => "X86_64"
    "aarch64-unknown-linux-musl" => "AARCH64"
    else => { fail f"unsupported distribution target: {host}" }
  }
  let toolchain = (run.text rustc --print sysroot).trim()
  let requested = e"FREIGHT_JOBS" ?? ""
  let jobs = if requested == "" { (run.text nproc).trim() } else { requested }
  let runtime = path.absolute(p".work/freight-runtime")?
  let flags = f"-L native=/usr/lib -Clink-arg=-B/usr/lib/e-crt/{host} -Cpanic=abort -Ctarget-feature=+crt-static"
  run env -u CARGO_ENCODED_RUSTFLAGS -u RUSTFLAGS f"CARGO_TARGET_{arch}_UNKNOWN_LINUX_MUSL_LINKER=clang" f"CARGO_TARGET_{arch}_UNKNOWN_LINUX_MUSL_RUSTFLAGS={flags}" f"RUNNER_TEMP={runtime}" sh .work/freight/bootstrap/buildlib-tasks .work/freight/src/freight.xsh $toolchain . target --jobs $jobs --crates .work/freight-crates -- --profile dist -p kache --bin kache --bin kache-engine -Z build-std=std -Z build-std-features= --target $host
  for name in ["kache", "kache-engine"] {
    let binary = fp"target/{host}/dist/{name}"
    fail f"missing distribution binary: {name}" unless fs.access(binary, execute: true)
  }
}

proc bundle(target: Str) {
  let binary = fp"target/{target}/dist/kache"
  let engine = fp"target/{target}/dist/kache-engine"
  build_dist(target)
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
