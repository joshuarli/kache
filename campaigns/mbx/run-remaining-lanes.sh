#!/bin/sh
# Run the pull lanes one at a time so they never pollute each other, cheapest
# first. A lane with a summary is skipped, so the chain is safe to re-enter; a
# partial lane must be removed before it can run again.
#
#   sh campaigns/mbx/run-remaining-lanes.sh [PROJECT ...]
set -u
repo=$(cd "$(dirname "$0")/../.." && pwd)
lanes=/var/tmp/mbx-lanes

[ "$#" -gt 0 ] || set -- eza aube aube-mid kache mise

status=0
for project in "$@"; do
    output=$lanes/$project-pull/run-01
    [ -f "$output/summary.json" ] && continue
    echo "=== chain: $project starting $(date -u +%H:%M:%S) ==="
    if sh "$repo/campaigns/mbx/run-pull-lane.sh" "$project" "$output"; then
        echo "=== chain: $project done $(date -u +%H:%M:%S) ==="
    else
        status=1
        echo "=== chain: $project FAILED $(date -u +%H:%M:%S) ==="
    fi
done
echo "=== chain complete $(date -u +%H:%M:%S) ==="
exit "$status"
