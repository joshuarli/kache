#!/bin/sh
# Rebuild mise's binary at the child commit with and without incremental state
# and keep rustc's pass timings, using plain cargo so no cache is involved.
#
#   sh campaigns/mbx/run-mise-passes-linux.sh OUTPUT ["1 0"|"0 1"]
set -eu

output=$1
order=${2:-1 0}
tools=${MBX_TOOLS:-/var/tmp/mbx-lanes/tools}
cpus=${MBX_CPUS:-8-15}
jobs=${MBX_JOBS:-8}
lock=${MBX_LOCK:-/tmp/stuff-build-slot-8.lock}
ssl=/var/tmp/mbx-lanes/openssl
syslib=/var/tmp/mbx-lanes/syslib/usr/lib
seed=809489d68c0f7a0c2eca0dd55d3757f6072b072b
child=603ddb87b8d49e82e0284da29f2daadc251fd9dd
checkout=$output/mise

build() {
    cd "$checkout"
    flock "$lock" taskset -c "$cpus" env \
        PATH="$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin" \
        CARGO_HOME="$tools/cargo-home" CARGO_BUILD_JOBS="$jobs" \
        CARGO_TARGET_DIR="$output/target-$1" CARGO_INCREMENTAL="$1" \
        LIBRARY_PATH="$syslib" OPENSSL_DIR="$ssl" OPENSSL_STATIC=1 \
        RUSTC_BOOTSTRAP=1 RUSTC_WRAPPER= RUSTC_WORKSPACE_WRAPPER= RUSTUP_TOOLCHAIN=1.100.1 \
        cargo "$2" --locked --bin mise "$3" "$4"
}

mkdir -p "$output"
git clone -q https://github.com/jdx/mise.git "$checkout"
for incremental in $order; do
    git -C "$checkout" checkout -q --detach "$seed"
    build "$incremental" build --timings --quiet > "$output/seed-$incremental.log" 2>&1
    git -C "$checkout" checkout -q --detach "$child"
    cat /proc/loadavg > "$output/load-$incremental.log"
    build "$incremental" rustc -- -Ztime-passes > "$output/passes-$incremental.log" 2>&1
    cat /proc/loadavg >> "$output/load-$incremental.log"
    rm -rf "$output/target-$incremental"
done
