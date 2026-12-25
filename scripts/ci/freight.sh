#!/bin/sh
# The trial build of the release binaries by Freight, which plans and builds without Cargo.
#
#   freight.sh runtime   fetch and verify the XSH runtime and Buildlib that Freight pins; as the user of the next two
#   freight.sh build     build into target/ in the kache-builder image, with no cargo left in the container
#   freight.sh plans     compare Freight's plans with Cargo's unit graphs, in the same image
#   freight.sh report DIR REPOSITORY RUN
#       compare target/release with the binaries in DIR, which RUN built with Cargo, as Markdown; needs gh
#
# The checkout of Freight is .work/freight, and its verified runtime is in .work/freight-runtime.
set -eu

freight=.work/freight
crates=.work/freight-crates
seconds=target/.freight/seconds
# What `make release-bins` passes to `cargo build --release -p`.
packages='kache kache-e2e'

die() {
  echo "freight.sh: $*" >&2
  exit 1
}

run_freight() {
  program=$1
  shift
  RUNNER_TEMP=$PWD/.work/freight-runtime sh "$freight/bootstrap/buildlib-tasks" "$freight/src/$program.xsh" "$@"
}

runtime() {
  run_freight freight --help >/dev/null
}

# The image names its linker in variables. Freight takes Cargo's settings only from configuration files.
configure() {
  linker=${CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER:?the builder image sets it}
  unset CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER
  printf '[target.x86_64-unknown-linux-musl]\nlinker = "%s"\n' "$linker" >"$HOME/.cargo/config.toml"
  toolchain=$(rustc --print sysroot)
}

build() {
  [ -f /.dockerenv ] || die 'build deletes cargo, so it runs only in a throwaway container'
  configure
  find / -xdev -name cargo ! -type d -delete
  ! command -v cargo || die 'cargo is still on PATH'
  jobs=$(nproc)
  started=$(date +%s)
  for package in $packages; do
    run_freight freight "$toolchain" . target --jobs "$jobs" --crates "$crates" -- --release -p "$package"
  done
  finished=$(date +%s)
  echo $((finished - started)) >"$seconds"
}

plans() {
  configure
  cargo fetch --locked --quiet
  work=$(mktemp -d)
  for package in $packages; do
    run_freight capture "$toolchain" . "$work/cargo" -- --release -p "$package"
    run_freight plan "$toolchain" . "$crates" "$work/freight" -- --release -p "$package"
    # Each tool unpacks the locked crates into a directory of its own.
    sed -E "s#$HOME/.cargo/registry/src/[^/]+/#CRATES/#g" "$work/cargo" >"$work/cargo.json"
    sed -E "s#$PWD/$crates/[0-9a-f]{64}/#CRATES/#g" "$work/freight" >"$work/freight.json"
    cmp "$work/cargo.json" "$work/freight.json" || die "the plans of $package differ"
    echo "the plans of $package are equal"
  done
}

# How long the Cargo job of a CI run built the same binaries.
cargo_seconds() {
  gh api "repos/$1/actions/runs/$2/jobs?per_page=100" --paginate --jq '.jobs[]
    | select(.name == "build (Linux x86_64 musl)") | .steps[]
    | select(.name == "Build the release binaries in image")
    | (.completed_at | fromdate) - (.started_at | fromdate)'
}

report() {
  [ "$#" -eq 3 ] || die 'usage: report DIR REPOSITORY RUN'
  cargo=$(cargo_seconds "$2" "$3")
  [ -n "$cargo" ] || die "run $3 has no Cargo build of these binaries"
  own=$(cat "$seconds")
  echo '| Binary | Cargo bytes | Freight bytes | Freight / Cargo | Same bytes |'
  echo '| --- | ---: | ---: | ---: | --- |'
  for reference in "$1"/*; do
    name=${reference##*/}
    built=target/release/$name
    [ -x "$built" ] || die "Freight did not build $name"
    headers=$(readelf -lW "$built")
    dynamic=$(readelf -dW "$built")
    case $headers in *INTERP*) die "$name has a dynamic ELF interpreter" ;; esac
    case $dynamic in *NEEDED*) die "$name has dynamic dependencies" ;; esac
    same=no
    ! cmp -s "$reference" "$built" || same=yes
    before=$(wc -c <"$reference")
    after=$(wc -c <"$built")
    awk -v name="$name" -v before="$before" -v after="$after" -v same="$same" \
      'BEGIN { printf "| %s | %d | %d | %.4f | %s |\n", name, before, after, after / before, same }'
  done
  echo
  echo "Every Freight binary is static. Freight built in $own s from nothing; Cargo in $cargo s, starting from main's cached dependencies."
}

mode=${1:-}
[ "$#" -eq 0 ] || shift
case $mode in
  runtime | build | plans) "$mode" ;;
  report) report "$@" ;;
  *) die 'usage: freight.sh runtime | build | plans | report DIR REPOSITORY RUN' ;;
esac
