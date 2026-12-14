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
import select
import shutil
import signal
import subprocess
import sys
import time
import tomllib
from pathlib import Path
from typing import Any

from .design import ordered, plan
from .engine import run_measurement, tool_path
from .inference import minimum_blocks
from .phase_cpu_linux import ancestors, serving
from .stats import summarize

PASS_TIMEOUT = 5400
PULL_PHASES = ("cold", "pull")
PHASE_CPU_LOG = "phase-cpu.jsonl"
LEFTOVER_GRACE_S = 10.0

SCENARIOS = {
    "kache": "bench-{project}-pull-perf",
    "mbx": "bench-{project}-pull-mbx",
    "cargo": "bench-{project}-pull-cargo",
}


def arm_definitions(args):
    arms = [
        ("base", "kache", args.kache, {}),
        ("head", "mbx", args.mbx, {}),
    ]
    if args.mbx_stateoff:
        arms.append(("mbx-stateoff", "mbx", args.mbx, {"MBX_SHARED_INCREMENTAL": "0"}))
    if args.cargo_control:
        arms.append(("cargo", "cargo", "cargo", {}))
    return [
        (name, backend, tool_path(binary) if binary != "cargo" else "cargo", extra_env)
        for name, backend, binary, extra_env in arms
        if binary
    ]


