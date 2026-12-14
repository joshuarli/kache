#!/usr/bin/env python3
"""Read one pull lane's samples.json and print the evidence table.

Usage: python3 campaigns/mbx/report-pull.py /var/tmp/mbx-lanes/hk-pull/run-01
"""

import json
import statistics
import sys
from pathlib import Path


def med(values):
    return statistics.median(values) if values else float("nan")


def main():
    root = Path(sys.argv[1])
    payload = json.loads((root / "samples.json").read_text())
    records = payload["records"]
    arms = []
    for record in records:
        if record["arm"] not in arms:
            arms.append(record["arm"])
    print(f"project: {payload['project']}  host: {payload['host']}  samples: {payload['samples_requested']}")
    print(f"randomization: {payload['randomization']['kind']} seed {payload['randomization']['seed']}")
    print()
    print("| arm | cold median s (n) | pull median s (n) | pull hits | pull misses |")
    print("| --- | ---: | ---: | ---: | ---: |")
    for arm in arms:
        rows = [r for r in records if r["arm"] == arm]
        cold = [r["result"]["cold"]["wall_ms"] / 1000 for r in rows]
        pull = [r["result"]["pull"]["wall_ms"] / 1000 for r in rows]
        hits = [r["result"]["pull"].get("hits") for r in rows]
        misses = [r["result"]["pull"].get("misses") for r in rows]
        hit_text = ",".join(str(h) for h in hits if h is not None) or "-"
        miss_text = ",".join(str(m) for m in misses if m is not None) or "-"
        print(f"| {arm} | {med(cold):.1f} (n={len(cold)}) | {med(pull):.1f} (n={len(pull)}) | {hit_text} | {miss_text} |")
    print()
    for record in records:
        result = record["result"]
        print(
            f"  s{record['sample']} {record['arm']:12s} pos{record['position']} "
            f"cold {result['cold']['wall_ms']/1000:6.1f}s pull {result['pull']['wall_ms']/1000:6.1f}s"
        )
    summary_path = root / "summary.json"
    if summary_path.exists():
        summary = json.loads(summary_path.read_text())
        print()
        print("paired comparisons (base=kache, head=mbx):")
        for comparison in summary.get("comparisons", []):
            print(
                f"  {comparison['phase']}: head/base median {comparison['median_pct']:+.1f}% "
                f"geometric {comparison['geometric_pct']:+.1f}% "
                f"pair range {comparison.get('pair_range_pct')} "
                f"interval95 {comparison.get('interval_pct')} outcome {comparison['outcome']} n={comparison['n']}"
            )
            print(f"    {comparison['reason']}")
        if summary.get("failures"):
            print("failures:", summary["failures"])


if __name__ == "__main__":
    main()
