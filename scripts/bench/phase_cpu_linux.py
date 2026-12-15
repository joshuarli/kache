import argparse
import json
import os
import resource
import signal
import subprocess
import sys
import time
from pathlib import Path
from typing import NamedTuple

TICKS = os.sysconf("SC_CLK_TCK")


class Process(NamedTuple):
    comm: str
    cpu_s: float
    peak_rss_kib: int


def ancestors() -> set[int]:
    seen: set[int] = set()
    pid = os.getpid()
    while pid > 0 and pid not in seen:
        seen.add(pid)
        pid = int(Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[1])
    return seen


def serving(scratch: Path, excluded: set[int]) -> dict[int, Process]:
    needle = os.fsencode(scratch) + b"/"
    found: dict[int, Process] = {}
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit() or int(entry.name) in excluded:
            continue
        try:
            if entry.stat().st_uid != os.getuid():
                continue
            text = (entry / "cmdline").read_bytes() + (entry / "environ").read_bytes()
            if needle not in text:
                continue
            head, tail = (entry / "stat").read_text().rsplit(")", 1)
            ticks = sum(int(field) for field in tail.split()[11:15])
            status = dict(
                line.split(":", 1) for line in (entry / "status").read_text().splitlines()
            )
            peak = status.get("VmHWM", "0 kB").split()[0]
        except (FileNotFoundError, ProcessLookupError, PermissionError):
            continue
        found[int(entry.name)] = Process(head.split("(", 1)[1], ticks / TICKS, int(peak))
    return found


def children_cpu_s() -> float:
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return usage.ru_utime + usage.ru_stime


def die_by(signum: int) -> None:
    if signum not in (signal.SIGKILL, signal.SIGSTOP):
        signal.signal(signum, signal.SIG_DFL)
    os.kill(os.getpid(), signum)


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Run one timed build and append the CPU it cost, cache daemons included. "
        "A daemon is a process whose command line or environment names the scratch directory.",
        epilog="example: phase_cpu_linux.py --out cpu.jsonl --scratch /var/tmp/arm -- cargo build --locked",
    )
    parser.add_argument("--out", type=Path, required=True, help="JSON-lines file to append the record to")
    parser.add_argument("--scratch", type=Path, required=True, help="the arm's scratch directory")
    parser.add_argument("command", nargs="+", help="the build to run; its exit status is kept")
    args = parser.parse_args()
    if sys.platform != "linux":
        parser.error("finding cache daemons needs Linux /proc")

    excluded = ancestors()
    before = serving(args.scratch.resolve(), excluded)
    began_cpu, began = children_cpu_s(), time.monotonic()
    code = subprocess.run(args.command, check=False).returncode
    wall_s = time.monotonic() - began
    client_cpu_s = children_cpu_s() - began_cpu
    after = serving(args.scratch.resolve(), excluded)

    daemons = [
        {
            "pid": pid,
            "comm": process.comm,
            "cpu_s": round(process.cpu_s - (before[pid].cpu_s if pid in before else 0), 2),
            "peak_rss_kib": process.peak_rss_kib,
        }
        for pid, process in sorted(after.items())
    ]
    record = {
        "wall_s": round(wall_s, 3),
        "client_cpu_s": round(client_cpu_s, 2),
        "daemon_cpu_s": round(sum(d["cpu_s"] for d in daemons), 2),
        "client_largest_rss_kib": resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss,
        "daemons": daemons,
        "daemons_lost": len(before.keys() - after.keys()),
        "load_1m": os.getloadavg()[0],
    }
    with args.out.open("a") as stream:
        stream.write(json.dumps(record) + "\n")
    if code < 0:
        die_by(-code)
    return code


if __name__ == "__main__":
    if signal.getsignal(signal.SIGINT) is signal.default_int_handler:
        signal.signal(signal.SIGINT, signal.SIG_DFL)
    sys.exit(main())