def run_cargo_pass(scenario_path, scratch, env, logs):
    """The plain-Cargo control: the scenario's trees and build, no cache tooling.

    Nothing here is a cache measurement; it is the reference wall for the same
    seed-then-child workload the cached arms run, with the same portability
    knobs, so the overhead ratios have a denominator. The store questions do
    not apply, so the result carries the phase walls and the identity fields
    the pairing machinery needs, no more.
    """
    scenario = tomllib.loads(scenario_path.read_text())
    source = scenario["source"]
    scratch.mkdir(parents=True, exist_ok=True)
    mirror = scratch.parent / "cargo-clone-ref"
    if not mirror.exists():
        subprocess.run(
            ["git", "clone", "--mirror", source["repo"], str(mirror)],
            check=True,
            capture_output=True,
        )
    checkout = scratch / "clone"
    subprocess.run(
        ["git", "clone", str(mirror), str(checkout)], check=True, capture_output=True
    )
    subprocess.run(
        ["git", "-C", str(checkout), "checkout", "--detach", source["ref"]],
        check=True,
        capture_output=True,
    )
    for entry in scenario.get("file", []):
        target = checkout / entry["path"]
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(entry["content"])
    build_env = dict(env, CARGO_INCREMENTAL="0", **phase_cpu_command(scratch))
    prepare = scenario.get("prepare")
    if prepare:
        with (logs / "prepare.log").open("w") as stream:
            subprocess.run(
                ["sh", "-c", prepare], cwd=checkout, env=build_env,
                check=True, stdout=stream, stderr=subprocess.STDOUT,
            )

    def build(phase):
        began = time.monotonic()
        with (logs / f"build-{phase}.log").open("w") as stream:
            subprocess.run(
                ["sh", "-c", scenario["build"]], cwd=checkout, env=build_env,
                check=True, stdout=stream, stderr=subprocess.STDOUT,
            )
        return round((time.monotonic() - began) * 1000)

    cold_ms = build("cold")
    subprocess.run(
        ["git", "-C", str(checkout), "checkout", "--detach", source["ref_next"]],
        check=True,
        capture_output=True,
    )
    for entry in scenario.get("file", []):
        (checkout / entry["path"]).write_text(entry["content"])
    shutil.rmtree(checkout / source.get("objdir", "target"), ignore_errors=True)
    pull_ms = build("pull")
    version = subprocess.run(
        ["cargo", "--version"], cwd=checkout, capture_output=True, text=True,
        check=True, env=build_env,
    ).stdout.strip()
    result = {
        "project": scenario["name"],
        "git_ref": source["ref"],
        "ref_next": source["ref_next"],
        "cache_backend": "cargo",
        "cache_tool_version": version,
        "cold": {"wall_ms": cold_ms, "wall_s": cold_ms // 1000},
        "pull": {"wall_ms": pull_ms, "wall_s": pull_ms // 1000},
        "verdict": {"ok": True},
    }
    attach_phase_cpu(result, scratch)
    (scratch / f"{scenario['name']}.json").write_text(json.dumps(result, indent=2) + "\n")
    return result




def writable_rmtree(path):
    """Remove a tree that may hold read-only cache objects: mbx stores its
    CAS read-only, and shutil.rmtree cannot unlink inside an unwritable
    directory, so walk once making directories writable first."""
    if not path.exists():
        return
    for root, dirs, _files in os.walk(path):
        try:
            os.chmod(root, 0o755)
        except OSError:
            pass
        for d in dirs:
            try:
                os.chmod(os.path.join(root, d), 0o755)
            except OSError:
                pass
    shutil.rmtree(path, ignore_errors=True)


def tree_bytes(path):
    """Sum the apparent size of every file under path, counting hardlinked
    files once per link within the tree: the store's disk footprint is what
    the CI archive would carry, and within one tree each link is a member."""
    total = 0
    if not path.exists():
        return total
    stack = [path]
    while stack:
        current = stack.pop()
        try:
            entries = list(os.scandir(current))
        except OSError:
            continue
        for entry in entries:
            try:
                if entry.is_dir(follow_symlinks=False):
                    stack.append(Path(entry.path))
                elif entry.is_file(follow_symlinks=False):
                    total += entry.stat(follow_symlinks=False).st_size
            except OSError:
                continue
    return total


def phase_cpu_command(scratch: Path) -> dict[str, str]:
    if sys.platform != "linux":
        return {}
    helper = Path(__file__).with_name("phase_cpu_linux.py")
    words = [sys.executable, "-I", helper, "--out", scratch / PHASE_CPU_LOG, "--scratch", scratch, "--"]
    if any(any(c.isspace() for c in str(word)) for word in words):
        raise ValueError("phase CPU accounting needs paths without whitespace")
    return {"BENCH_PHASE_CPU": " ".join(map(str, words))}


def attach_phase_cpu(result: dict[str, Any], scratch: Path) -> None:
    log = scratch / PHASE_CPU_LOG
    if sys.platform != "linux":
        return
    records = [json.loads(line) for line in log.read_text().splitlines()]
    if len(records) != len(PULL_PHASES):
        raise ValueError(f"expected one CPU record per phase, found {len(records)}")
    for phase, record in zip(PULL_PHASES, records, strict=True):
        result[phase]["cpu"] = record


def allocated_bytes(path: Path) -> int:
    seen: set[tuple[int, int]] = set()
    total = 0

    def fail(error: OSError) -> None:
        raise error

    for root, dirs, files in os.walk(path, onerror=fail):
        for name in (*dirs, *files):
            entry = os.lstat(os.path.join(root, name))
            identity = (entry.st_dev, entry.st_ino)
            if identity not in seen:
                seen.add(identity)
                total += entry.st_blocks * 512
    return total


def archive_bytes(path: Path) -> int:
    with subprocess.Popen(["tar", "-C", path, "-cf", "-", "."], stdout=subprocess.PIPE) as tar:
        with subprocess.Popen(
            ["zstd", "-q", "-3", "-c"], stdin=tar.stdout, stdout=subprocess.PIPE
        ) as zstd:
            total = sum(len(chunk) for chunk in iter(lambda: zstd.stdout.read(1 << 20), b""))
    if tar.returncode or zstd.returncode:
        raise ValueError(f"archiving {path} failed: tar {tar.returncode}, zstd {zstd.returncode}")
    return total


def footprint(scratch: Path) -> dict[str, int]:
    cache = scratch / "cache"
    sizes = {"arm_allocated_bytes": allocated_bytes(scratch)}
    if cache.exists():
        sizes |= {
            "cache_apparent_bytes": tree_bytes(cache),
            "cache_allocated_bytes": allocated_bytes(cache),
            "cache_archive_zstd_bytes": archive_bytes(cache),
        }
    return sizes


def stop_leftovers(scratch: Path, grace_s: float = LEFTOVER_GRACE_S) -> list[str] | None:
    if sys.platform != "linux":
        return None
    leftovers = serving(scratch, ancestors())
    handles: list[int] = []
    try:
        for pid in leftovers:
            try:
                handles.append(os.pidfd_open(pid))
            except ProcessLookupError:
                pass
        running = set(handles)
        for signum in (signal.SIGTERM, signal.SIGKILL):
            for handle in running:
                try:
                    signal.pidfd_send_signal(handle, signum)
                except ProcessLookupError:
                    pass
            deadline = time.monotonic() + grace_s
            while running and (left := deadline - time.monotonic()) > 0:
                running -= set(select.select(list(running), [], [], left)[0])
    finally:
        for handle in handles:
            os.close(handle)
    return [f"{process.comm}:{pid}" for pid, process in leftovers.items()]


def wait_for_free_space(
    path: Path, floor_gib: int, patience_s: float = 21600, poll_s: float = 60
) -> None:
    deadline = time.monotonic() + patience_s
    while (free := shutil.disk_usage(path).free) < floor_gib << 30:
        if time.monotonic() >= deadline:
            raise ValueError(f"{free >> 30} GiB free, below the {floor_gib} GiB floor")
        print(f"waiting for free space: {free >> 30} GiB free, floor {floor_gib}", flush=True)
        time.sleep(poll_s)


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
    parser.add_argument("--samples", type=int, default=minimum_blocks(len(PULL_PHASES)))
    parser.add_argument("--engine", type=Path, required=True)
    parser.add_argument("--kache", default="kache")
    parser.add_argument("--min-free-gib", type=int, default=0, help="wait before a pass below this")
    parser.add_argument("--mbx")
    parser.add_argument("--mbx-stateoff", action="store_true")
    parser.add_argument("--cargo-control", action="store_true")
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
    design = plan(args.samples, 1, seed, len(PULL_PHASES))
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
                writable_rmtree(scratch)
                wait_for_free_space(root, args.min_free_gib)
                scenario = SCENARIOS[backend].format(project=args.project)
                if backend == "cargo":
                    logs = root / "logs" / f"{sample:02d}-{arm}"
                    logs.mkdir(parents=True, exist_ok=True)
                    print(
                        f"{args.project}: sample {sample + 1}/{args.samples}, {arm}",
                        flush=True,
                    )
                    began = time.monotonic()
                    result = run_cargo_pass(
                        args.scenarios.resolve() / scenario / "scenario.toml",
                        scratch,
                        measurement_env(extra_env),
                        logs,
                    )
                    result["leftover_processes"] = stop_leftovers(scratch)
                    result["footprint"] = footprint(scratch)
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
                    writable_rmtree(scratch)
                    continue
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
                            env=measurement_env(extra_env | phase_cpu_command(scratch)),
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
                attach_phase_cpu(result, scratch)
                result["leftover_processes"] = stop_leftovers(scratch)
                result["footprint"] = footprint(scratch)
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
                writable_rmtree(scratch)
    except (ValueError, KeyError, OSError, subprocess.SubprocessError) as error:
        payload["error"] = str(error)
        save()
        return 1
    finally:
        writable_rmtree(root / "scratch")
    try:
        summary = summarize(records, design, phases=PULL_PHASES)
    except ValueError as error:
        payload["summary_error"] = str(error)
        save()
        return 1
    summary["failures"] += [
        f"sample {r['sample']} {r['arm']}: left running {', '.join(r['result']['leftover_processes'])}"
        for r in records
        if r["result"]["leftover_processes"]
    ]
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    save()
    return int(bool(summary["failures"]))


if __name__ == "__main__":
    sys.exit(main())
