#!/bin/sh
# The trial build of the release binaries by Freight, which plans and builds without Cargo.
#
#   freight.sh runtime   fetch and verify the XSH runtime and Buildlib that Freight pins; as the user of the next two
#   freight.sh build     build into target/ in the kache-builder image, with no cargo left in the container
#   freight.sh cargo_pair | units
#       time Cargo before build, then replay both states and interrupt a separate Freight build
#   freight.sh plans     compare Freight's plans with Cargo's unit graphs, in the same image
#   freight.sh dependencies
#       drop from target/ what a checkout builds again, so that main caches only the dependencies
#   freight.sh key       name the state that main's cached dependencies fit, as a key= line for $GITHUB_OUTPUT
#   freight.sh report DIR REPOSITORY RUN ARCH
#       compare target/release with the binaries in DIR, which RUN built with Cargo, as Markdown; needs gh
#
# The checkout of Freight is .work/freight, and its verified runtime is in .work/freight-runtime.
set -eu

freight=.work/freight
crates=.work/freight-crates
started_from=target/release/started-from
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

runtime() {
  run_freight freight --help >/dev/null
}

# The image names its linker in variables. Freight takes Cargo's settings only from configuration files.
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
  from=nothing
  [ ! -d target/release/build ] || from="main's cached dependencies"
  if [ -d .work/pair/cargo-restore ]; then
    snapshot .work/pair/freight-restore
  fi
  start=$(date -u +%s)
  for package in $packages; do
    run_freight freight "$toolchain" . target --jobs "$jobs" --crates "$crates" -- --release -p "$package"
  done
  end=$(date -u +%s)
  [ "$end" -ge "$start" ] || die 'clock moved backwards during the Freight build'
  if [ -f .work/pair/cargo-seconds ]; then
    printf '%s\n' "$((end - start))" >target/release/freight-seconds
    cp .work/pair/cargo-seconds target/release/cargo-seconds
  fi
  echo "$from" >"$started_from"
}

cargo_pair() {
  [ -f /.dockerenv ] || die 'the paired build runs only in the builder image'
  [ -d .work ] && [ ! -L .work ] || die 'invalid trial workspace'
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

# How long STEP of JOB took in a CI run.
step_seconds() {
  JOB=$3 STEP=$4 gh api "repos/$1/actions/runs/$2/jobs?per_page=100" --paginate --jq '.jobs[]
    | select(.name == env.JOB) | .steps[] | select(.name == env.STEP)
    | (.completed_at | fromdate) - (.started_at | fromdate)'
}

report() {
  [ "$#" -eq 4 ] || die 'usage: report DIR REPOSITORY RUN ARCH'
  cargo=$(step_seconds "$2" "$3" "build (Linux $4 musl)" 'Build the release binaries in image')
  from=$(cat "$started_from")
  own=$(step_seconds "$2" "$3" "freight (Linux $4 musl)" 'Build the release binaries with Freight')
  [ -n "$cargo" ] && [ -n "$own" ] || die "run $3 did not build these binaries with both"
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
  echo "Every Freight binary is static. Freight's build step took $own s, starting from $from. Cargo's took $cargo s, starting from main's cached dependencies, and it also downloads the locked crates. These separate runner step times are not a paired comparison."
  for receipt in cargo-seconds freight-seconds pair-cache pair-units; do
    [ -s "target/release/$receipt" ] || die "missing paired evidence: $receipt"
  done
  cargo_pair_seconds=$(cat target/release/cargo-seconds)
  freight_pair_seconds=$(cat target/release/freight-seconds)
  pair_cache_status=$(cat target/release/pair-cache)
  echo "Same runner and image. Cargo ${cargo_pair_seconds}s, Freight ${freight_pair_seconds}s. $pair_cache_status."
  cat target/release/pair-units
  echo 'Diagnostic evidence only. The production gate requires five comparable hosted changes and independent cancellation and reproducibility checks.'
}

mode=${1:-}
[ "$#" -eq 0 ] || shift
case $mode in
  runtime | build | plans | dependencies | key | cargo_pair | pair_cache | units) "$mode" ;;
  report) report "$@" ;;
  *) die 'usage: freight.sh runtime | build | plans | dependencies | key | cargo_pair | pair_cache | units | report DIR REPOSITORY RUN ARCH' ;;
esac
