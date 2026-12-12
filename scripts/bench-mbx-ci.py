#!/usr/bin/env python3
"""Dependency-free CI-shaped smoke; see campaigns/mbx/README.md.

Not a performance gate: verify reports and actual compiler work before using
the times as evidence of shared incremental reuse. No network setup is timed.
"""
import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import signal
import statistics
import subprocess
import sys
import time
from pathlib import Path

ARMS = ("cargo", "kache", "mbx", "mbx-state-off")


def checked(command, env=None, cwd=None, timeout=30):
    return subprocess.check_output(command, env=env, cwd=cwd, text=True, timeout=timeout).strip()


def identity(path):
    with path.open("rb") as stream:
        return {"path": str(path), "sha256": hashlib.file_digest(stream, "sha256").hexdigest()}


def clear_target(target):
    if target.exists():
        # Cache outputs can be hardlinked into the store. Never chmod files.
        for directory, _, _ in os.walk(target):
            os.chmod(directory, 0o700)
        shutil.rmtree(target)


def allocated(path):
    if not path.exists():
        return 0
    return int(checked(["du", "-sk", str(path)]).split()[0]) * 1024


def fixture(work, modules):
    (work / "src").mkdir(parents=True)
    (work / "middle" / "src").mkdir(parents=True)
    (work / "Cargo.toml").write_text(
        '[package]\nname="shootout"\nversion="0.1.0"\nedition="2021"\n'
        '[workspace]\nmembers=["middle"]\n'
        '[dependencies]\nmiddle={path="middle"}\n'
    )
    (work / "middle" / "Cargo.toml").write_text(
        '[package]\nname="middle"\nversion="0.1.0"\nedition="2021"\n'
    )
    declarations = []
    calls = []
    for n in range(modules):
        name = f"m{n}"
        declarations.append(f"mod {name};")
        calls.append(f"{name}::value()")
        (work / "middle" / "src" / f"{name}.rs").write_text(
            f"#[inline(never)] pub fn value() -> u64 {{ {n} }}\n"
        )
    (work / "middle" / "src" / "lib.rs").write_text(
        "\n".join(declarations) + "\npub fn sum() -> u64 { " + " + ".join(calls) + " }\n"
    )


def write_if_changed(path, text):
    if not path.exists() or path.read_text() != text:
        path.write_text(text)


def source(work, app_edit, lib_edit):
    # An application-only edit must not touch the library's mtime (or vice versa).
    write_if_changed(work / "src" / "main.rs",
                     'fn main() { println!("{}", middle::sum() + ' + str(app_edit) + "); }\n")
    write_if_changed(work / "middle" / "src" / "m0.rs",
                     f"#[inline(never)] pub fn value() -> u64 {{ {lib_edit} }}\n")


def environment(args, root, arm):
    home = root / "home"
    home.mkdir()
    for name in ("cargo", "config", "xdg-cache", "xdg-data", "tmp", "runtime"):
        (home / name).mkdir(mode=0o700)
    config = root / "kache.toml"
    config.write_text("")
    # Deliberately do not inherit host Cargo config, cache settings, credentials,
    # compiler wrappers, CI toggles, or compiler flags.
    env = {
        "HOME": str(home),
        "PATH": str(args.cargo.parent) + os.pathsep + os.defpath + os.pathsep + "/usr/local/bin",
        "CARGO_HOME": str(home / "cargo"),
        "XDG_CONFIG_HOME": str(home / "config"),
        "XDG_CACHE_HOME": str(home / "xdg-cache"),
        "XDG_DATA_HOME": str(home / "xdg-data"),
        "XDG_RUNTIME_DIR": str(home / "runtime"),
        "TMPDIR": str(home / "tmp"),
        "RUSTC": str(args.rustc),
        "CARGO_TARGET_DIR": str(root / "target"),
        "CARGO_INCREMENTAL": "0",
        "CARGO_NET_OFFLINE": "true",
        "CARGO_TERM_COLOR": "never",
        "CI": "1",
        "LC_ALL": "C",
    }
    if arm == "kache":
        env.update(KACHE_CONFIG=str(config), KACHE_HOST_CONFIG="",
                   KACHE_CACHE_DIR=str(root / "store"),
                   KACHE_RUNTIME_DIR=str(root / "runtime"),
                   KACHE_LOCAL_ONLY="1", MBX_DISABLE="1")
    elif arm.startswith("mbx"):
        env.update(MBX_CACHE_DIR=str(root / "store"), MBX_REMOTE_URL="",
                   MBX_GC_MIN_FREE_SIZE="1GiB")
        if arm == "mbx-state-off":
            env["MBX_SHARED_INCREMENTAL"] = "0"
    else:
        env["MBX_DISABLE"] = "1"
    return env


