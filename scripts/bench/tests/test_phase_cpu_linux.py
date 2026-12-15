import json
import os
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

from bench.pull import stop_leftovers, wait_for_free_space

HELPER = Path(__file__).resolve().parent.parent / "phase_cpu_linux.py"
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

    def test_a_build_killed_by_a_signal_kills_the_helper_the_same_way(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            done = self.measure(
                Path(temporary),
                [sys.executable, "-c", "import os, signal; os.kill(os.getpid(), signal.SIGTERM)"],
            )
            self.assertEqual(done.returncode, -signal.SIGTERM)

    def test_a_leftover_that_ignores_termination_is_gone_and_named(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            scratch = Path(temporary) / "arm"
            ready = Path(temporary) / "ready"
            stubborn = subprocess.Popen(
                [sys.executable, "-c",
                 "import signal, sys, time\nsignal.signal(signal.SIGTERM, signal.SIG_IGN)\n"
                 "open(sys.argv[1], 'w').close()\ntime.sleep(60)\n", str(ready)],
                env=dict(os.environ, CACHE_DIR=str(scratch / "cache")),
            )
            try:
                while not ready.exists():
                    time.sleep(0.01)
                named = stop_leftovers(scratch.resolve(), grace_s=0.2)
                self.assertEqual(stubborn.wait(timeout=5), -signal.SIGKILL)
            finally:
                stubborn.kill()
                stubborn.wait()
            self.assertEqual([entry.rsplit(":", 1)[1] for entry in named or []], [str(stubborn.pid)])

    def test_a_pass_does_not_start_below_the_free_space_floor(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            wait_for_free_space(Path(temporary), 0, patience_s=0)
            with self.assertRaisesRegex(ValueError, "below the 1000000000 GiB floor"):
                wait_for_free_space(Path(temporary), 10**9, patience_s=0)


if __name__ == "__main__":
    unittest.main()
