#!/bin/sh
# Freight builds the Linux musl binaries. An explicit paired run compares them with Cargo.
#
#   freight.sh build     build into target/ in the kache-builder image, with no cargo left in the container
#   freight.sh cargo_pair | units
#       time Cargo before build, then replay both states and interrupt a separate Freight build
#   freight.sh plans     compare Freight's plans with Cargo's unit graphs, in the same image
#   freight.sh dependencies
#       drop from target/ what a checkout builds again, so that main caches only the dependencies
#   freight.sh key       name the state that main's cached dependencies fit, as a key= line for $GITHUB_OUTPUT
#
# The checkout of Freight is .work/freight, and its verified runtime is in .work/freight-runtime.
set -eu

freight=.work/freight
crates=.work/freight-crates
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

snapshot() {
  [ ! -L target ] || die 'target must not be a symlink'
  [ ! -e "$1" ] && [ ! -L "$1" ] || die 'dependency snapshot already exists'
  if [ -d target ]; then
    cp -a target "$1"
  else
    mkdir "$1"
  fi
}

# The paired reference and Freight read the same linker configuration.
configure() {
  host=$(rustc --print host-tuple)
  case $host in
    x86_64-unknown-linux-musl) linker=${CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER:?the builder image sets it} ;;
    aarch64-unknown-linux-musl) linker=${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER:?the builder image sets it} ;;
    *) die "no linker is known for $host" ;;
  esac
  unset CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER
  printf '[target.%s]\nlinker = "%s"\n' "$host" "$linker" >"$HOME/.cargo/config.toml"
  toolchain=$(rustc --print sysroot)
}

prepare_freight() {
  [ -f /.dockerenv ] || die 'build deletes cargo, so it runs only in a throwaway container'
  configure
  find / -xdev -name cargo ! -type d -delete
  hash -r
  ! command -v cargo || die 'cargo is still on PATH'
}

build() {
  prepare_freight
  jobs=$(nproc)
  if [ -d .work/pair/cargo-restore ]; then
    [ ! -e target ] || die 'paired Freight build requires a cold target'
    snapshot .work/pair/freight-restore
  fi
  start=$(date -u +%s)
  for package in $packages; do
    run_freight freight "$toolchain" . target --jobs "$jobs" --crates "$crates" -- --release -p "$package"
  done
  for name in kache kache-engine kache-scenario kache-cc-oracle e2e-fallback; do
    [ -x "target/release/$name" ] || die "missing release binary: $name"
  done
  end=$(date -u +%s)
  [ "$end" -ge "$start" ] || die 'clock moved backwards during the Freight build'
  if [ -f .work/pair/cargo-seconds ]; then
    printf '%s\n' "$((end - start))" >target/release/freight-seconds
    cp .work/pair/cargo-seconds target/release/cargo-seconds
  fi
}

cargo_pair() {
  [ -f /.dockerenv ] || die 'the paired build runs only in the builder image'
  [ -d .work ] && [ ! -L .work ] || die 'invalid trial workspace'
  [ ! -e target ] || die 'paired Cargo build requires a cold target'
  mkdir .work/pair
  cargo fetch --locked
  snapshot .work/pair/cargo-restore
  start=$(date -u +%s)
  for package in $packages; do
    cargo build --release -p "$package"
  done
  end=$(date -u +%s)
  [ "$end" -ge "$start" ] || die 'clock moved backwards during the Cargo build'
  printf '%s\n' "$((end - start))" >.work/pair/cargo-seconds
  mv target .work/pair/cargo-target
}

trace_calls() {
  trace_file=$1
  shift
  strace -f -q -ttt --seccomp-bpf -e trace=execve -e status=successful -e signal=none -s 256 -o "$trace_file" -- "$@"
}

units() {
  [ -f /.dockerenv ] || die 'unit comparison requires the disposable builder'
  pair=.work/pair
  for dir in "$pair" target "$pair/cargo-restore" "$pair/freight-restore"; do
    [ -d "$dir" ] && [ ! -L "$dir" ] || die "invalid trial directory: $dir"
  done
  for dir in "$pair/timed" "$pair/cargo-observed" "$pair/freight-observed"; do
    [ ! -e "$dir" ] && [ ! -L "$dir" ] || die "trial destination exists: $dir"
  done
  cargo fetch --locked
  mv target "$pair/timed"
  mv "$pair/cargo-restore" target
  for package in $packages; do
    trace_calls "$pair/cargo-$package.trace" \
      cargo build --release -p "$package" --message-format=json-render-diagnostics >"$pair/cargo-$package.jsonl"
  done
  mv target "$pair/cargo-observed"
  mv "$pair/freight-restore" target
  prepare_freight
  for package in $packages; do
    RUNNER_TEMP=$PWD/.work/freight-runtime trace_calls "$pair/freight-$package.trace" \
      sh "$freight/bootstrap/buildlib-tasks" "$freight/src/freight.xsh" "$toolchain" . target --jobs "$(nproc)" --crates "$crates" --report-units -- --release -p "$package" >"$pair/freight-$package.log"
  done
  mv target "$pair/freight-observed"
  mv "$pair/timed" target
  RUNNER_TEMP=$PWD/.work/freight-runtime sh "$freight/bootstrap/buildlib-tasks" scripts/ci/freight_report.xsh "$pair" "$toolchain/bin/rustc" >target/release/pair-units
  RUNNER_TEMP=$PWD/.work/freight-runtime sh "$freight/bootstrap/buildlib-tasks" scripts/ci/freight_cancel.xsh -- \
    "$toolchain/bin/rustc" sh "$freight/bootstrap/buildlib-tasks" "$freight/src/freight.xsh" \
    "$toolchain" . "$pair/interrupted" --jobs "$(nproc)" --crates "$crates" -- --release -p kache >>target/release/pair-units
}

pair_cache() {
  printf 'Cargo exact cache hit: %s; Freight exact cache hit: %s\n' "${CARGO_CACHE_HIT:-false}" "${FREIGHT_CACHE_HIT:-false}" >target/release/pair-cache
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

key() {
  # The changes job has a sparse working tree. Its index includes every workspace manifest.
  inputs=$(git ls-files --stage --error-unmatch -- Cargo.lock Cargo.toml '*/Cargo.toml' .cargo/config.toml rust-toolchain.toml)
  digest=$(printf '%s\n' "$inputs" | sha256sum)
  echo "key=${FREIGHT_REF:?}-${digest%% *}"
}

dependencies() {
  rm -rf target/release/build/kache*
  find target/release -maxdepth 1 -type f -delete
}

mode=${1:-}
case $mode in
  build | plans | dependencies | key | cargo_pair | pair_cache | units) "$mode" ;;
  *) die 'usage: freight.sh build | plans | dependencies | key | cargo_pair | pair_cache | units' ;;
esac
