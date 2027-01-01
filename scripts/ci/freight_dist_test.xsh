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
  freight-release) mkdir -p target/example/dist; printf client > target/example/dist/kache; printf engine > target/example/dist/kache-engine ;;
  verify-release) test -f target/example/dist/kache-engine ;;
  test-release) if [ "$CHANGE_TEST" = yes ]; then printf changed > target/example/dist/kache; fi ;;
esac
""", mode: 0o755)
  let clang = bin / "clang"
  clang.write("#!/bin/sh\nprintf libc.a\n", mode: 0o755)
  let generator = root / ".work/release-notices/scripts"
  generator.mkdir()
  (generator / "release-bundle").write("""#!/bin/sh
set -eu
mkdir -p dist/kache-example-static dist/kache-engine-example-static
cp target/example/dist/kache dist/kache-example-static/kache-example-static
cp target/example/dist/kache-engine dist/kache-engine-example-static/kache-engine-example-static
if [ "$CHANGE_BUNDLE" = yes ]; then printf changed > dist/kache-example-static/kache-example-static; fi
""")
  let values = {PATH: f"{bin}:/usr/bin:/bin", RELEASE_SHA: "revision", RELEASE_EPOCH: "1", CHANGE_TEST: "no", CHANGE_BUNDLE: "no"}
  cd (root) {
    env (values) {
      run sh $bootstrap $program example linux/amd64 --in-image
    }
    env ({...values, CHANGE_TEST: "yes"}) {
      assert !(run.status sh $bootstrap $program example linux/amd64 --in-image).ok
    }
    env ({...values, CHANGE_BUNDLE: "yes"}) {
      assert !(run.status sh $bootstrap $program example linux/amd64 --in-image).ok
    }
  }
}
