#!/bin/sh
# Usage: repro-build-script-restore-linux.sh KACHE OUTPUT [FILES=1500]
# Builds a crate whose build script writes FILES outputs, then rebuilds it from
# the kept store with a fresh target, at a soft open-file limit of 1024 and of
# 4096. OUTPUT must not exist and must have no Cargo config above it.
set -eu

kache=$1
output=$2
files=${3:-1500}
[ ! -e "$output" ] || { echo "$output exists" >&2; exit 2; }

mkdir -p "$output/src"
cd "$output"
: > kache.toml
cat > Cargo.toml <<'EOF'
[package]
name = "many-outputs"
version = "0.0.0"
edition = "2024"

[workspace]
EOF
echo 'fn main() {}' > src/main.rs
cat > build.rs <<EOF
fn main() {
    let out = std::env::var("OUT_DIR").unwrap();
    for index in 0..$files {
        std::fs::write(format!("{out}/{index}.txt"), format!("{index}")).unwrap();
    }
    println!("cargo::rerun-if-changed=build.rs");
}
EOF

kache_env() {
    env KACHE_CACHE_DIR="$output/cache-$limit" KACHE_CONFIG="$output/kache.toml" \
        KACHE_HOST_CONFIG="" KACHE_LOCAL_ONLY=1 \
        KACHE_LOG_FILE=kache=debug KACHE_LOG_FILE_PATH="$output/wrapper-$limit.log" "$@"
}

stop_daemons() {
    for limit in 1024 4096; do
        [ ! -d "$output/cache-$limit" ] || kache_env "$kache" daemon stop > /dev/null
    done
}
trap stop_daemons EXIT
trap 'exit 130' INT TERM

for limit in 1024 4096; do
    for phase in cold rebuild; do
        rm -rf target
        kache_env RUSTC_WRAPPER="$kache" CARGO_INCREMENTAL=0 prlimit --nofile="$limit:" \
            flock /tmp/stuff-build-slot-8.lock taskset -c 8-15 cargo build -q -j8
        results=$(jaq -r 'select(.crate_name=="build_script_run") | .result' \
            "$output/cache-$limit/events.jsonl")
        result=$(printf '%s\n' "$results" | tail -n 1)
        echo "limit=$limit $phase: $result"
    done
    failures=$(sed -n "s|$output|OUTPUT|g; s/.*\(build-script result not restored.*\)/\1/p" \
        "$output/wrapper-$limit.log")
    [ -z "$failures" ] || printf '%s\n' "$failures" | tail -n 1
done
