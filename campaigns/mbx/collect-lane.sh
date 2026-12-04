#!/bin/sh
# Collect one finished pull lane into the campaign evidence tree:
#   sh campaigns/mbx/collect-lane.sh PROJECT /var/tmp/mbx-lanes/PROJ-pull/run-01
# Copies the raw records and logs, renders the report, and records host facts.
set -eu

project=$1
run=$2
dest=$(cd "$(dirname "$0")" && pwd)/mbx-01/$project
mkdir -p "$dest"

cp "$run/samples.json" "$dest/samples.json"
[ -f "$run/summary.json" ] && cp "$run/summary.json" "$dest/summary.json"
python3 "$(dirname "$0")/report-pull.py" "$run" > "$dest/report.txt" 2>&1 || true
rm -rf "$dest/logs" "$dest/logs.tgz"
mkdir -p "$dest/logs"
for passdir in "$run/logs"/*; do
    name=$(basename "$passdir")
    mkdir -p "$dest/logs/$name"
    for f in "$passdir"/*; do
        case $(basename "$f") in
            *.json|engine.log) cp "$f" "$dest/logs/$name/" ;;
        esac
    done
done
tar -czf "$dest/logs.tgz" -C "$run" logs
du -sh "$dest/logs.tgz"
{
    date -u +%Y-%m-%dT%H:%M:%SZ
    uname -a
    perf-gate-ready >/dev/null 2>&1 && echo "perf-gate-ready: yes" || echo "perf-gate-ready: no"
    uptime
} > "$dest/host-facts.txt"
du -sh "$dest"
