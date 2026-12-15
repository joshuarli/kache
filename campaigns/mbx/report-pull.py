#!/usr/bin/env python3
"""Read one pull lane's samples.json and print the evidence table.

Usage: python3 campaigns/mbx/report-pull.py /var/tmp/mbx-lanes/hk-pull/run-01
"""

import json
import statistics
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))

from bench.stats import paired_change

PHASES = ("cold", "pull")


def med(values):
    return statistics.median(values) if values else float("nan")


def cpu_s(phase):
    cpu = phase.get("cpu")
    return None if cpu is None else cpu["client_cpu_s"] + cpu["daemon_cpu_s"]


def wall_s(phase):
    return phase["wall_ms"] / 1000


def mib(value):
    return "-" if value is None else f"{value / 2**20:.0f}"


def change_text(change):
    interval = change.get("interval_pct")
    low, high = change["pair_range_pct"]
    bounds = "none" if not interval or None in interval else f"{interval[0]:+.1f}..{interval[1]:+.1f}%"
    return (
        f"median {change['median_pct']:+.1f}% pair range {low:+.1f}..{high:+.1f}% "
        f"interval {bounds} outcome {change['outcome']}"
    )


def main():
    root = Path(sys.argv[1])
    payload = json.loads((root / "samples.json").read_text())
    records = payload["records"]
    design = payload["randomization"]
    arms = []
    for record in records:
        if record["arm"] not in arms:
            arms.append(record["arm"])
    print(f"project: {payload['project']}  host: {payload['host']}  samples: {payload['samples_requested']}")
    print(f"randomization: {design['kind']} seed {design['seed']}")
    print("arms: base=kache head=mbx mbx-stateoff=mbx without shared incremental cargo=no cache")
    print()
    print(
        "| arm | cold wall s | cold CPU s | pull wall s | pull CPU s | cache MiB | archive MiB | pull hits | pull misses |"
    )
    print("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
    for arm in arms:
        rows = [r["result"] for r in records if r["arm"] == arm]
        cells = []
        for phase in PHASES:
            cells.append(f"{med([wall_s(r[phase]) for r in rows]):.1f} (n={len(rows)})")
            cpu = [c for c in (cpu_s(r[phase]) for r in rows) if c is not None]
            cells.append(f"{med(cpu):.1f}" if cpu else "-")
        for key in ("cache_allocated_bytes", "cache_archive_zstd_bytes"):
            sizes = [r["footprint"][key] for r in rows if key in r.get("footprint", {})]
            cells.append(mib(med(sizes)) if sizes else "-")
        for key in ("hits", "misses"):
            counts = sorted({r["pull"][key] for r in rows if r["pull"].get(key) is not None})
            cells.append(",".join(map(str, counts)) or "-")
        print(f"| {arm} | {' | '.join(cells)} |")
    print()
    print("paired ratios, same sample (head/base = mbx against kache):")
    for phase in PHASES:
        for label, measure in (("wall", wall_s), ("cpu", cpu_s)):
            values = {
                (r["arm"], r["sample"]): v
                for r in records
                if (v := measure(r["result"][phase])) is not None
            }
            for top, bottom in (("head", "base"), ("base", "cargo"), ("head", "cargo"), ("head", "mbx-stateoff")):
                indices = sorted(s for arm, s in values if arm == top and (bottom, s) in values)
                if not indices:
                    continue
                change = paired_change(
                    [values[bottom, s] for s in indices],
                    [values[top, s] for s in indices],
                    design if (top, bottom) == ("head", "base") else None,
                    indices,
                )
                print(f"  {phase} {label} {top}/{bottom}: {change_text(change)}")
    print()
    for record in records:
        result = record["result"]
        cpu = [cpu_s(result[phase]) for phase in PHASES]
        print(
            f"  s{record['sample']} {record['arm']:12s} pos{record['position']} "
            f"cold {wall_s(result['cold']):6.1f}s pull {wall_s(result['pull']):6.1f}s"
            + ("" if None in cpu else f" cpu {cpu[0]:6.1f}s {cpu[1]:6.1f}s")
        )
    summary_path = root / "summary.json"
    if summary_path.exists():
        failures = json.loads(summary_path.read_text()).get("failures")
        print()
        print(f"qualification failures: {failures or 'none'}")


if __name__ == "__main__":
    main()
