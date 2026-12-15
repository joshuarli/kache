#!/bin/sh
# Run one pull lane: paired next-commit rebuilds of a pinned real project, kache
# (base) against mbx (head), with mbx state-off and plain Cargo beside them.
#
#   sh campaigns/mbx/run-pull-lane-linux.sh PROJECT OUTPUT [SAMPLES]
#
# MBX_TOOLS holds bin/ and an empty-config cargo-home/. MBX_CPUS, MBX_JOBS,
# MBX_LOCK, MBX_SCENARIOS and MBX_MIN_FREE_GIB override the defaults below.
# OUTPUT must be outside /home, whose Cargo config injects a rustc wrapper.
set -eu

project=$1
output=$2
samples=${3:-7}
repo=$(cd "$(dirname "$0")/../.." && pwd)
tools=${MBX_TOOLS:-/var/tmp/mbx-lanes/tools}
cpus=${MBX_CPUS:-8-15}
jobs=${MBX_JOBS:-8}
lock=${MBX_LOCK:-/tmp/stuff-build-slot-8.lock}
scenarios=${MBX_SCENARIOS:-$repo/scenarios}
case $project in
    mise) arm_gib=26 ;;
    *) arm_gib=15 ;;
esac
min_free=${MBX_MIN_FREE_GIB:-$((150 + arm_gib))}
syslib=/var/tmp/mbx-lanes/syslib/usr/lib

if [ ! -f "$syslib/libz.a" ]; then
    mkdir -p "$syslib" /var/tmp/mbx-lanes/syslib-stage
    (cd /var/tmp/mbx-lanes/syslib-stage && apk fetch zlib-static >/dev/null 2>&1 \
        && tar xzf zlib-static-*.apk && cp usr/lib/libz.a "$syslib/libz.a")
fi

ssl=/var/tmp/mbx-lanes/openssl
if [ ! -f "$ssl/lib/libssl.a" ]; then
    mkdir -p "$ssl/lib" "$ssl/include"
    curl -fsSL --max-time 30 -o /var/tmp/mbx-lanes/apkindex.tar.gz \
        https://dl-cdn.alpinelinux.org/alpine/edge/main/x86_64/APKINDEX.tar.gz
    version=$(tar -xzOf /var/tmp/mbx-lanes/apkindex.tar.gz APKINDEX \
        | awk '/^P:openssl-libs-static$/{found=1} found&&/^V:/{print substr($0,3); exit}')
    curl -fsSL --max-time 30 -o /var/tmp/mbx-lanes/ssl.apk \
        "https://dl-cdn.alpinelinux.org/alpine/edge/main/x86_64/openssl-libs-static-$version.apk"
    (cd "$ssl" && tar xzf /var/tmp/mbx-lanes/ssl.apk usr/lib/libssl.a usr/lib/libcrypto.a \
        && cp usr/lib/libssl.a usr/lib/libcrypto.a lib/ \
        && cp -r /usr/include/openssl include/ && cp "$syslib/libz.a" lib/)
fi

mkdir -p /var/tmp/mbx-lanes "$output"
: > /var/tmp/mbx-lanes/kache-empty.toml
gate() {
    if perf-gate-ready "$@" >/dev/null 2>&1; then echo ready; else echo busy; fi
}
nofile=$(prlimit --nofile --raw --noheadings --output=SOFT)
printf '%s before=%s load=%s nofile=%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$(gate)" "$(cut -d' ' -f1-3 /proc/loadavg)" "$nofile" >> "$output/gate.txt"

status=0
flock "$lock" taskset -c "$cpus" env \
    PATH="$tools/bin:$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin" \
    CI=1 \
    CARGO_BUILD_JOBS="$jobs" \
    MBX_GC_MIN_FREE_SIZE=1GiB \
    MBX_REMOTE_URL= \
    LIBRARY_PATH="$syslib${LIBRARY_PATH:+:$LIBRARY_PATH}" \
    OPENSSL_DIR="$ssl" \
    OPENSSL_STATIC=1 \
    CARGO_HOME="$tools/cargo-home" \
    KACHE_CONFIG=/var/tmp/mbx-lanes/kache-empty.toml \
    KACHE_HOST_CONFIG="" \
    KACHE_LOCAL_ONLY=1 \
    RUSTC_WRAPPER= RUSTC_WORKSPACE_WRAPPER= RUSTUP_TOOLCHAIN= \
    TMPDIR=/var/tmp/mbx-lanes/tmp \
    python3 "$repo/scripts/bench-pull.py" \
        --project "$project" \
        --samples "$samples" \
        --engine "$repo/target/release/kache-scenario" \
        --kache "$tools/bin/kache" \
        --mbx "$tools/bin/mbx" \
        --mbx-stateoff \
        --cargo-control \
        --min-free-gib "$min_free" \
        --scenarios "$scenarios" \
        --output "$output" || status=$?

printf '%s after=%s load=%s rc=%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$(gate -1)" "$(cut -d' ' -f1-3 /proc/loadavg)" "$status" >> "$output/gate.txt"
exit "$status"
