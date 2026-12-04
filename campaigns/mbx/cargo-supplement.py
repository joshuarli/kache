#!/usr/bin/env python3
"""Run the plain-Cargo control for a lane whose matrix predates the control
arm, as a small standalone supplement: N independent passes of the same
seed-then-child workload, written in the lane's record shape.

Usage: python3 campaigns/mbx/cargo-supplement.py PROJECT SAMPLES OUTDIR
"""

import json
import shutil
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent.parent / "scripts"))
from bench.pull import run_cargo_pass, measurement_env, writable_rmtree


def main():
    project, samples, outdir = sys.argv[1], int(sys.argv[2]), Path(sys.argv[3])
    outdir.mkdir(parents=True, exist_ok=True)
    scenario = (
        Path(__file__).resolve().parent.parent.parent
        / "scenarios" / f"bench-{project}-pull-cargo" / "scenario.toml"
    )
    records = []
    payload = {"shape": "pull-cargo-supplement", "project": project, "records": records}
    for sample in range(samples):
        scratch = outdir / "scratch" / "cargo"
        writable_rmtree(scratch)
        logs = outdir / "logs" / f"{sample:02d}-cargo"
        logs.mkdir(parents=True, exist_ok=True)
        print(f"{project} cargo supplement: sample {sample + 1}/{samples}", flush=True)
        began = time.monotonic()
        result = run_cargo_pass(scenario, scratch, measurement_env({}), logs)
        records.append({
            "sample": sample, "position": 0, "arm": "cargo", "backend": "cargo",
            "started_monotonic_s": began, "ended_monotonic_s": time.monotonic(),
            "cold_reused": False, "result": result,
        })
        (outdir / "samples.json").write_text(json.dumps(payload, indent=2) + "\n")
    writable_rmtree(outdir / "scratch")
    print("supplement complete")


if __name__ == "__main__":
    main()
