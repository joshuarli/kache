#!/bin/sh
# Rebuild hk at the seed commit with a fresh target and a kept store, once with
# the unpacked registry retained and once with it extracted again, so only the
# registry source timestamps differ.
#
#   sh campaigns/mbx/run-registry-mtime-linux.sh OUTPUT [SAMPLES]
set -eu

output=$1
samples=${2:-2}
here=$(dirname "$0")
repo=$(cd "$here/../.." && pwd)

for registry in retained repacked; do
    scenarios=$output/$registry/scenarios
    prepare='prepare = "cargo fetch --locked"'
    if [ "$registry" = repacked ]; then
        prepare="prepare = 'rm -rf \"\${CARGO_HOME:?}/registry/src\" && cargo fetch --locked'"
    fi
    for backend in perf mbx cargo; do
        name=bench-hk-pull-$backend
        mkdir -p "$scenarios/$name"
        PREPARE=$prepare awk '
            /^prepare = / { print ENVIRON["PREPARE"]; next }
            /^ref  / { print; seed = $3; next }
            /^ref_next / { print "ref_next = " seed; next }
            { print }
        ' "$repo/scenarios/$name/scenario.toml" > "$scenarios/$name/scenario.toml"
    done
    MBX_SCENARIOS=$scenarios sh "$repo/campaigns/mbx/run-pull-lane-linux.sh" hk "$output/$registry/run" "$samples"
done
