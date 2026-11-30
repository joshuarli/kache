import argparse
import collections
import datetime
import hashlib
import json
import os
import platform
import re
import signal
import subprocess
import sys
import threading
import time
import tomllib
from collections.abc import Callable, Iterator
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

SCHEMA = 2
ARMS = ("plain", "gc")
ARM_DIRS = {"plain": "arm-0", "gc": "arm-1"}
ARM_TITLES = {"run": {"plain": "plain", "gc": "gc"}, "shim": {"plain": "off", "gc": "on"}}
FRONTENDS = ("run", "shim")
STORES = ("shared", "per-arm")
TREES = ("a", "b")
UNIT_HASH = re.compile(r"^[0-9a-f]{16}$")
RUSTC_METADATA_TEMP = re.compile(r"^rmeta[A-Za-z0-9]{6}/")
HASHED_FILE = re.compile(r"-([0-9a-f]{16})(?:\.[A-Za-z0-9_]+)*$")
TEST_LINE = re.compile(r"^test (.+?)(?: - should panic)? \.\.\. (ok|FAILED|ignored|timed out|other)(?:, .*)?$")
GC_LINE = re.compile(r"^\s*(Collected|Skipped|Adopted|Interrupted|Clean|Would collect)\s+(.*)$")
SKIPS = (
    ("Cargo held its build-directory lock", "skipped_cargo_lock_held"),
    ("a cargo test, bench or run that kache started is still running there", "skipped_in_use"),
    ("another kache collection held it", "skipped_collector_busy"),
    ("it has no Cargo lock file to hold", "skipped_no_cargo_lock"),
)
PROBLEMS = (
    "could not execute process",
    "No such file or directory",
    "can't find crate",
    "cannot open shared object",
    "Text file busy",
    "failed to run custom build command",
    "found possibly newer version of crate",
    "found invalid metadata files",
)
BLOCKED = "Blocking waiting for file lock"
UNNAMED = "that its log did not name"
START_TIMEOUT = 1800
BUILD_SCRIPT_RUN = "build_script_run"
LINKED_KINDS = frozenset({"proc-macro", "custom-build", "dylib", "cdylib"})
LEASED = ("test", "t", "bench", "run", "r")
STRIPPED_ENV_PREFIXES = ("CARGO_", "KACHE_", "RUSTC", "RUSTDOC", "RUSTFLAGS", "RUSTUP_TOOLCHAIN")
STRIPPED_ENV = ("CARGO", "CARGO_TARGET_DIR")
TOOLCHAIN_ENV_PREFIX = "CARGO_TARGET_"
GIT_ENV = {"GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "safe.directory", "GIT_CONFIG_VALUE_0": "*", "GIT_TERMINAL_PROMPT": "0"}
CANCELLED = threading.Event()
EVERYTHING = {"identity": (None, 0), "segments": [], "since": datetime.datetime.min.replace(tzinfo=datetime.UTC)}


class Failure(Exception):
    pass


class Stopped(Exception):
    def __init__(self, signum: int):
        super().__init__(signal.Signals(signum).name)
        self.signum = signum


def stop_on(signum: int, _frame: object) -> None:
    CANCELLED.set()
    raise Stopped(signum)


def log(text: str) -> None:
    print(f"[{datetime.datetime.now().strftime('%H:%M:%S')}] {text}", flush=True)


def now() -> str:
    return datetime.datetime.now(datetime.UTC).isoformat(timespec="seconds")


def load_config(path: str) -> dict:
    config = json.loads(Path(path).read_text())
    required = ("project", "repo", "head", "commits", "toolchain", "jobs", "cargo_env", "kache_max_size", "min_free_gib", "commands", "test_suite", "runs", "concurrent")
    missing = [key for key in required if key not in config]
    if missing:
        raise Failure(f"{path} lacks {', '.join(missing)}")
    return config


def git(args: list[str], cwd: Path) -> str:
    env = dict(os.environ)
    env.update(GIT_ENV)
    done = subprocess.run(["git", *args], cwd=cwd, env=env, capture_output=True, text=True, check=False)
    if done.returncode != 0:
        raise Failure(f"git {' '.join(args)} in {cwd} failed: {done.stderr.strip()}")
    return done.stdout.strip()


def checkout(tree: Path, commit: str) -> None:
    git(["checkout", "--quiet", "--detach", "--force", commit], tree)
    if (tree / ".gitmodules").exists():
        raise Failure(f"{tree} has submodules at {commit}, which this harness does not check out")


def clone_checkout(source: Path, dest: Path, commit: str) -> None:
    git(["clone", "--quiet", "--shared", "--no-checkout", str(source), str(dest)], source.parent)
    checkout(dest, commit)


def first_parent_commits(source: Path, head: str, count: int) -> list[tuple[str, str]]:
    git(["cat-file", "-e", head + "^{commit}"], source)
    lines = git(["log", "--first-parent", "--reverse", f"-n{count}", "--format=%H%x09%s", head], source).splitlines()
    if len(lines) != count:
        raise Failure(f"{head} has {len(lines)} first-parent commits, not {count}")
    return [(sha, subject) for sha, subject in (line.split("\t", 1) for line in lines)]


def changes_between(source: Path, older: str | None, newer: str) -> dict | None:
    if older is None:
        return None
    files = [name for name in git(["diff", "--name-only", older, newer], source).splitlines() if name]
    return {
        "files": len(files),
        "lockfile": any(name == "Cargo.lock" or name.endswith("/Cargo.lock") for name in files),
        "manifests": sum(1 for name in files if name == "Cargo.toml" or name.endswith("/Cargo.toml")),
    }


def plan_steps(commits: list[tuple[str, str]], run: dict) -> list[dict]:
    first, steps = run["first"], run["steps"]
    if first < 1 or first + steps - 1 > len(commits):
        raise Failure(f"steps {first}..{first + steps - 1} are outside the {len(commits)} pinned commits")
    switch = run.get("switch")
    plan: list[dict] = []
    for index in range(first, first + steps):
        plan.append({"kind": "commit", "index": index})
        if switch and index == switch["after"]:
            plan.append({"kind": "switch", "index": index - switch["back"]})
            plan.append({"kind": "return", "index": index})
    last = len(plan)
    for number, step in enumerate(plan, start=1):
        step["commit"], step["subject"] = commits[step["index"] - 1]
        step["step"] = number
        marks = {"first": number == 1, "last": number == last, "switch": step["kind"] == "switch", "return": step["kind"] == "return"}
        step["tests"] = any(marks[name] for name in run["tests"])
    return plan


def inherited_cargo_configs(path: Path) -> list[str]:
    found = []
    for directory in [path, *path.parents]:
        for name in ("config.toml", "config"):
            config = directory / ".cargo" / name
            if not config.is_file():
                continue
            with open(config, "rb") as file:
                replacement = tomllib.load(file).get("source", {}).get("crates-io", {}).get("replace-with")
            if replacement:
                raise Failure(f"{config} replaces crates.io with {replacement} for builds under {path}; use a work directory outside that tree so that the registry is crates.io")
            found.append(str(config))
    return found


def socket_path(store: Path) -> Path | None:
    if len(str(store / "daemon.sock")) <= 90:
        return None
    short = Path.home() / ".s"
    short.mkdir(mode=0o700, exist_ok=True)
    return short / f"kache-cgc-{hashlib.sha256(str(store).encode()).hexdigest()[:10]}.sock"


def toolchain_env() -> dict[str, str]:
    return {key: value for key, value in os.environ.items() if key.startswith(TOOLCHAIN_ENV_PREFIX) and key not in STRIPPED_ENV}


def base_env(config: dict, kache: Path, cargo_home: Path, kache_config: Path, layout: str, shims: Path) -> dict[str, str]:
    env = {key: value for key, value in os.environ.items() if not key.startswith(STRIPPED_ENV_PREFIXES) and key not in STRIPPED_ENV}
    env.update(toolchain_env())
    env.update(config["cargo_env"])
    env.update({
        "PATH": f"{shims}{os.pathsep}{env.get('PATH', '')}",
        "CARGO_HOME": str(cargo_home),
        "CARGO_NET_GIT_FETCH_WITH_CLI": "false",
        "CARGO_TERM_COLOR": "never",
        "CARGO_BUILD_JOBS": str(config["jobs"]),
        "RUSTUP_TOOLCHAIN": config["toolchain"],
        "RUSTC_WRAPPER": str(kache),
        "KACHE_HOST_CONFIG": "",
        "KACHE_CONFIG": str(kache_config),
        "KACHE_MAX_SIZE": config["kache_max_size"],
        "KACHE_EXPLAIN_MISS": "1",
    })
    if layout == "legacy":
        env["CARGO_UNSTABLE_BUILD_DIR_NEW_LAYOUT"] = "false"
    elif layout != "per-unit":
        raise Failure(f"layout {layout} is neither per-unit nor legacy")
    return env


def store_env(env: dict[str, str], store: Path) -> dict[str, str]:
    env = dict(env)
    env["KACHE_CACHE_DIR"] = str(store)
    socket = socket_path(store)
    if socket is not None:
        env["KACHE_SOCKET_PATH"] = str(socket)
    return env


def make_shims(directory: Path, kache: Path) -> Path:
    directory.mkdir(parents=True, exist_ok=True)
    (directory / ".kache-shims").write_text("kache toolchain shims for the cargo-gc replay\n")
    shim = directory / "cargo"
    if shim.is_symlink() or shim.exists():
        shim.unlink()
    shim.symlink_to(kache)
    return shim


def output(argv: list, cwd: Path | None, env: dict[str, str] | None) -> str:
    done = subprocess.run([str(arg) for arg in argv], cwd=cwd, env=env, capture_output=True, text=True, check=False)
    if done.returncode != 0:
        raise Failure(f"{' '.join(map(str, argv))} failed ({done.returncode}): {done.stderr.strip()[-2000:]}")
    return done.stdout.strip()


def allocated_bytes(path: Path) -> int:
    if not path.exists():
        return 0
    return int(output(["du", "-sk", path], None, None).split()[0]) * 1024


def filesystem_bytes(path: Path) -> dict[str, int]:
    stats = os.statvfs(path)
    return {"used": (stats.f_blocks - stats.f_bfree) * stats.f_frsize, "free": stats.f_bavail * stats.f_frsize}


def used_bytes(path: Path) -> int:
    if sys.platform == "linux":
        subprocess.run(["sync", "-f", str(path)], check=False)
    else:
        os.sync()
    return filesystem_bytes(path)["used"]


def mounts() -> list[tuple[str, str]]:
    table = Path("/proc/self/mounts")
    if table.exists():
        fields = [line.split() for line in table.read_text().splitlines()]
        return [(entry[1].replace("\\040", " "), entry[2]) for entry in fields if len(entry) >= 3]
    found = [re.match(r"^\S+ on (.+?) \(([^,)]+)", line) for line in output(["mount"], None, None).splitlines()]
    return [(match.group(1), match.group(2)) for match in found if match]


def filesystem_type(path: Path) -> str:
    best, kind = "", "unknown"
    resolved = str(path.resolve())
    for mount, fstype in mounts():
        inside = resolved == mount or resolved.startswith(mount.rstrip("/") + "/")
        if inside and len(mount) > len(best):
            best, kind = mount, fstype
    return kind


def package_name(package_id: str) -> str:
    url, _, fragment = package_id.rpartition("#")
    if "@" in fragment:
        return fragment.split("@", 1)[0]
    return url.split("?", 1)[0].rstrip("/").rsplit("/", 1)[-1]


def disk_units(target: Path) -> set[str]:
    units = set()
    if not target.is_dir():
        return units
    for profile in target.iterdir():
        build = profile / "build"
        if build.is_dir():
            for package in build.iterdir():
                if package.is_dir():
                    for unit in package.iterdir():
                        if UNIT_HASH.match(unit.name) and unit.is_dir():
                            units.add(f"{profile.name}/build/{package.name}/{unit.name}")
        fingerprints = profile / ".fingerprint"
        if fingerprints.is_dir():
            for unit in fingerprints.iterdir():
                units.add(f"{profile.name}/.fingerprint/{unit.name}")
    return units


def legacy_unit(profile: Path, unit_hash: str) -> str | None:
    matches = sorted((profile / ".fingerprint").glob(f"*-{unit_hash}"))
    return f"{profile.name}/.fingerprint/{matches[0].name}" if len(matches) == 1 else None


def unit_of_path(target: Path, path: str | Path) -> str | None:
    try:
        parts = Path(path).resolve().relative_to(target.resolve()).parts
    except ValueError:
        return None
    if len(parts) >= 4 and parts[1] == "build" and UNIT_HASH.match(parts[3]):
        return f"{parts[0]}/build/{parts[2]}/{parts[3]}"
    if len(parts) >= 3 and parts[1] == "deps":
        found = HASHED_FILE.search(parts[-1])
        if found:
            return legacy_unit(target / parts[0], found.group(1))
    return None


def unit_of_artifact(target: Path, message: dict) -> str | None:
    paths = list(message.get("filenames") or [])
    if message.get("executable"):
        paths.append(message["executable"])
    for path in paths:
        unit = unit_of_path(target, path)
        if unit:
            return unit
    for path in paths:
        uplifted = Path(path)
        if not uplifted.exists():
            continue
        inode = uplifted.stat().st_ino
        profile = uplifted.parent
        candidates = list(profile.glob(f"build/{package_name(message['package_id'])}/*/out/{uplifted.name}"))
        candidates += list(profile.glob(f"deps/{uplifted.stem}-*{uplifted.suffix}"))
        for candidate in candidates:
            if candidate.stat().st_ino == inode:
                unit = unit_of_path(target, candidate)
                if unit:
                    return unit
    return None


def unit_of_event(target: Path, event: dict) -> str | None:
    paths = list(event.get("rebuilt_paths") or [])
    if event.get("rebuilt_path"):
        paths.append(event["rebuilt_path"])
    for path in paths:
        unit = unit_of_path(target, path)
        if unit:
            return unit
    unit_hash = event.get("unit_id") or ""
    if UNIT_HASH.match(unit_hash) and target.is_dir():
        for profile in target.iterdir():
            for match in profile.glob(f"build/*/{unit_hash}"):
                return f"{profile.name}/build/{match.parent.name}/{unit_hash}"
            if (profile / ".fingerprint").is_dir():
                found = legacy_unit(profile, unit_hash)
                if found:
                    return found
    return None


def links(message: dict) -> bool:
    return bool(message.get("executable")) or bool(LINKED_KINDS & set(message["target"]["kind"]))


def diagnostic_identity(message: dict, tree: Path) -> str:
    diagnostic = message["message"]
    rendered = (diagnostic.get("rendered") or diagnostic["message"]).replace(str(tree.resolve()), "{checkout}")
    package = message["package_id"].replace(tree.resolve().as_uri(), "{checkout}")
    return json.dumps([package, message["target"]["name"], diagnostic["level"], rendered], separators=(",", ":"))


def artifact_identity(message: dict, tree: Path) -> str:
    package = message["package_id"].replace(tree.resolve().as_uri(), "{checkout}")
    target = message["target"]
    key = [package, sorted(target["kind"]), target["name"], message["profile"], sorted(message.get("features") or [])]
    return json.dumps(key, sort_keys=True, separators=(",", ":"))


def event_reason(event: dict) -> str:
    for field in ("passthrough_reason", "skip_reason", "store_error", "lookup_rejection"):
        if event.get(field):
            return f"{field}: {event[field]}"
    return ""


def skip_kind(outcome: str) -> str | None:
    if not outcome.startswith("Skipped "):
        return None
    for phrase, kind in SKIPS:
        if phrase in outcome:
            return kind
    return "skipped_unrecognized"


class EventLog:
    def __init__(self, store: Path):
        self.path = store / "events.jsonl"
        self.archive = store / "events.jsonl.archive"

    def segments(self) -> list[str]:
        return sorted(p.name for p in self.archive.iterdir()) if self.archive.is_dir() else []

    def mark(self) -> dict:
        try:
            stat = self.path.stat()
            identity = (stat.st_ino, stat.st_size)
        except FileNotFoundError:
            identity = (None, 0)
        return {"identity": identity, "segments": self.segments(), "since": datetime.datetime.now(datetime.UTC)}

    def since(self, mark: dict) -> list[dict]:
        try:
            stat = self.path.stat()
        except FileNotFoundError:
            return []
        inode, offset = mark["identity"]
        rotated = stat.st_ino != inode or stat.st_size < offset or self.segments() != mark["segments"]
        with open(self.path, "rb") as events:
            if not rotated:
                events.seek(offset)
            data = events.read()
        since = mark["since"].strftime("%Y-%m-%dT%H:%M:%S")
        found = []
        for raw in data.splitlines():
            try:
                event = json.loads(raw)
            except ValueError:
                continue
            if "result" not in event or (rotated and event.get("ts", "") < since):
                continue
            found.append(event)
        return found


class Invocation:
    def __init__(self, argv: list, cwd: Path, env: dict[str, str], log_path: Path, filesystem: Path | None = None):
        self.argv = [str(arg) for arg in argv]
        self.cwd, self.env, self.log, self.filesystem = cwd, env, log_path, filesystem
        self.artifacts: list[dict] = []
        self.diagnostics: list[dict] = []
        self.other_lines: list[str] = []
        self.started = 0.0
        self.ended = 0.0
        self.exit = -1
        self.seconds = 0.0
        self.cargo_seconds: float | None = None
        self.finished_at: float | None = None
        self.last_stdout_at: float | None = None
        self.first_build_at: float | None = None
        self.used_at_finish: int | None = None
        self.used: dict = {}
        self.events: list[dict] = []
        self.units: dict = {}
        self.warnings: list[str] = []
        self.outcomes: list[str] = []
        self.kache_warnings: list[str] = []
        self.problems: list[str] = []
        self.blocked = 0

    def start(self) -> "Invocation":
        self.log.parent.mkdir(parents=True, exist_ok=True)
        with open(self.log, "w") as stderr:
            self.started = time.monotonic()
            self.process = subprocess.Popen(self.argv, cwd=self.cwd, env=self.env, stdout=subprocess.PIPE, stderr=stderr, text=True, bufsize=1)
        self.reader = threading.Thread(target=self.read, daemon=True)
        self.reader.start()
        return self

    def read(self) -> None:
        stdout = self.process.stdout
        assert stdout is not None
        for line in stdout:
            self.last_stdout_at = time.monotonic()
            message = None
            if line.startswith("{"):
                try:
                    message = json.loads(line)
                except ValueError:
                    message = None
            if message is None:
                self.other_lines.append(line.rstrip("\n"))
            elif message.get("reason") == "compiler-artifact":
                self.artifacts.append(message)
                if not message["fresh"] and self.first_build_at is None:
                    self.first_build_at = time.monotonic()
            elif message.get("reason") == "compiler-message":
                self.diagnostics.append(message)
            elif message.get("reason") == "build-finished":
                self.finished_at = time.monotonic()
                if self.filesystem is not None:
                    self.used_at_finish = filesystem_bytes(self.filesystem)["used"]

    def wait(self) -> "Invocation":
        try:
            self.exit = self.process.wait()
        finally:
            self.ended = time.monotonic()
            self.reader.join()
        self.seconds = self.ended - self.started
        self.cargo_seconds = None if self.finished_at is None else self.finished_at - self.started
        lines = self.log.read_text(errors="replace").splitlines()
        self.warnings = [line for line in lines if "kache cargo-gc:" in line]
        self.outcomes = [match.group(1) + " " + match.group(2) for match in map(GC_LINE.match, lines) if match]
        self.kache_warnings = sorted({line for line in lines if line.startswith("kache: warning:")})
        self.problems = [line for line in lines if line.lstrip().startswith("error") or any(phrase in line for phrase in PROBLEMS)]
        self.blocked = sum(1 for line in lines if BLOCKED in line)
        return self

    def stop(self) -> None:
        if self.process.poll() is None:
            self.process.terminate()

    def built(self) -> int:
        return sum(1 for message in self.artifacts if not message["fresh"])

    def skips(self) -> list[str]:
        return [kind for kind in map(skip_kind, self.outcomes) if kind] + ["skipped_unnamed_units" for warning in self.warnings if UNNAMED in warning]


def shim_argv(shim: Path, args: list[str]) -> list:
    return [shim, args[0], "--message-format", "json", *args[1:]]


def arm_argv(frontend: str, name: str, kache: Path, shim: Path) -> Callable[[list[str]], list]:
    def argv(args: list[str]) -> list:
        if frontend == "shim":
            return shim_argv(shim, args)
        cargo_args = [args[0], "--message-format", "json", *args[1:]]
        if name == "gc":
            return [kache, "cargo-gc", "run", "--", *cargo_args]
        return ["cargo", *cargo_args]

    return argv


def test_outcomes(lines: list[str]) -> collections.Counter:
    found = collections.Counter()
    for line in lines:
        match = TEST_LINE.match(line)
        if match:
            found[f"{match.group(2)} {match.group(1)}"] += 1
    return found


class Arm:
    def __init__(self, name: str, root: Path, store: Path, env: dict[str, str], argv: Callable[[list[str]], list], logs: Path):
        self.name, self.root, self.store, self.argv, self.logs = name, root, store, argv, logs
        self.tree, self.target = root / "checkout", root / "target"
        self.env = store_env(env, store)
        self.env["CARGO_TARGET_DIR"] = str(self.target)
        self.events = EventLog(store)
        self.removed: set[str] = set()

    def invoke(self, args: list[str], label: str) -> Invocation:
        before = disk_units(self.target)
        used_before = used_bytes(self.root)
        mark = self.events.mark()
        run = Invocation(self.argv(args), self.tree, self.env, self.logs / f"{label}-{self.name}.log", self.root).start().wait()
        run.used = {"before": used_before, "finish": run.used_at_finish, "after": used_bytes(self.root)}
        after = disk_units(self.target)
        removed = before - after
        self.removed |= removed
        run.events = self.events.since(mark)
        run.units = {"before": len(before), "after": len(after), "created": len(after - before), "removed": sorted(removed)}
        return run


def compile_events(events: list[dict]) -> list[dict]:
    return [event for event in events if event.get("miss_reason") != "not-a-compile" and event.get("crate_name") != BUILD_SCRIPT_RUN]


def kache_results(events: list[dict]) -> dict[str, int]:
    return dict(collections.Counter(event["result"] for event in compile_events(events)))


def build_script_results(events: list[dict]) -> dict[str, int]:
    return dict(collections.Counter(event["result"] for event in events if event.get("crate_name") == BUILD_SCRIPT_RUN))


def compiled_links(run: Invocation, target: Path, ledger: "Ledger") -> dict[str, int]:
    by_unit = ledger.units_of(target, run.events)
    found = collections.Counter()
    for message in run.artifacts:
        if message["fresh"] or not links(message):
            continue
        unit = unit_of_artifact(target, message)
        event = by_unit.get(unit) if unit else None
        found[event["result"] if event else "unmatched"] += 1
    return dict(found)


def summarize_invocation(run: Invocation, arm: Arm, ledger: "Ledger") -> dict:
    return {
        "exit": run.exit,
        "seconds": round(run.seconds, 3),
        "cargo_seconds": None if run.cargo_seconds is None else round(run.cargo_seconds, 3),
        "collect_seconds": None if run.cargo_seconds is None else round(run.seconds - run.cargo_seconds, 3),
        "artifacts": len(run.artifacts),
        "built": run.built(),
        "kache": kache_results(run.events),
        "build_scripts": build_script_results(run.events),
        "compiler_runs": sum(event.get("compiler_runs") or 0 for event in compile_events(run.events)),
        "links": compiled_links(run, arm.target, ledger),
        "diagnostics": len(run.diagnostics),
        "kache_warnings": run.kache_warnings[:5],
        "gc_warnings": run.warnings,
        "gc_outcomes": run.outcomes,
        "problems": run.problems[:20],
        "used": run.used,
        "units": run.units,
        "log": str(run.log),
    }


class Ledger:
    def __init__(self) -> None:
        self.units_by_key: dict[str, str] = {}
        self.history: dict[str, list[dict]] = {}
        self.stored: dict[Path, set[str]] = {}

    def learn(self, target: Path, events: list[dict]) -> None:
        for event in events:
            unit = unit_of_event(target, event)
            if unit and event.get("cache_key"):
                self.units_by_key[event["cache_key"]] = unit

    def unit(self, target: Path, event: dict) -> str | None:
        return unit_of_event(target, event) or (self.units_by_key.get(event["cache_key"]) if event.get("cache_key") else None)

    def units_of(self, target: Path, events: list[dict]) -> dict[str, dict]:
        found = {}
        for event in events:
            unit = self.unit(target, event)
            if unit:
                found[unit] = event
        return found

    def record(self, arm: Arm, run: Invocation, step: int, label: str) -> None:
        self.record_events(arm.name, arm.target, arm.store, run.events, step, label)

    def remember_stored(self, store: Path, events: list[dict]) -> None:
        stored = self.stored.setdefault(store, set())
        stored.update(event["cache_key"] for event in events if event["result"] in ("miss", "dup") and event.get("cache_key") and not (event.get("skip_reason") or event.get("store_error")))

    def record_events(self, name: str, target: Path, store: Path, events: list[dict], step: int, label: str) -> None:
        self.remember_stored(store, events)
        for unit, event in self.units_of(target, events).items():
            self.history.setdefault(unit, []).append({"step": step, "arm": name, "command": label, "result": event["result"], "reason": event_reason(event)})

    def explain(self, unit: str | None, event: dict | None, store: Path) -> str:
        if event is None:
            return ""
        if event["result"] == "local_hit":
            return "kache hit"
        reason = event_reason(event)
        if reason:
            return reason
        earlier = self.history.get(unit, []) if unit else []
        if earlier and all(entry["result"] in ("passthrough", "skipped") for entry in earlier):
            return f"never stored before: {earlier[-1]['reason']}"
        if event["result"] in ("miss", "dup") and event.get("cache_key") and event["cache_key"] not in self.stored.get(store, set()):
            passed = [entry["reason"] for entry in earlier if entry["result"] == "passthrough"]
            return "no earlier compile stored this key" + (f"; this unit last passed through: {passed[-1]}" if passed else "")
        return ""


def compare(runs: dict[str, Invocation], arms: dict[str, Arm], ledger: Ledger) -> dict:
    everything, built, messages = {}, {}, {}
    for name in ARMS:
        everything[name], built[name], messages[name] = collections.Counter(), collections.Counter(), {}
        for message in runs[name].artifacts:
            key = artifact_identity(message, arms[name].tree)
            everything[name][key] += 1
            if not message["fresh"]:
                built[name][key] += 1
                messages[name][key] = message
    for name in ARMS:
        ledger.learn(arms[name].target, runs[name].events)
    gc_events = ledger.units_of(arms["gc"].target, runs["gc"].events)
    extra = []
    for key in sorted(built["gc"] - built["plain"]):
        unit = unit_of_artifact(arms["gc"].target, messages["gc"][key])
        event = gc_events.get(unit) if unit else None
        extra.append({
            "artifact": json.loads(key)[:3],
            "unit": unit,
            "removed_by_gc": unit in arms["gc"].removed if unit else False,
            "kache": event["result"] if event else None,
            "cache_key": event.get("cache_key") if event else None,
            "explanation": ledger.explain(unit, event, arms["gc"].store),
        })
    plain_only = sorted(built["plain"] - built["gc"])
    same_graph = everything["plain"] == everything["gc"]
    diagnostics = {name: collections.Counter(diagnostic_identity(message, arms[name].tree) for message in runs[name].diagnostics) for name in ARMS}
    same_diagnostics = diagnostics["plain"] == diagnostics["gc"]
    ok = (
        runs["plain"].exit == 0
        and runs["gc"].exit == 0
        and same_graph
        and same_diagnostics
        and not plain_only
        and all(item["removed_by_gc"] and item["explanation"] for item in extra)
        and not runs["plain"].units["removed"]
    )
    return {
        "ok": ok,
        "same_graph": same_graph,
        "same_diagnostics": same_diagnostics,
        "diagnostics_difference": {
            "plain_only": sorted((diagnostics["plain"] - diagnostics["gc"]).elements())[:10],
            "gc_only": sorted((diagnostics["gc"] - diagnostics["plain"]).elements())[:10],
        },
        "graph_difference": {
            "plain_only": sorted((everything["plain"] - everything["gc"]).elements())[:20],
            "gc_only": sorted((everything["gc"] - everything["plain"]).elements())[:20],
        },
        "built_plain_only": [json.loads(key)[:3] for key in plain_only][:50],
        "built_gc_only": extra,
    }


def cargo_gc_report(kache: Path, target: Path, env: dict[str, str]) -> dict | None:
    if not target.exists():
        return None
    document = json.loads(output([kache, "--json", "cargo-gc", "report", "--target-dir", target], None, env))
    keep = ("allocated", "shared", "private", "unknown", "private_by_category")
    return {
        "measurement": document["measurement"],
        "total": {key: document["total"][key] for key in keep},
        "profiles": [{"path": p["path"], "layouts": p["layouts"], "units": p["units"], "bytes": {key: p["bytes"][key] for key in keep}} for p in document["profiles"]],
    }


def save(path: Path, results: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_suffix(path.suffix + ".tmp")
    temporary.write_text(json.dumps(results, indent=1) + "\n")
    temporary.replace(path)


def stop_daemon(kache: Path, env: dict[str, str]) -> dict:
    done = subprocess.run([str(kache), "daemon", "stop"], env=env, capture_output=True, text=True, check=False)
    return {"exit": done.returncode, "output": (done.stdout + done.stderr).strip()[-500:]}


def provenance(kache: Path, env: dict[str, str], tree: Path, kache_rev: str, space: "Workspace") -> dict:
    return {
        "kache": output([kache, "--version"], None, env).splitlines()[0],
        "kache_rev": kache_rev,
        "cargo": output(["cargo", "--version"], tree, env),
        "rustc": output(["rustc", "--version"], tree, env),
        "machine": {"platform": platform.platform(), "machine": platform.machine(), "cpus": os.cpu_count()},
        "filesystem": {name: filesystem_type(root) for name, root in space.roots.items()},
        "inherited_cargo_configs": space.cargo_configs,
        "toolchain_env": toolchain_env(),
        "python": platform.python_version(),
    }


class Workspace:
    def __init__(self, args: argparse.Namespace, config: dict, store: str, kache_config: str, resume: bool = False):
        if store not in STORES:
            raise Failure(f"store {store} is neither shared nor per-arm")
        self.work = Path(args.work).resolve()
        self.results = Path(args.results).resolve()
        self.roots = {name: self.work / ARM_DIRS[name] for name in ARMS}
        self.stores = {name: self.work / "store" if store == "shared" else self.roots[name] / "store" for name in ARMS}
        if resume and not self.results.is_file():
            raise Failure(f"--resume needs the results file {self.results} of an interrupted run")
        if not resume:
            started = [path for path in (self.results, *self.stores.values(), *(root / name for root in self.roots.values() for name in ("checkout", "target", "repo"))) if path.exists()]
            if started:
                raise Failure(f"{started[0]} exists; a run starts from empty target directories and an empty store, or continues with --resume")
        for root in self.roots.values():
            root.mkdir(parents=True, exist_ok=True)
        self.cargo_configs = inherited_cargo_configs(self.work)
        self.source = Path(args.source).resolve()
        if not (self.source / ".git").exists():
            raise Failure(f"{self.source} is not a git checkout; clone {config['repo']} there first")
        self.cargo_home = Path(args.cargo_home).resolve() if args.cargo_home else self.work / "cargo-home"
        self.cargo_home.mkdir(parents=True, exist_ok=True)
        self.kache = Path(args.kache).resolve()
        if not os.access(self.kache, os.X_OK):
            raise Failure(f"{self.kache} is not an executable kache")
        self.shims = self.work / "shims"
        self.shim = make_shims(self.shims, self.kache)
        self.kache_config = self.work / "kache.toml"
        self.kache_config.write_text(kache_config)
        self.logs = Path(args.logs).resolve() if args.logs else self.work / "logs"
        self.min_free = config["min_free_gib"] * 2**30

    def env(self, config: dict, layout: str) -> dict[str, str]:
        return base_env(config, self.kache, self.cargo_home, self.kache_config, layout, self.shims)

    def require_space(self) -> None:
        for path in (*self.roots.values(), self.results.parent):
            free = filesystem_bytes(path)["free"]
            if free < self.min_free:
                raise Failure(f"{path} has {free / 2**30:.1f} GiB free, under the {self.min_free / 2**30:.0f} GiB minimum")


def fetch_all(commits: list[str], tree: Path, env: dict[str, str]) -> None:
    for commit in commits:
        checkout(tree, commit)
        output(["cargo", "fetch", "--locked"], tree, env)
        log(f"fetched {commit[:10]}")


def recorded_runs(results: dict, name: str) -> Iterator[dict]:
    for resumed in results.get("resumed", []):
        for item in resumed.get("resync") or []:
            yield item[name]
    for step in results["steps"]:
        for command in step["commands"]:
            yield command[name]
        if step["tests"]:
            for suite in step["tests"]["suites"]:
                yield suite["runs"][name]


def resume_state(results: dict, plan: list[dict], arms: dict[str, Arm], ledger: Ledger) -> int:
    planned = [{key: step[key] for key in ("step", "kind", "index", "commit", "tests")} for step in plan]
    if results["plan"] != planned:
        raise Failure("the results file was written for another plan; start a new run")
    everything = {name: arm.events.since(EVERYTHING) for name, arm in arms.items()}
    for name, arm in arms.items():
        ledger.learn(arm.target, everything[name])
    for name, arm in arms.items():
        ledger.record_events(name, arm.target, arm.store, everything[name], 0, "before resume")
    seen = set(ledger.units_of(arms["gc"].target, everything["gc"]))
    for run in recorded_runs(results, "gc"):
        seen |= set(run["units"]["removed"])
    arms["gc"].removed = seen - disk_units(arms["gc"].target)
    results["resumed"] = [*results.get("resumed", []), {"at_step": len(results["steps"]) + 1, "time": now(), "previous_stop": results["stopped"]}]
    results["stopped"] = None
    return len(results["steps"])


def new_results(args: argparse.Namespace, config: dict, run_config: dict, plan: list[dict], arms: dict[str, Arm], space: Workspace) -> dict:
    return {
        "schema": SCHEMA,
        "label": args.label,
        "run": args.run,
        "layout": run_config["layout"],
        "frontend": run_config["frontend"],
        "store": run_config["store"],
        "started": now(),
        "config": {key: config[key] for key in ("project", "repo", "head", "commits", "toolchain", "jobs", "cargo_env", "commands", "test_suite")},
        "plan": [{key: step[key] for key in ("step", "kind", "index", "commit", "tests")} for step in plan],
        "provenance": provenance(space.kache, arms["plain"].env, arms["plain"].tree, args.kache_rev, space),
        "used_at_start": {name: used_bytes(arm.root) for name, arm in arms.items()},
        "steps": [],
        "outputs": None,
        "stopped": None,
        "finished": None,
    }


def resync(config: dict, step: dict, arms: dict[str, Arm], ledger: Ledger) -> list[dict]:
    for arm in arms.values():
        checkout(arm.tree, step["commit"])
    passes = []
    for position, cargo_args in enumerate(config["commands"]):
        label = f"{step['step']:03d}-resync-{position}"
        runs = {name: arms[name].invoke(cargo_args, label) for name in ARMS}
        for name in ARMS:
            ledger.learn(arms[name].target, runs[name].events)
            ledger.record(arms[name], runs[name], step["step"], label)
        passes.append({"args": cargo_args, **{name: summarize_invocation(runs[name], arms[name], ledger) for name in ARMS}})
    return passes


def replay_arms(space: Workspace, env: dict[str, str], frontend: str) -> dict[str, Arm]:
    arms = {}
    for name in ARMS:
        arm_env = dict(env)
        if frontend == "shim" and name == "plain":
            arm_env["KACHE_CARGO_GC"] = "0"
        arms[name] = Arm(name, space.roots[name], space.stores[name], arm_env, arm_argv(frontend, name, space.kache, space.shim), space.logs)
    return arms


def replay(args: argparse.Namespace, config: dict) -> int:
    run_config = config["runs"][args.run]
    if run_config["frontend"] not in FRONTENDS:
        raise Failure(f"frontend {run_config['frontend']} is neither run nor shim")
    space = Workspace(args, config, run_config["store"], "", resume=args.resume)
    commits = first_parent_commits(space.source, config["head"], config["commits"])
    plan = plan_steps(commits, run_config)
    arms = replay_arms(space, space.env(config, run_config["layout"]), run_config["frontend"])
    if not args.resume:
        for arm in arms.values():
            clone_checkout(space.source, arm.tree, plan[0]["commit"])
        fetch_all(sorted({step["commit"] for step in plan}), arms["plain"].tree, arms["plain"].env)
    ledger = Ledger()
    if args.resume:
        results = json.loads(space.results.read_text())
        done = resume_state(results, plan, arms, ledger)
        previous = results["steps"][-1]["commit"] if results["steps"] else None
        log(f"resuming at step {done + 1} of {len(plan)}")
        if done < len(plan):
            results["resumed"][-1]["resync"] = resync(config, plan[done], arms, ledger)
            save(space.results, results)
    else:
        results = new_results(args, config, run_config, plan, arms, space)
        done, previous = 0, None
    try:
        for step in plan[done:]:
            space.require_space()
            used_before = {name: used_bytes(arm.root) for name, arm in arms.items()}
            for arm in arms.values():
                checkout(arm.tree, step["commit"])
            order = ARMS if step["step"] % 2 == 1 else tuple(reversed(ARMS))
            record = {
                "step": step["step"], "kind": step["kind"], "index": step["index"], "commit": step["commit"], "subject": step["subject"],
                "changes": changes_between(space.source, previous, step["commit"]), "order": list(order),
                "commands": [], "tests": None,
            }
            previous = step["commit"]
            for position, cargo_args in enumerate(config["commands"]):
                label = f"{step['step']:03d}-{position}-{cargo_args[0]}"
                runs = {name: arms[name].invoke(cargo_args, label) for name in order}
                check = compare(runs, arms, ledger)
                for name in order:
                    ledger.record(arms[name], runs[name], step["step"], label)
                record["commands"].append({"args": cargo_args, **{name: summarize_invocation(runs[name], arms[name], ledger) for name in ARMS}, "check": check})
            if step["tests"]:
                record["tests"] = run_tests(config, arms, order, step, ledger)
            used_after = {name: used_bytes(arm.root) for name, arm in arms.items()}
            measuring = time.monotonic()
            reported = ("gc",) if not (step["tests"] or step is plan[-1]) else ARMS
            store_bytes = {store: allocated_bytes(store) for store in set(space.stores.values())}
            record["arms"] = {
                name: {
                    "target_bytes": allocated_bytes(arm.target),
                    "store_bytes": store_bytes[arm.store],
                    "units": len(disk_units(arm.target)),
                    "used_before": used_before[name],
                    "used_after": used_after[name],
                    "report": cargo_gc_report(space.kache, arm.target, arm.env) if name in reported else None,
                }
                for name, arm in arms.items()
            }
            record["store_bytes"] = sum(store_bytes.values())
            record["measure_seconds"] = round(time.monotonic() - measuring, 3)
            record["ok"] = all(command["check"]["ok"] for command in record["commands"]) and (record["tests"] is None or record["tests"]["ok"])
            results["steps"].append(record)
            save(space.results, results)
            log(step_line(record))
        results["outputs"] = compare_outputs({name: arm.target for name, arm in arms.items()}, {name: arm.root for name, arm in arms.items()}, path_packages(arms["plain"].tree))
    except (Failure, Stopped) as stop:
        results["stopped"] = str(stop)
        raise
    finally:
        results["daemon_stop"] = {store.name if len(set(space.stores.values())) == 1 else name: stop_daemon(space.kache, arms[name].env) for name, store in space.stores.items()}
        results["finished"] = now()
        save(space.results, results)
    failed = [record["step"] for record in results["steps"] if not record["ok"]]
    log(f"wrote {space.results}: {len(results['steps'])} steps, failed {failed}, outputs {json.dumps(results['outputs']['differing'])}")
    return 1 if failed or results["outputs"]["differing_unexplained"] or results["outputs"]["units_with_other_files"] else 0


def run_tests(config: dict, arms: dict[str, Arm], order: tuple[str, ...], step: dict, ledger: Ledger) -> dict:
    suites = []
    for position, cargo_args in enumerate(config["test_suite"]):
        label = f"{step['step']:03d}-t{position}-test"
        runs = {name: arms[name].invoke(cargo_args, label) for name in order}
        check = compare(runs, arms, ledger)
        for name in order:
            ledger.record(arms[name], runs[name], step["step"], label)
        outcomes = {name: test_outcomes(runs[name].other_lines) for name in ARMS}
        differing = sorted(set((outcomes["plain"] - outcomes["gc"]) + (outcomes["gc"] - outcomes["plain"])))
        suites.append({
            "args": cargo_args,
            "exit": {name: runs[name].exit for name in ARMS},
            "seconds": {name: round(runs[name].seconds, 3) for name in ARMS},
            "built": {name: runs[name].built() for name in ARMS},
            "statuses": {name: dict(collections.Counter(key.split(" ", 1)[0] for key in outcomes[name].elements())) for name in ARMS},
            "failed": {name: sorted(key.split(" ", 1)[1] for key in outcomes[name] if key.startswith("FAILED ")) for name in ARMS},
            "differing": differing[:50],
            "runs": {name: summarize_invocation(runs[name], arms[name], ledger) for name in ARMS},
            "crate_check": check,
            "ok": not differing and runs["plain"].exit == runs["gc"].exit and sum(outcomes["plain"].values()) > 0 and same_crates(check),
        })
    return {"suites": suites, "ok": all(suite["ok"] for suite in suites)}


def same_crates(check: dict) -> bool:
    return check["same_graph"] and not check["built_plain_only"] and all(item["removed_by_gc"] and item["explanation"] for item in check["built_gc_only"])


def gib(value: float) -> str:
    return f"{value / 2**30:.2f}"


def step_line(record: dict) -> str:
    arms = record["arms"]
    seconds = {name: sum(command[name]["seconds"] for command in record["commands"]) for name in ARMS}
    built = {name: sum(command[name]["built"] for command in record["commands"]) for name in ARMS}
    extra = sum(len(command["check"]["built_gc_only"]) for command in record["commands"])
    tests = "" if record["tests"] is None else f" tests {'DIFFER' if any(suite['differing'] for suite in record['tests']['suites']) else 'same'}"
    return (
        f"{record['step']:>3} {record['kind']:<6} #{record['index']:<3} {record['commit'][:10]} "
        f"plain {gib(arms['plain']['target_bytes'])}G {seconds['plain']:.0f}s built {built['plain']} | "
        f"gc {gib(arms['gc']['target_bytes'])}G {seconds['gc']:.0f}s built {built['gc']} extra {extra} | "
        f"store {gib(record['store_bytes'])}G {'ok' if record['ok'] else 'FAILED'}{tests}"
    )


class Pair:
    def __init__(self, name: str, space: Workspace, env: dict[str, str]):
        self.name, self.root, self.store, self.shim, self.logs = name, space.roots[name], space.stores[name], space.shim, space.logs
        self.repo = self.root / "repo"
        self.trees = {key: self.root / f"wt-{key}" for key in TREES}
        self.targets = {**{key: tree / "target" for key, tree in self.trees.items()}, "shared": self.root / "target-shared"}
        self.env = store_env(env, self.store)
        if name == "plain":
            self.env["KACHE_CARGO_GC"] = "0"
        self.events = EventLog(self.store)
        self.ledger = Ledger()
        self.removed: dict[str, set[str]] = {key: set() for key in self.targets}
        self.active: list[Invocation] = []

    def learn(self, events: list[dict]) -> None:
        for target in self.targets.values():
            self.ledger.learn(target, events)
        self.ledger.remember_stored(self.store, events)

    def create(self, source: Path, commit: str) -> None:
        git(["clone", "--quiet", "--shared", "--no-checkout", str(source), str(self.repo)], source.parent)
        for tree in self.trees.values():
            git(["worktree", "add", "--quiet", "--detach", str(tree), commit], self.repo)

    def target_of(self, key: str, shared: bool) -> str:
        return "shared" if shared else key


def concurrent(args: argparse.Namespace, config: dict) -> int:
    scenario = config["concurrent"]
    space = Workspace(args, config, "per-arm", scenario["kache_config"], resume=args.resume)
    commits = first_parent_commits(space.source, config["head"], config["commits"])
    env = space.env(config, scenario["layout"])
    pairs = {name: Pair(name, space, env) for name in ARMS}
    phases = scenario["phases"]
    results: dict
    shas = {phase["name"]: {key: commits[index - 1][0] for key, index in phase["commits"].items()} for phase in phases}
    if args.resume:
        results = json.loads(space.results.read_text())
        if results["scenario"] != scenario:
            raise Failure("the results file was written for another scenario; start a new run")
        for name, pair in pairs.items():
            pair.learn(pair.events.since(EVERYTHING))
            for phase in results["phases"]:
                for key, removed in phase["arms"].get(name, {}).get("removed", {}).items():
                    pair.removed[key] |= set(removed)
        results["resumed"] = [*results.get("resumed", []), {"at_phase": len(results["phases"]), "time": now(), "previous_stop": results["stopped"]}]
        results["stopped"] = None
    else:
        first = shas[phases[0]["name"]]["a"]
        for pair in pairs.values():
            pair.create(space.source, first)
        fetch_all(sorted({sha for phase in shas.values() for sha in phase.values()}), pairs["plain"].trees["a"], pairs["plain"].env)
        results = {
            "schema": SCHEMA, "label": args.label, "run": "concurrent", "started": now(),
            "config": {key: config[key] for key in ("project", "repo", "head", "toolchain", "jobs", "cargo_env")},
            "scenario": scenario, "commits": shas,
            "provenance": provenance(space.kache, pairs["plain"].env, pairs["plain"].trees["a"], args.kache_rev, space),
            "used_at_start": {name: used_bytes(pair.root) for name, pair in pairs.items()},
            "phases": [], "verify": None, "outputs": None, "ok": False, "stopped": None, "finished": None,
        }
        save(space.results, results)
    try:
        for number, phase in enumerate(phases):
            if number >= len(results["phases"]):
                results["phases"].append({"name": phase["name"], "target": phase["target"], "commits": shas[phase["name"]], "order": list(ARMS if number % 2 == 0 else reversed(ARMS)), "arms": {}})
            record = results["phases"][number]
            for name in record["order"]:
                if name in record["arms"] and not record["arms"][name].get("interrupted"):
                    continue
                space.require_space()
                rerun = name in record["arms"]
                record["arms"][name] = {"interrupted": True}
                save(space.results, results)
                record["arms"][name] = concurrent_phase(phase, shas[phase["name"]], pairs[name], space)
                record["arms"][name]["rerun_after_interruption"] = rerun
                save(space.results, results)
                log(f"phase {phase['name']} {name}: {phase_line(record['arms'][name])}")
        results["verify"] = concurrent_verify(results, scenario)
        results["outputs"] = {
            key: compare_outputs({name: pair.targets[key] for name, pair in pairs.items()}, {name: pair.root for name, pair in pairs.items()}, path_packages(pairs["plain"].trees["a"]))
            for key in pairs["plain"].targets
        }
        results["ok"] = results["verify"]["ok"] and not any(item["differing_unexplained"] or item["units_with_other_files"] for item in results["outputs"].values())
    except (Failure, Stopped) as stop:
        results["stopped"] = str(stop)
        raise
    finally:
        results["daemon_stop"] = {name: stop_daemon(space.kache, pair.env) for name, pair in pairs.items()}
        results["finished"] = now()
        save(space.results, results)
    log(f"wrote {space.results}: ok={results['ok']}")
    return 0 if results["ok"] else 1


def concurrent_phase(phase: dict, shas: dict[str, str], pair: Pair, space: Workspace) -> dict:
    shared = phase["target"] == "shared"
    for key in TREES:
        checkout(pair.trees[key], shas[key])
    before = {key: disk_units(target) for key, target in pair.targets.items()}
    removed_before = {key: set(removed) for key, removed in pair.removed.items()}
    stored_before = set(pair.ledger.stored.get(pair.store, set()))
    used_before = used_bytes(pair.root)
    mark = pair.events.mark()
    origin = time.monotonic()
    runs: dict[str, list[tuple[Invocation, dict]]] = {key: [] for key in TREES}
    current: dict[str, Invocation] = {}

    def wait_for_build(key: str) -> None:
        start = phase.get("start", {}).get(key)
        if start is None:
            return
        deadline = time.monotonic() + START_TIMEOUT
        while not (start["after_build_of"] in current and current[start["after_build_of"]].finished_at is not None):
            if CANCELLED.is_set():
                return
            if time.monotonic() > deadline:
                raise Failure(f"phase {phase['name']}: worktree {start['after_build_of']} did not finish building within {START_TIMEOUT}s, so worktree {key} never started")
            time.sleep(0.5)
        time.sleep(start["seconds"])

    def work(key: str) -> None:
        env = dict(pair.env)
        target_key = pair.target_of(key, shared)
        if shared:
            env["CARGO_TARGET_DIR"] = str(pair.targets["shared"])
        wait_for_build(key)
        for position, cargo_args in enumerate(phase["commands"][key]):
            if CANCELLED.is_set():
                return
            label = f"{phase['name']}-{key}{position}-{cargo_args[0]}"
            units_before = None if shared else disk_units(pair.targets[target_key])
            run = Invocation(shim_argv(pair.shim, cargo_args), pair.trees[key], env, pair.logs / f"{label}-{pair.name}.log").start()
            current[key] = run
            pair.active.append(run)
            run.wait()
            pair.active.remove(run)
            units = {}
            if units_before is not None:
                after = disk_units(pair.targets[target_key])
                units = {"before": len(units_before), "after": len(after), "removed": sorted(units_before - after)}
                pair.removed[target_key] |= units_before - after
            runs[key].append((run, units))

    with ThreadPoolExecutor(max_workers=len(TREES)) as pool:
        futures = [pool.submit(work, key) for key in TREES]
        try:
            for future in futures:
                future.result()
        except Stopped:
            for run in list(pair.active):
                run.stop()
            raise
    seconds = time.monotonic() - origin
    used_after = used_bytes(pair.root)
    events = pair.events.since(mark)
    after = {key: disk_units(target) for key, target in pair.targets.items()}
    removed = {key: before[key] - after[key] for key in pair.targets}
    for key, units in removed.items():
        pair.removed[key] |= units
    pair.learn(events)
    commands = {}
    for key in TREES:
        target_key = pair.target_of(key, shared)
        target = pair.targets[target_key]
        commands[key] = []
        tree_events = events if shared else [event for event in events if Path(event.get("root") or "/") == pair.trees[key]]
        by_unit = pair.ledger.units_of(target, tree_events)
        for position, (run, units) in enumerate(runs[key]):
            built = []
            for message in run.artifacts:
                if message["fresh"]:
                    continue
                unit = unit_of_artifact(target, message)
                event = by_unit.get(unit) if unit else None
                built.append({
                    "key": artifact_identity(message, pair.trees[key]),
                    "unit": unit,
                    "links": links(message),
                    "kache": event["result"] if event else None,
                    "never_stored": bool(event) and event["result"] in ("miss", "dup") and event.get("cache_key") not in stored_before,
                    "removed_before": bool(unit) and (unit in removed_before[target_key] or (unit in before[target_key] and shared)),
                })
            outcomes = test_outcomes(run.other_lines)
            commands[key].append({
                "args": phase["commands"][key][position],
                "exit": run.exit,
                "start": round(run.started - origin, 3),
                "end": round(run.ended - origin, 3),
                "build_finished": None if run.finished_at is None else round(run.finished_at - origin, 3),
                "last_stdout": None if run.last_stdout_at is None else round(run.last_stdout_at - origin, 3),
                "seconds": round(run.seconds, 3),
                "built": built,
                "diagnostics": sorted(diagnostic_identity(message, pair.trees[key]) for message in run.diagnostics),
                "tests": sorted(outcomes.elements()),
                "stdout_tail": [line for line in run.other_lines if not TEST_LINE.match(line)][-5:],
                "gc_outcomes": run.outcomes,
                "gc_warnings": run.warnings,
                "skips": run.skips(),
                "collected_bytes": sum(collected_bytes(outcome) for outcome in run.outcomes),
                "kache_warnings": run.kache_warnings[:5],
                "problems": run.problems[:20],
                "blocked": run.blocked,
                "units": units,
                "log": str(run.log),
            })
    store_bytes = allocated_bytes(pair.store)
    return {
        "seconds": round(seconds, 3),
        "commands": commands,
        "kache": kache_results(events),
        "build_scripts": build_script_results(events),
        "compiler_runs": sum(event.get("compiler_runs") or 0 for event in compile_events(events)),
        "used_before": used_before,
        "used_after": used_after,
        "removed": {key: sorted(units) for key, units in removed.items()},
        "targets": {key: {"bytes": allocated_bytes(target), "units": len(after[key]), "report": cargo_gc_report(space.kache, target, pair.env)} for key, target in pair.targets.items()},
        "store_bytes": store_bytes,
    }


def phase_line(record: dict) -> str:
    commands = [command for tree in record["commands"].values() for command in tree]
    exits = [command["exit"] for command in commands]
    skips = collections.Counter(skip for command in commands for skip in command["skips"])
    return (
        f"{record['seconds']:.0f}s exits {exits} built {sum(len(command['built']) for command in commands)} kache {json.dumps(record['kache'], sort_keys=True)} "
        f"collected {gib(sum(command['collected_bytes'] for command in commands))}G skips {dict(skips)} problems {sum(len(command['problems']) for command in commands)} "
        f"used {gib(record['used_after'] - record['used_before'])}G store {gib(record['store_bytes'])}G"
    )


def lease_holder(command: dict) -> bool:
    return command["args"][0] in LEASED and "--no-run" not in command["args"]


def account_skip(kind: str, command: dict, others: list[dict]) -> dict | None:
    start = command["last_stdout"] if command["last_stdout"] is not None else command["start"]
    window = (start, command["end"])

    def overlaps(begin: float, end: float) -> bool:
        return begin <= window[1] and end >= window[0]

    for other in others:
        building_until = other["build_finished"] if other["build_finished"] is not None else other["end"]
        holds = {
            "skipped_in_use": lease_holder(other) and overlaps(other["start"], other["end"]),
            "skipped_cargo_lock_held": overlaps(other["start"], building_until),
            "skipped_collector_busy": overlaps(other["last_stdout"] or other["start"], other["end"]),
            "skipped_unnamed_units": bool(other["built"]) and other["start"] <= command["end"] and other["end"] >= command["start"],
        }
        if holds.get(kind):
            return {"by": other["args"], "other_start": other["start"], "other_end": other["end"], "other_build_finished": other["build_finished"]}
    return None


def concurrent_verify(results: dict, scenario: dict) -> dict:
    findings: list[str] = []
    skips: list[dict] = []
    built_only: dict[str, list[dict]] = {"gc": [], "plain": []}
    for phase in results["phases"]:
        shared = phase["target"] == "shared"
        for name in ARMS:
            arm = phase["arms"][name]
            for key in TREES:
                others = arm["commands"][TREES[1 - TREES.index(key)]] if shared else []
                for command in arm["commands"][key]:
                    where = f"{phase['name']} {name} {key} {' '.join(command['args'][:2])}"
                    if command["exit"] != 0:
                        findings.append(f"{where}: exit {command['exit']}")
                    if command["problems"]:
                        findings.append(f"{where}: {command['problems'][:3]}")
                    if command["args"][0] in ("run", "r") and (not command["stdout_tail"] or command["stdout_tail"][-1] != scenario["program_stdout"]):
                        findings.append(f"{where}: program printed {command['stdout_tail']}")
                    if any(test.startswith("FAILED ") for test in command["tests"]):
                        findings.append(f"{where}: failed tests {[test for test in command['tests'] if test.startswith('FAILED ')][:5]}")
                    for kind in command["skips"]:
                        accounted = account_skip(kind, command, others)
                        skips.append({"phase": phase["name"], "arm": name, "tree": key, "args": command["args"], "kind": kind, "window": [command["last_stdout"], command["end"]], "accounted_by": accounted})
                        if accounted is None:
                            findings.append(f"{where}: {kind} that no other command explains")
                    if name == "plain" and command["gc_outcomes"]:
                        findings.append(f"{where}: collection off but collected: {command['gc_outcomes'][:2]}")
            if name == "plain" and any(arm["removed"].values()):
                findings.append(f"{phase['name']} plain lost unit directories: {sum(len(units) for units in arm['removed'].values())}")
        for key in TREES:
            for position, (plain, gc) in enumerate(zip(phase["arms"]["plain"]["commands"][key], phase["arms"]["gc"]["commands"][key], strict=True)):
                where = f"{phase['name']} {key}{position} {' '.join(plain['args'][:2])}"
                if plain["tests"] != gc["tests"]:
                    findings.append(f"{where}: test results differ between off and on")
                if plain["diagnostics"] != gc["diagnostics"]:
                    findings.append(f"{where}: diagnostics differ between off and on")
                plain_built = {item["key"] for item in plain["built"]}
                gc_built = {item["key"] for item in gc["built"]}
                for item in gc["built"]:
                    if item["key"] not in plain_built:
                        built_only["gc"].append({"phase": phase["name"], "tree": key, "position": position, **item})
                for item in plain["built"]:
                    if item["key"] not in gc_built:
                        built_only["plain"].append({"phase": phase["name"], "tree": key, "position": position, **item})
    for item in built_only["gc"]:
        if not (item["removed_before"] and (item["kache"] == "local_hit" or item["never_stored"])) and item["phase"] not in [phase["name"] for phase in results["phases"] if phase["target"] == "shared"]:
            findings.append(f"{item['phase']} {item['tree']}{item['position']}: on built {json.loads(item['key'])[:3]} without a removal and a kache hit ({item['kache']})")
    for item in built_only["plain"]:
        if item["phase"] not in [phase["name"] for phase in results["phases"] if phase["target"] == "shared"]:
            findings.append(f"{item['phase']} {item['tree']}{item['position']}: off built {json.loads(item['key'])[:3]} that on found fresh")
    return {"ok": not findings, "findings": findings, "skips": skips, "built_only": {name: items[:200] for name, items in built_only.items()}, "built_only_counts": {name: len(items) for name, items in built_only.items()}}


SIZE = re.compile(r"([0-9.]+)(B|KiB|MiB|GiB|TiB)")
SIZE_UNITS = {"B": 1, "KiB": 2**10, "MiB": 2**20, "GiB": 2**30, "TiB": 2**40}


def collected_bytes(outcome: str) -> int:
    if not outcome.startswith("Collected "):
        return 0
    return int(sum(float(number) * SIZE_UNITS[unit] for number, unit in SIZE.findall(outcome)))


def signed_gib(value: float) -> str:
    return f"{value / 2**30:+.2f}"


type Row = tuple[str, str, str]


def per_arm(figure: str, value: Callable[[str], str]) -> Row:
    return (figure, value("plain"), value("gc"))


def variant_figures(results: dict) -> list[Row]:
    steps = results["steps"]
    commands = [command for step in steps for command in step["commands"]]
    runs = {name: list(recorded_runs(results, name)) for name in ARMS}
    final = steps[-1]

    def private(step: dict, name: str) -> str:
        report = step["arms"][name]["report"]
        return gib(report["total"]["private"]) if report else "not reported"

    def total(step: dict, name: str) -> int:
        return step["arms"][name]["store_bytes"] + step["arms"][name]["target_bytes"]

    def kache(name: str, *results_: str) -> int:
        return sum(run["kache"].get(result, 0) for run in runs[name] for result in results_)

    def linked(name: str) -> int:
        return sum(run["links"].get(result, 0) for run in runs[name] for result in ("miss", "dup", "passthrough"))

    def seconds(step: dict, name: str) -> float:
        return sum(command[name]["seconds"] for command in step["commands"])

    def freed(name: str) -> int:
        return sum(step["arms"][name]["used_before"] - step["arms"][name]["used_after"] for step in steps)

    def freed_after_cargo(name: str) -> int:
        return sum(run["used"]["finish"] - run["used"]["after"] for run in runs[name] if run["used"].get("finish") is not None)

    def peak(name: str, value: Callable[[dict], int]) -> str:
        return f"{gib(value(final))} / {gib(max(value(step) for step in steps))}"

    checkpoints = [step for step in steps if step["arms"]["plain"]["report"] and step["arms"]["gc"]["report"]]
    returns = [step for step in steps if step["kind"] == "return"]
    switches = [step for step in steps if step["kind"] == "switch"]
    extra = [item for command in commands for item in command["check"]["built_gc_only"]]
    test_extra = [item for step in steps if step["tests"] for suite in step["tests"]["suites"] for item in suite["crate_check"]["built_gc_only"]]
    suites = [suite for step in steps if step["tests"] for suite in step["tests"]["suites"]]
    diagnosed = [command["check"]["same_diagnostics"] for command in commands]
    wall = {name: sum(command[name]["seconds"] for command in commands) for name in ARMS}
    suite_wall = {name: sum(suite["runs"][name]["seconds"] for suite in suites) for name in ARMS}
    rows = [per_arm(f"(a) private bytes in the target, step {step['step']} ({step['kind']} #{step['index']})", lambda name, step=step: private(step, name)) for step in checkpoints]
    rows += [
        per_arm("(c) allocated bytes removed (collector accounting), cumulative", lambda name: gib(sum(collected_bytes(outcome) for run in runs[name] for outcome in run["gc_outcomes"]))),
        per_arm("(d) observed free-space change, statfs before and after each step, cumulative", lambda name: signed_gib(freed(name))),
        per_arm("(d) of which between Cargo's build-finished and the command's exit, cumulative", lambda name: signed_gib(freed_after_cargo(name))),
    ]
    if results["store"] == "shared":
        rows.append((f"(e) kache store plus both targets, du of each, step {final['step']} / peak", peak("", lambda step: step["store_bytes"] + sum(step["arms"][name]["target_bytes"] for name in ARMS)), ""))
    else:
        rows += [
            per_arm(f"(e) kache store plus all targets, du of each, step {final['step']} / peak", lambda name: peak(name, lambda step: total(step, name))),
            per_arm(f"(e) file system used bytes, statfs, step {final['step']} / peak", lambda name: peak(name, lambda step: step["arms"][name]["used_after"])),
        ]
    rows += [
        per_arm(f"target allocated bytes (du), step {final['step']} / peak", lambda name: peak(name, lambda step: step["arms"][name]["target_bytes"])),
        per_arm(f"kache store (du), step {final['step']}", lambda name: gib(final["arms"][name]["store_bytes"])),
        per_arm("(f) cumulative wall time, minutes, replay commands", lambda name: f"{wall[name] / 60:.1f}"),
        per_arm("(f) cumulative wall time, minutes, test checkpoints", lambda name: f"{suite_wall[name] / 60:.1f}"),
        per_arm("(f) branch-switch latency, seconds (build + test --no-run)", lambda name: ", ".join(f"{seconds(step, name):.0f}" for step in switches)),
        per_arm("(f) branch-return latency, seconds (build + test --no-run)", lambda name: ", ".join(f"{seconds(step, name):.0f}" for step in returns)),
        per_arm("time after Cargo's build-finished (collection with it on), seconds", lambda name: f"{sum(run['collect_seconds'] or 0 for run in runs[name]):.0f}"),
        per_arm("Cargo-scheduled units, all commands", lambda name: str(sum(run["built"] for run in runs[name]))),
        per_arm("kache hits", lambda name: str(kache(name, "local_hit"))),
        per_arm("kache misses, with duplicates", lambda name: str(kache(name, "miss", "dup"))),
        per_arm("kache passthroughs", lambda name: str(kache(name, "passthrough"))),
        per_arm("rustc runs (misses, duplicates and passthroughs)", lambda name: str(kache(name, "miss", "dup", "passthrough"))),
        per_arm("rustc runs that link (bin, test, proc-macro, build script)", lambda name: str(linked(name))),
        per_arm("build-script runs: kache hits / misses", lambda name: f"{sum(run['build_scripts'].get('local_hit', 0) for run in runs[name])} / {sum(run['build_scripts'].get('miss', 0) + run['build_scripts'].get('dup', 0) for run in runs[name])}"),
        ("units only the on arm scheduled, replay commands: removed by collection / kache hits", "", f"{sum(1 for item in extra if item['removed_by_gc'])} of {len(extra)} / {sum(1 for item in extra if item['kache'] == 'local_hit')}"),
        ("units only the on arm scheduled, test runs: removed by collection / kache hits", "", f"{sum(1 for item in test_extra if item['removed_by_gc'])} of {len(test_extra)} / {sum(1 for item in test_extra if item['kache'] == 'local_hit')}"),
        ("test suites with identical results", f"{sum(1 for suite in suites if not suite['differing'] and suite['exit']['plain'] == suite['exit']['gc'])} of {len(suites)}", ""),
        ("commands with identical diagnostics", f"{sum(diagnosed)} of {len(diagnosed)}", ""),
        ("steps failing the harness's checks", ", ".join(str(step["step"]) for step in steps if not step["ok"]) or "none", ""),
    ]
    if results.get("outputs"):
        rows.append(outputs_row("output files of units in both targets", results["outputs"]))
    return rows


def outputs_row(figure: str, outputs: dict) -> Row:
    differing = outputs["differing"]
    rooted = differing.get("identical once each arm's root is replaced", 0)
    unexplained = differing.get("unexplained", 0)
    explained = sum(differing.values()) - rooted - unexplained
    return (f"{figure}: identical / identical but for the arm's root / differing, explained / unexplained / units with other files / units with a killed rustc's metadata temp dir", f"{outputs['identical']} of {outputs['files']} / {rooted} / {explained} / {unexplained} / {len(outputs['units_with_other_files'])} / {len(outputs.get('units_with_rustc_metadata_temp', []))}", "")


def concurrent_figures(results: dict) -> list[Row]:
    phases = [phase for phase in results["phases"] if all("commands" in phase["arms"].get(name, {}) for name in ARMS)]
    last = phases[-1]

    def commands(name: str) -> list[dict]:
        return [command for phase in phases for tree in phase["arms"][name]["commands"].values() for command in tree]

    def kache(name: str, *results_: str) -> int:
        return sum(phase["arms"][name]["kache"].get(result, 0) for phase in phases for result in results_)

    def total(phase: dict, name: str) -> int:
        arm = phase["arms"][name]
        return arm["store_bytes"] + sum(target["bytes"] for target in arm["targets"].values())

    def private(name: str, key: str) -> str:
        report = last["arms"][name]["targets"][key]["report"]
        return gib(report["total"]["private"]) if report else "none"

    def peak(name: str, value: Callable[[dict], int]) -> str:
        return f"{gib(value(last))} / {gib(max(value(phase) for phase in phases))}"

    rows = [per_arm(f"(f) phase {phase['name']} ({phase['target']} targets), wall seconds", lambda name, phase=phase: f"{phase['arms'][name]['seconds']:.0f}") for phase in phases]
    rows += [per_arm(f"(a) private bytes in target {key}, after phase {last['name']}", lambda name, key=key: private(name, key)) for key in last["arms"]["plain"]["targets"]]
    rows += [
        per_arm("(c) allocated bytes removed (collector accounting), cumulative", lambda name: gib(sum(command["collected_bytes"] for command in commands(name)))),
        per_arm("(d) observed free-space change, statfs before and after each phase, cumulative", lambda name: signed_gib(sum(phase["arms"][name]["used_before"] - phase["arms"][name]["used_after"] for phase in phases))),
        per_arm(f"(e) kache store plus all targets, du of each, after {last['name']} / peak", lambda name: peak(name, lambda phase: total(phase, name))),
        per_arm(f"(e) file system used bytes, statfs, after {last['name']} / peak", lambda name: peak(name, lambda phase: phase["arms"][name]["used_after"])),
        per_arm("(f) cumulative wall time, minutes", lambda name: f"{sum(phase['arms'][name]['seconds'] for phase in phases) / 60:.1f}"),
        per_arm("Cargo-scheduled units", lambda name: str(sum(len(command["built"]) for command in commands(name)))),
        per_arm("kache hits", lambda name: str(kache(name, "local_hit"))),
        per_arm("kache misses, with duplicates", lambda name: str(kache(name, "miss", "dup"))),
        per_arm("kache passthroughs", lambda name: str(kache(name, "passthrough"))),
        per_arm("rustc runs (misses, duplicates and passthroughs)", lambda name: str(kache(name, "miss", "dup", "passthrough"))),
        per_arm("build-script runs: kache hits / misses", lambda name: f"{sum(phase['arms'][name]['build_scripts'].get('local_hit', 0) for phase in phases)} / {sum(phase['arms'][name]['build_scripts'].get('miss', 0) + phase['arms'][name]['build_scripts'].get('dup', 0) for phase in phases)}"),
        per_arm("units Cargo scheduled that link, compiled rather than restored", lambda name: str(sum(1 for command in commands(name) for item in command["built"] if item["links"] and item["kache"] != "local_hit"))),
        per_arm("commands that failed", lambda name: str(sum(1 for command in commands(name) if command["exit"] != 0))),
        per_arm("lines naming a missing file, crate or process", lambda name: str(sum(len(command["problems"]) for command in commands(name)))),
        per_arm("Cargo waits for a build-directory lock", lambda name: str(sum(command["blocked"] for command in commands(name)))),
    ]
    verify = results.get("verify")
    if verify:
        skips = collections.Counter((skip["arm"], skip["kind"]) for skip in verify["skips"])
        rows += [per_arm(f"{kind} outcomes", lambda name, kind=kind: str(skips[(name, kind)])) for kind in sorted({kind for _, kind in skips})]
        rows.append(("skips no other command explains", str(sum(1 for skip in verify["skips"] if skip["accounted_by"] is None)), ""))
        rows.append(("harness findings", str(len(verify["findings"])), ""))
    rows += [outputs_row(f"target {key} output files", item) for key, item in (results.get("outputs") or {}).items()]
    return rows


def summary(args: argparse.Namespace) -> int:
    for path in args.results:
        results = json.loads(Path(path).read_text())
        titles = ARM_TITLES[results.get("frontend", "shim" if results["run"] == "concurrent" else "run")]
        if results["run"] == "concurrent":
            print(f"\n{results['label']} ({json.dumps(results['provenance']['filesystem'])}): {'ok' if results['ok'] else 'not ok'}, {len(results['phases'])} of {len(results['scenario']['phases'])} phases\n")
            figures = concurrent_figures(results)
        else:
            if not results["steps"]:
                continue
            print(f"\n{results['label']}: {json.dumps(results['provenance']['filesystem'])}, {results['layout']} layout, {results['frontend']} frontend, {results['store']} store, {len(results['steps'])} of {len(results['plan'])} steps\n")
            figures = variant_figures(results)
        print(f"| Figure | {titles['plain']} | {titles['gc']} |")
        print("|---|--:|--:|")
        for figure, plain, gc in figures:
            print(f"| {figure} | {plain} | {gc} |")
    return 0


def unit_outputs(target: Path, unit: str) -> dict[str, Path]:
    unit_dir = target / unit
    if "/.fingerprint/" in f"/{unit}":
        profile = target / unit.split("/", 1)[0]
        _, unit_hash = unit.rsplit("-", 1)
        candidates = [path for path in (profile / "deps").glob(f"*-{unit_hash}*") if path.is_file()]
        return {path.name: path for path in candidates if path.suffix != ".d"}
    out = unit_dir / "out"
    if not out.is_dir():
        return {}
    return {str(path.relative_to(out)): path for path in out.rglob("*") if path.is_file() and not path.is_symlink() and path.suffix != ".d"}


def digest(path: Path) -> str:
    sha = hashlib.sha256()
    with open(path, "rb") as file:
        for block in iter(lambda: file.read(1 << 20), b""):
            sha.update(block)
    return sha.hexdigest()


def embeds(path: Path, needle: bytes) -> bool:
    with open(path, "rb") as file:
        return needle in file.read()


def same_but_root(paths: dict[str, Path], needles: dict[str, bytes]) -> bool:
    if len(needles["plain"]) != len(needles["gc"]):
        return False
    with open(paths["plain"], "rb") as plain, open(paths["gc"], "rb") as gc:
        return plain.read() == gc.read().replace(needles["gc"], needles["plain"])


def path_packages(tree: Path) -> set[str]:
    names = set()
    for manifest in tree.rglob("Cargo.toml"):
        if ".git" in manifest.parts or "target" in manifest.relative_to(tree).parts:
            continue
        with open(manifest, "rb") as file:
            package = tomllib.load(file).get("package")
        if package and isinstance(package.get("name"), str):
            names.add(package["name"])
    return names


def compare_outputs(targets: dict[str, Path], roots: dict[str, Path], workspace: set[str]) -> dict:
    needles = {name: f"{roots[name]}/".encode() for name in ARMS}
    common = sorted(disk_units(targets["plain"]) & disk_units(targets["gc"]))
    report: dict = {"units": len(common), "units_with_other_files": [], "units_with_rustc_metadata_temp": [], "files": 0, "identical": 0, "differing": collections.Counter(), "differing_examples": {}, "differing_unexplained": []}
    for unit in common:
        files = {name: unit_outputs(targets[name], unit) for name in ARMS}
        if set(files["plain"]) != set(files["gc"]):
            other = sorted(set(files["plain"]) ^ set(files["gc"]))
            entry = {"unit": unit, "plain_only": sorted(set(files["plain"]) - set(files["gc"])), "gc_only": sorted(set(files["gc"]) - set(files["plain"]))}
            if all(RUSTC_METADATA_TEMP.match(name) for name in other):
                report["units_with_rustc_metadata_temp"].append(entry)
            else:
                report["units_with_other_files"].append(entry)
        package = unit.split("/")[2] if "/build/" in unit else unit.rsplit("/", 1)[-1].rsplit("-", 1)[0]
        for name in sorted(set(files["plain"]) & set(files["gc"])):
            report["files"] += 1
            if digest(files["plain"][name]) == digest(files["gc"][name]):
                report["identical"] += 1
            else:
                if same_but_root({arm: files[arm][name] for arm in ARMS}, needles):
                    why = "identical once each arm's root is replaced"
                elif all(embeds(files[arm][name], needles[arm]) for arm in ARMS):
                    why = "embeds its own arm's path"
                elif package in workspace:
                    why = "workspace package, compiled in each arm"
                else:
                    why = "unexplained"
                    report["differing_unexplained"].append(f"{unit}/{name}")
                report["differing"][why] += 1
                examples = report["differing_examples"].setdefault(why, [])
                if len(examples) < 20:
                    examples.append(f"{unit}/{name}")
    report["differing"] = dict(report["differing"])
    return report


def outputs(args: argparse.Namespace) -> int:
    work = Path(args.work).resolve()
    roots = {name: work / ARM_DIRS[name] for name in ARMS}
    report = compare_outputs({name: root / "target" for name, root in roots.items()}, roots, path_packages(roots["plain"] / "checkout"))
    save(Path(args.results).resolve(), report)
    print(json.dumps({key: value if not isinstance(value, list) else len(value) for key, value in report.items()}))
    return 0 if not report["units_with_other_files"] and not report["differing_unexplained"] else 1


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="replay.py",
        description="Replay a project's history with build-directory collection off and on, and compare disk use, free space, wall time, compiled crates and test results.",
        epilog="Ctrl-C or SIGTERM stops after the current Cargo command, writes the results so far, stops the kache daemons and exits by the signal. `--resume` continues an interrupted run.",
    )
    commands = parser.add_subparsers(dest="command", required=True, metavar="COMMAND")
    helps = {
        "replay": "replay the pinned commits in two arms, collection off and on",
        "concurrent": "build and test in two worktrees at once on one kache store, collection off and on",
    }
    for name, text in helps.items():
        sub = commands.add_parser(name, help=text, description=text)
        sub.add_argument("--config", required=True, help="project config, such as campaigns/cargo-gc/nushell.json")
        sub.add_argument("--kache", required=True, help="kache binary used by both arms")
        sub.add_argument("--source", required=True, help="local git clone of the project that contains the pinned head")
        sub.add_argument("--work", required=True, help="work directory; each arm lives in <work>/arm-0 (collection off, or plain kache) and <work>/arm-1, which may be mount points of their own file systems")
        sub.add_argument("--results", required=True, help="JSON results file, rewritten after every step")
        sub.add_argument("--label", required=True, help="name of this run in the summary, such as ext4 or apfs")
        sub.add_argument("--cargo-home", help="CARGO_HOME for every Cargo command [default: <work>/cargo-home]")
        sub.add_argument("--logs", help="directory for each command's stderr [default: <work>/logs]")
        sub.add_argument("--kache-rev", default="", help="kache commit the binary was built from, recorded in the results")
        sub.add_argument("--resume", action="store_true", help="continue the interrupted run whose --work and --results these are")
        if name == "replay":
            sub.add_argument("--run", default="main", help="entry of the config's runs [default: main]")
    compared = commands.add_parser("outputs", help="compare the output files of units present in both arms' target directories", description="compare the output files of units present in both arms' target directories: the same file names, and the same bytes unless both files embed their own arm's path")
    compared.add_argument("--work", required=True, help="work directory of a finished replay")
    compared.add_argument("--results", required=True, help="JSON file for the comparison")
    report = commands.add_parser("summary", help="print markdown tables of results", description="print markdown tables of replay and concurrent results")
    report.add_argument("results", nargs="+", help="results files written by replay or concurrent")
    return parser


def main() -> int:
    parser = build_parser()
    if len(sys.argv) == 1:
        parser.print_help()
        return 0
    args = parser.parse_args()
    if args.command == "summary":
        return summary(args)
    if args.command == "outputs":
        return outputs(args)
    signal.signal(signal.SIGTERM, stop_on)
    signal.signal(signal.SIGINT, stop_on)
    try:
        config = load_config(args.config)
        return replay(args, config) if args.command == "replay" else concurrent(args, config)
    except Failure as failure:
        print(f"error: {failure}", file=sys.stderr)
        return 1
    except Stopped as stop:
        print(f"stopped by {stop}; the results so far are in {args.results}", file=sys.stderr)
        signal.signal(stop.signum, signal.SIG_DFL)
        os.kill(os.getpid(), stop.signum)
        return 128 + stop.signum


if __name__ == "__main__":
    sys.exit(main())
