test release_checks_both_revisions_before_building [fs, process, env, error] { |ctx|
  let root = ctx.temp_root
  let bootstrap = path.absolute(p"../../.work/freight/bootstrap/buildlib-tasks")?
  let program = path.absolute(p"freight_dist.xsh")?
  (root / "git").write("""#!/bin/sh
case "$*" in
  "-C .work/freight rev-parse HEAD") echo builder ;;
  "rev-parse HEAD") echo source ;;
  *) exit 2 ;;
esac
""", mode: 0o755)
  cd (root) {
    let values = {PATH: f"{root}:/usr/bin:/bin", FREIGHT_REF: "other", RELEASE_SHA: "other"}
    env (values) {
      let result = run.capture --text sh $bootstrap $program x86_64-unknown-linux-musl linux/amd64
      assert !result.status.ok
      assert "the Freight checkout differs" in result.stderr
    }
    env ({...values, FREIGHT_REF: "builder"}) {
      let result = run.capture --text sh $bootstrap $program x86_64-unknown-linux-musl linux/amd64
      assert !result.status.ok
      assert "the source checkout differs" in result.stderr
    }
  }
}

test release_requires_the_tested_products_in_the_bundle [fs, process, env, error] { |ctx|
  let root = ctx.temp_root
  let bootstrap = path.absolute(p"../../.work/freight/bootstrap/buildlib-tasks")?
  let program = path.absolute(p"freight_dist.xsh")?
  let bin = root / "bin"
  bin.mkdir()
  let make = bin / "make"
  make.write("""#!/bin/sh
set -eu
case "$1" in
  verify-release) test -f target/x86_64-unknown-linux-musl/dist/kache-engine ;;
  test-release) if [ "$CHANGE_TEST" = yes ]; then printf changed > target/x86_64-unknown-linux-musl/dist/kache; fi ;;
esac
""", mode: 0o755)
  let compiler = bin / "rustc"
  compiler.write(r"""#!/bin/sh
case "$*" in
  "--print host-tuple") echo "$FAKE_HOST" ;;
  "--print sysroot") echo /toolchain ;;
  *) exit 2 ;;
esac
""", mode: 0o755)
  let freight = root / ".work/freight/bootstrap"
  freight.mkdir()
  (freight / "buildlib-tasks").write(r"""#!/bin/sh
set -eu
test "${RUSTFLAGS+x}" != x
test "${CARGO_ENCODED_RUSTFLAGS+x}" != x
if [ "$FAKE_HOST" = aarch64-unknown-linux-musl ]; then
  test "$CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER" = clang
  test "$CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUSTFLAGS" = '-L native=/usr/lib -Clink-arg=-B/usr/lib/e-crt/aarch64-unknown-linux-musl -Cpanic=abort -Ctarget-feature=+crt-static'
  printf '%s\n' "$@" > freight-arm-args
  exit 1
fi
test "$CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER" = clang
test "$CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_RUSTFLAGS" = '-L native=/usr/lib -Clink-arg=-B/usr/lib/e-crt/x86_64-unknown-linux-musl -Cpanic=abort -Ctarget-feature=+crt-static'
test "$RUNNER_TEMP" = "$PWD/.work/freight-runtime"
printf '%s\n' "$@" > freight-args
mkdir -p target/x86_64-unknown-linux-musl/dist
printf client > target/x86_64-unknown-linux-musl/dist/kache
printf engine > target/x86_64-unknown-linux-musl/dist/kache-engine
chmod +x target/x86_64-unknown-linux-musl/dist/kache target/x86_64-unknown-linux-musl/dist/kache-engine
if [ "$BAD_ENGINE" = yes ]; then chmod -x target/x86_64-unknown-linux-musl/dist/kache-engine; fi
""")
  let clang = bin / "clang"
  clang.write("#!/bin/sh\nprintf libc.a\n", mode: 0o755)
  let generator = root / ".work/release-notices/scripts"
  generator.mkdir()
  (generator / "release-bundle").write("""#!/bin/sh
set -eu
mkdir -p dist/kache-x86_64-unknown-linux-musl-static dist/kache-engine-x86_64-unknown-linux-musl-static
cp target/x86_64-unknown-linux-musl/dist/kache dist/kache-x86_64-unknown-linux-musl-static/kache-x86_64-unknown-linux-musl-static
cp target/x86_64-unknown-linux-musl/dist/kache-engine dist/kache-engine-x86_64-unknown-linux-musl-static/kache-engine-x86_64-unknown-linux-musl-static
if [ "$CHANGE_BUNDLE" = yes ]; then printf changed > dist/kache-x86_64-unknown-linux-musl-static/kache-x86_64-unknown-linux-musl-static; fi
""")
  let values = {PATH: f"{bin}:/usr/bin:/bin", RELEASE_SHA: "revision", RELEASE_EPOCH: "1", CHANGE_TEST: "no", CHANGE_BUNDLE: "no", BAD_ENGINE: "no", FREIGHT_JOBS: "3", FAKE_HOST: "x86_64-unknown-linux-musl", RUSTFLAGS: "wrong", CARGO_ENCODED_RUSTFLAGS: "wrong"}
  let target = "x86_64-unknown-linux-musl"
  cd (root) {
    env (values) {
      run sh $bootstrap $program $target linux/amd64 --in-image
    }
    let arguments = (root / "freight-args").read_text()?
    assert arguments == ".work/freight/src/freight.xsh\n/toolchain\n.\ntarget\n--jobs\n3\n--crates\n.work/freight-crates\n--\n--profile\ndist\n-p\nkache\n--bin\nkache\n--bin\nkache-engine\n-Z\nbuild-std=std\n-Z\nbuild-std-features=\n--target\nx86_64-unknown-linux-musl\n"
    env (values) {
      let occupied = run.capture --text sh $bootstrap $program $target linux/amd64 --in-image
      assert !occupied.status.ok and "dist requires an empty build workspace" in occupied.stderr
    }
    (root / "target").remove()
    (root / "target").symlink(to: p"missing")
    env (values) {
      let dangling = run.capture --text sh $bootstrap $program $target linux/amd64 --in-image
      assert !dangling.status.ok and "dist requires an empty build workspace" in dangling.stderr
    }
    (root / "target").remove()
    env (values) {
      let mismatched = run.capture --text sh $bootstrap $program $target linux/arm64 --in-image
      assert !mismatched.status.ok and "does not match the Docker platform" in mismatched.stderr
      let wrong = run.capture --text sh $bootstrap $program aarch64-unknown-linux-musl linux/arm64 --in-image
      assert !wrong.status.ok and "the native builder targets" in wrong.stderr
    }
    env ({...values, FAKE_HOST: "x86_64-unknown-linux-gnu"}) {
      let unsupported = run.capture --text sh $bootstrap $program x86_64-unknown-linux-gnu linux/amd64 --in-image
      assert !unsupported.status.ok and "unsupported distribution target" in unsupported.stderr
    }
    env ({...values, FAKE_HOST: "aarch64-unknown-linux-musl"}) {
      assert !(run.status sh $bootstrap $program aarch64-unknown-linux-musl linux/arm64 --in-image).ok
    }
    let arm_arguments = (root / "freight-arm-args").read_text()?
    assert arm_arguments == arguments.replace("x86_64-unknown-linux-musl", with: "aarch64-unknown-linux-musl")
    env ({...values, BAD_ENGINE: "yes"}) {
      assert !(run.status sh $bootstrap $program $target linux/amd64 --in-image).ok
    }
    (root / "target").remove()
    env ({...values, CHANGE_TEST: "yes"}) {
      assert !(run.status sh $bootstrap $program $target linux/amd64 --in-image).ok
    }
    (root / "target").remove()
    env ({...values, CHANGE_BUNDLE: "yes"}) {
      assert !(run.status sh $bootstrap $program $target linux/amd64 --in-image).ok
    }
  }
}
