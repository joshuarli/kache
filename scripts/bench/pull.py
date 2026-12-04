"""Paired pull-shape lanes: next-commit rebuilds against a seeded store.

`bench.short` measures cold/warm cache reuse; this drives the pull shape the
mr-boxington shootout is about: seed the store at one commit, drop the runner,
rebuild at the child commit. The same engine binary runs every arm and writes
the results; this driver only randomizes arm order, isolates scratch, and
preserves the raw records, reusing the package's design randomization and
measurement primitives so the samples stay consumable by `bench.stats` and
`bench.inference`.

Every sample is a full fresh-runner pass — cold seed build, then the pull
build — because upstream's per-job methodology is a fresh runner each time,
and because the cold passes double as the cold-overhead comparison. There is
no cold reuse, so `cold_every` is fixed at one block per sample.

    scripts/bench-pull.py --project hk --samples 5 \
        --engine target/release/kache-scenario \
        --kache target/release/kache --mbx path/to/mbx \
        --output /var/tmp/mbx-lanes/hk-pull/run-01
"""

import argparse
import json
import os
import platform
import secrets
import shutil
import subprocess
import sys
import time
from pathlib import Path

from .design import ordered, plan
from .engine import run_measurement, tool_path
from .stats import summarize

PASS_TIMEOUT = 5400

SCENARIOS = {
    "kache": "bench-{project}-pull-perf",
    "mbx": "bench-{project}-pull-mbx",
}


def arm_definitions(args):
    arms = [
        ("base", "kache", args.kache, {}),
        ("head", "mbx", args.mbx, {}),
    ]
    if args.mbx_stateoff:
        arms.append(("mbx-stateoff", "mbx", args.mbx, {"MBX_SHARED_INCREMENTAL": "0"}))
    return [
        (name, backend, tool_path(binary), extra_env)
        for name, backend, binary, extra_env in arms
        if binary
    ]


def measurement_env(extra):
    env = dict(
        os.environ,
        RUSTC_WRAPPER="",
        RUSTC_WORKSPACE_WRAPPER="",
        RUSTUP_TOOLCHAIN="",
        CI="1",
        MBX_GC_MIN_FREE_SIZE="1GiB",
        MBX_REMOTE_URL="",
    )
    env.update(extra)
    return env


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--project", required=True)
    parser.add_argument("--samples", type=int, default=5)
    parser.add_argument("--engine", type=Path, required=True)
    parser.add_argument("--kache", default="kache")
    parser.add_argument("--mbx")
    parser.add_argument("--mbx-stateoff", action="store_true")
    parser.add_argument("--scenarios", type=Path, default=Path("scenarios"))
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--timeout", type=int, default=PASS_TIMEOUT)
    parser.add_argument("--order-seed", type=int)
    args = parser.parse_args()

    root = args.output.resolve()
    if (root / "samples.json").exists():
        raise ValueError(f"output already contains a run: {root}")
    root.mkdir(parents=True, exist_ok=True)
    arms = arm_definitions(args)
    if len(arms) < 2:
        raise ValueError("pull lanes need both the kache and mbx arms")
    seed = args.order_seed if args.order_seed is not None else secrets.randbits(64)
    design = plan(args.samples, 1, seed, 3)
    records = []
    started = time.monotonic()
    payload = {
        "schema_version": 1,
        "shape": "pull",
        "project": args.project,
        "host": platform.node(),
        "platform": f"{platform.system()} {platform.release()} {platform.machine()}",
        "samples_requested": args.samples,
        "cold_every": 1,
        "randomization": design,
        "records": records,
    }

    def save():
        payload["elapsed_s"] = time.monotonic() - started
        (root / "samples.json").write_text(json.dumps(payload, indent=2) + "\n")

    save()
    try:
        for sample in range(args.samples):
            for position, (arm, backend, binary, extra_env) in enumerate(
                ordered(sample, arms, design)
            ):
                scratch = root / "scratch" / arm
                shutil.rmtree(scratch, ignore_errors=True)
                scenario = SCENARIOS[backend].format(project=args.project)
                command = [
                    str(args.engine.resolve()),
                    "--cache-backend",
                    backend,
                    f"--{backend}",
                    binary,
                    "--scenarios",
                    str(args.scenarios.resolve()),
                    "--select",
                    f"name:{scenario}",
                    "--profile",
                    scenario,
                    "--work-dir",
                    str(scratch),
                ]
                logs = root / "logs" / f"{sample:02d}-{arm}"
                logs.mkdir(parents=True, exist_ok=True)
                print(
                    f"{args.project}: sample {sample + 1}/{args.samples}, {arm}",
                    flush=True,
                )
                began = time.monotonic()
                try:
                    with (logs / "engine.log").open("w") as stream:
                        run_measurement(
                            command,
                            timeout=args.timeout,
                            env=measurement_env(extra_env),
                            stdout=stream,
                            stderr=subprocess.STDOUT,
                        )
                finally:
                    for artifact in scratch.glob("*"):
                        if artifact.is_file() and artifact.suffix in (
                            ".json",
                            ".log",
                            ".txt",
                        ):
                            shutil.copy2(artifact, logs / artifact.name)
                result = json.loads((scratch / f"{scenario}.json").read_text())
                if not result.get("verdict", {}).get("ok"):
                    raise ValueError(f"sample {sample} {arm}: engine verdict not ok")
                records.append(
                    {
                        "sample": sample,
                        "position": position,
                        "arm": arm,
                        "backend": backend,
                        "started_monotonic_s": began,
                        "ended_monotonic_s": time.monotonic(),
                        "cold_reused": False,
                        "result": result,
                    }
                )
                save()
    except (ValueError, KeyError, OSError, subprocess.SubprocessError) as error:
        payload["error"] = str(error)
        save()
        return 1
    finally:
        shutil.rmtree(root / "scratch", ignore_errors=True)
    try:
        summary = summarize(records, design, phases=("cold", "pull"))
    except ValueError as error:
        payload["summary_error"] = str(error)
        save()
        return 1
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    save()
    return int(bool(summary["failures"]))


if __name__ == "__main__":
    sys.exit(main())