def wipe_live_sessions(store):
    incremental = store / "incremental"
    if not incremental.exists():
        return
    sessions = sorted((p for p in incremental.rglob("s-*") if p.is_dir()),
                      key=lambda p: len(p.parts), reverse=True)
    for session in sessions:
        if session.exists():
            shutil.rmtree(session)
    for lock in incremental.rglob("*.lock"):
        lock.unlink()


def run_logged(command, env, work, log, timeout):
    with log.open("w") as output:
        started = time.monotonic()
        proc = subprocess.Popen(command, env=env, cwd=work, stdout=output,
                                stderr=subprocess.STDOUT, start_new_session=True)
        try:
            rc = proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            proc.wait()
            raise RuntimeError(f"timeout: {log}")
        wall = time.monotonic() - started
    if rc:
        raise RuntimeError(f"exit {rc}: {log}")
    return wall


def sample(args, root, arm):
    root.mkdir()
    work = root / "workspace"
    target = root / "target"
    store = root / "store"
    fixture(work, args.modules)
    source(work, 0, 0)
    env = environment(args, root, arm)
    subprocess.run([str(args.cargo), "generate-lockfile", "--offline"],
                   cwd=work, env=env, check=True, timeout=args.timeout)
    cargo_args = ["build", "--locked", "--offline", "--jobs", str(args.jobs)]
    if arm == "cargo":
        command = [str(args.cargo), *cargo_args]
    elif arm == "kache":
        command = [str(args.kache), "cargo", "--", *cargo_args]
    else:
        command = [str(args.mbx), *cargo_args]
    rows = {}
    try:
        phases = (
            ("cold", False, 0, 0),
            ("same_source_fresh_target", True, 0, 0),
            ("app_edit_fresh_target", True, 1, 0),
            ("library_edit_fresh_target", True, 1, 7),
            ("revert_fresh_target", True, 0, 0),
            ("noop", False, 0, 0),
        )
        previous = (0, 0)
        for name, fresh, app_edit, lib_edit in phases:
            if fresh:
                clear_target(target)
                if target.exists():
                    raise RuntimeError("fresh target still exists")
                if arm.startswith("mbx"):
                    wipe_live_sessions(store)
            if previous != (app_edit, lib_edit):
                source(work, app_edit, lib_edit)
            previous = (app_edit, lib_edit)
            log = root / f"{name}.log"
            report = root / f"{name}.stats.json"
            phase_env = dict(env)
            if arm.startswith("mbx"):
                phase_env["MBX_STATS_REPORT"] = str(report)
            wall = run_logged(command, phase_env, work, log, args.timeout)
            expected = args.modules * (args.modules - 1) // 2 + app_edit + lib_edit
            actual = checked([str(target / "debug" / "shootout")], env=env, cwd=work)
            if actual != str(expected):
                raise RuntimeError(f"{arm}/{name}: expected {expected}, got {actual}")
            if arm == "kache":
                report.write_text(checked([str(args.kache), "stats", "--json"], env=env, cwd=work))
            if arm != "cargo" and name != "noop":
                if not report.is_file():
                    raise RuntimeError(f"missing cache report: {report}")
                json.loads(report.read_text())
            rows[name] = {"wall_s": wall, "semantic_output": actual,
                          "store_allocated_bytes": allocated(store),
                          "target_allocated_bytes": allocated(target),
                          "filesystem_free_bytes": shutil.disk_usage(root).free,
                          "log": str(log.relative_to(args.output)),
                          "stats": str(report.relative_to(args.output)) if report.is_file() else None}
            (root / "phases.json").write_text(json.dumps(rows, indent=2) + "\n")
    finally:
        if arm == "kache":
            failed = sys.exc_info()[0] is not None
            try:
                run_logged([str(args.kache), "daemon", "stop"], env, work,
                           root / "daemon-stop.log", min(args.timeout, 30))
            except (OSError, RuntimeError) as error:
                if not failed:
                    raise
                print(f"cleanup also failed: {error}", file=sys.stderr)
    return rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("kache", "mbx", "cargo", "rustc", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--kache-revision", required=True, help="source SHA of both fork binaries")
    parser.add_argument("--samples", type=int, default=3)
    parser.add_argument("--modules", type=int, default=128)
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--timeout", type=int, default=180)
    args = parser.parse_args()
    if min(args.samples, args.modules, args.jobs, args.timeout) < 1:
        parser.error("samples, modules, jobs and timeout must be positive")
    if not re.fullmatch("[0-9a-f]{40}", args.kache_revision):
        parser.error("--kache-revision must be a full Git SHA")
    for name in ("kache", "mbx", "cargo", "rustc", "output"):
        setattr(args, name, getattr(args, name).resolve())
    engine = args.kache.with_name("kache-engine")
    for path in (args.kache, engine, args.mbx, args.cargo, args.rustc):
        if not path.is_file() or not os.access(path, os.X_OK):
            parser.error(f"not an executable: {path}")
    mbx_version = checked([str(args.mbx), "--version"])
    if not re.search(r"\b2\.0\.0\b(?![-.])", mbx_version):
        parser.error(f"expected released mbx 2.0.0, got {mbx_version}")
    # Cargo searches ancestors for config, even with a clean CARGO_HOME.
    # Never let a parent repository silently inject flags or a wrapper.
    for parent in (args.output, *args.output.parents):
        for name in ("config", "config.toml"):
            if (parent / ".cargo" / name).exists():
                parser.error(f"output is below a Cargo config: {parent}; use a fresh directory outside the repository")
    args.output.mkdir(parents=True, exist_ok=False)
    results = {
        "qualification": "preliminary smoke; inspect stats for cache/state reuse",
        "kache_revision_declared": args.kache_revision,
        "host": platform.platform(), "machine": platform.machine(),
        "cpu_count": os.cpu_count(), "jobs": args.jobs, "modules": args.modules,
        "cargo": checked([str(args.cargo), "--version"]),
        "rustc": checked([str(args.rustc), "-vV"]),
        "kache_version": checked([str(args.kache), "--version"]),
        "mbx_version": mbx_version,
        "binaries": {p.name: identity(p) for p in (args.kache, engine, args.mbx, args.cargo, args.rustc)},
        "samples": [],
    }
    (args.output / "results.json").write_text(json.dumps(results, indent=2) + "\n")
    for i in range(args.samples):
        order = ARMS[i % len(ARMS):] + ARMS[:i % len(ARMS)]
        for arm in order:
            root = args.output / f"{i:03}-{arm}"
            rows = sample(args, root, arm)
            results["samples"].append({"trial": i, "arm": arm, "phases": rows})
            (args.output / "results.json").write_text(json.dumps(results, indent=2) + "\n")
            print(f"sample {i} {arm}: done", flush=True)
    print("Preliminary wall seconds (median [min, max]); cache evidence not yet qualified")
    for phase in results["samples"][0]["phases"]:
        for arm in ARMS:
            times = [s["phases"][phase]["wall_s"] for s in results["samples"] if s["arm"] == arm]
            print(f"{phase:27} {arm:15} {statistics.median(times):.3f} [{min(times):.3f}, {max(times):.3f}]")


if __name__ == "__main__":
    main()
