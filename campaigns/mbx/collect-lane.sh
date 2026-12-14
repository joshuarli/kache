#!/bin/sh
# Collect one finished pull lane into the campaign evidence tree:
#   sh campaigns/mbx/collect-lane.sh PROJECT /var/tmp/mbx-lanes/PROJECT-pull/run-01
set -eu

project=$1
run=$2
campaign=$(dirname "$0")
campaign=$(cd "$campaign" && pwd)
dest=$campaign/mbx-01/$project
mkdir -p "$dest"

cp "$run/samples.json" "$run/summary.json" "$run/gate.txt" "$dest/"
python3 "$campaign/report-pull.py" "$run" > "$dest/report.txt"
tar -czf "$dest/logs.tgz" -C "$run" logs
du -sh "$dest"
