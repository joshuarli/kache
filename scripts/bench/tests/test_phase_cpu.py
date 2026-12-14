"""A measured phase owns the CPU of its process tree and of its arm's daemons."""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HELPER = Path(__file__).resolve().parent.parent / "phase_cpu.py"
BURN = "import time\nend = time.process_time() + {seconds}\nwhile time.process_time() < end:\n    pass\n"
SERVE = (
    "import sys, time\n"
    "go = sys.argv[1]\n"
    "while not __import__('os').path.exists(go):\n"
    "    time.sleep(0.01)\n"
    + BURN.format(seconds=0.4)
    + "open(go + '.done', 'w').close()\n"
    "time.sleep(30)\n"
)
BUILD = (
    "import os, sys, time\n"
    "go = sys.argv[1]\n"
    "open(go, 'w').close()\n"
    "while not os.path.exists(go + '.done'):\n"
    "    time.sleep(0.01)\n"
    + BURN.format(seconds=0.2)
)


@unittest.skipUnless(sys.platform == "linux", "daemons are found through /proc")
class PhaseCpuTests(unittest.TestCase):
    def measure(self, scratch: Path, command: list[str]) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, "-I", str(HELPER), "--out", str(scratch / "cpu.jsonl"),
             "--scratch", str(scratch), "--", *command],
            capture_output=True, text=True, check=False, timeout=60,
        )

    def test_counts_the_build_tree_and_only_the_arms_own_daemons(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            scratch = Path(temporary) / "arm"
            scratch.mkdir()
            go = scratch / "go"
            daemon = subprocess.Popen(
                [sys.executable, "-c", SERVE, str(go)],
                env=dict(os.environ, CACHE_DIR=str(scratch / "cache")),
            )
            stranger = subprocess.Popen(
                [sys.executable, "-c", BURN.format(seconds=1.0) + "time.sleep(30)\n"]
            )
            try:
                done = self.measure(scratch, [sys.executable, "-c", BUILD, str(go)])
            finally:
                for process in (daemon, stranger):
                    process.kill()
                    process.wait()
            self.assertEqual(done.returncode, 0, done.stderr)
            (record,) = map(json.loads, (scratch / "cpu.jsonl").read_text().splitlines())
            self.assertGreaterEqual(record["client_cpu_s"], 0.18)
            self.assertLess(record["client_cpu_s"], 1.0)
            self.assertEqual([d["pid"] for d in record["daemons"]], [daemon.pid])
            self.assertGreaterEqual(record["daemon_cpu_s"], 0.35)
            self.assertLess(record["daemon_cpu_s"], 0.9)
            self.assertGreater(record["daemons"][0]["peak_rss_kib"], 0)

    def test_the_build_exit_status_is_preserved(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            done = self.measure(Path(temporary), [sys.executable, "-c", "raise SystemExit(7)"])
            self.assertEqual(done.returncode, 7)


if __name__ == "__main__":
    unittest.main()
