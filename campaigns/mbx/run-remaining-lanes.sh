#!/bin/sh
# Chain the remaining shootout measurements in dependency order, one at a
# time so lanes never pollute each other: hk's cargo-control supplement
# (quick), then the decisive mise matrix, then aube top-crate and aube-mid.
# Every step skips itself if its output already exists, so the chain is
# safe to re-enter after any interruption.
set -u
repo=/home/josh/repos/kache
cd "$repo"

step() {
    name=$1; shift
    echo "=== chain: $name starting $(date -u +%H:%M:%S) ==="
    if "$@"; then
        echo "=== chain: $name done $(date -u +%H:%M:%S) ==="
    else
        echo "=== chain: $name FAILED rc=$? $(date -u +%H:%M:%S) ==="
    fi
}

# hk cargo supplement: 3 independent control passes, same lane environment.
if [ ! -f /var/tmp/mbx-lanes/hk-pull/cargo-supp/samples.json ] || \
   ! python3 -c "import json; d=json.load(open('/var/tmp/mbx-lanes/hk-pull/cargo-supp/samples.json')); assert len(d['records'])>=3" 2>/dev/null; then
    step hk-cargo-supplement env \
        PATH="$repo/.work/mbx/bin:$PATH" \
        CARGO_HOME="$repo/.work/mbx/cargo-home" \
        LIBRARY_PATH="/var/tmp/mbx-lanes/syslib/usr/lib" \
        RUSTC_WRAPPER= RUSTC_WORKSPACE_WRAPPER= RUSTUP_TOOLCHAIN= \
        TMPDIR="$repo/.work/tmp" \
        python3 campaigns/mbx/cargo-supplement.py hk 3 /var/tmp/mbx-lanes/hk-pull/cargo-supp
fi

[ -f /var/tmp/mbx-lanes/mise-pull/run-01/summary.json ] || \
    step mise-matrix sh campaigns/mbx/run-pull-lane.sh mise /var/tmp/mbx-lanes/mise-pull/run-01 5

[ -f /var/tmp/mbx-lanes/aube-pull/run-01/summary.json ] || \
    step aube-matrix sh campaigns/mbx/run-pull-lane.sh aube /var/tmp/mbx-lanes/aube-pull/run-01 5

[ -f /var/tmp/mbx-lanes/aube-mid-pull/run-01/summary.json ] || \
    step aube-mid-matrix sh campaigns/mbx/run-pull-lane.sh aube-mid /var/tmp/mbx-lanes/aube-mid-pull/run-01 5

echo "=== chain complete $(date -u +%H:%M:%S) ==="
