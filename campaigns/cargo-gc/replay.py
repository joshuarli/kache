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
from pathlib import Path

SCHEMA = 1
ARMS = ("plain", "gc")
UNIT_HASH = re.compile(r"^[0-9a-f]{16}$")
HASHED_FILE = re.compile(r"-([0-9a-f]{16})(?:\.[A-Za-z0-9_]+)*$")
TEST_LINE = re.compile(r"^test (.+?)(?: - should panic)? \.\.\. (ok|FAILED|ignored|timed out|other)(?:, .*)?$")
GC_LINE = re.compile(r"^\s*(Collected|Skipped|Adopted|Interrupted|Clean|Would collect)\s+(.*)$")
STRIPPED_ENV_PREFIXES = ("CARGO_", "KACHE_", "RUSTC", "RUSTDOC", "RUSTFLAGS", "RUSTUP_TOOLCHAIN")
STRIPPED_ENV = ("CARGO", "CARGO_TARGET_DIR")
TOOLCHAIN_ENV_PREFIX = "CARGO_TARGET_"
GIT_ENV = {"GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "safe.directory", "GIT_CONFIG_VALUE_0": "*", "GIT_TERMINAL_PROMPT": "0"}
CONCURRENT_TREES = ("one", "two")


class Failure(Exception):
    pass


class Stopped(Exception):
    def __init__(self, signum: int):
        super().__init__(signal.Signals(signum).name)
        self.signum = signum


def stop_on(signum: int, _frame: object) -> None:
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


def base_env(config: dict, kache: Path, store: Path, cargo_home: Path, kache_config: Path, layout: str) -> dict[str, str]:
    env = {key: value for key, value in os.environ.items() if not key.startswith(STRIPPED_ENV_PREFIXES) and key not in STRIPPED_ENV}
    env.update(toolchain_env())
    env.update(config["cargo_env"])
    env.update({
        "CARGO_HOME": str(cargo_home),
        "CARGO_NET_GIT_FETCH_WITH_CLI": "false",
        "CARGO_TERM_COLOR": "never",
        "CARGO_BUILD_JOBS": str(config["jobs"]),
        "RUSTUP_TOOLCHAIN": config["toolchain"],
        "RUSTC_WRAPPER": str(kache),
        "KACHE_CACHE_DIR": str(store),
        "KACHE_HOST_CONFIG": "",
        "KACHE_CONFIG": str(kache_config),
        "KACHE_MAX_SIZE": config["kache_max_size"],
        "KACHE_EXPLAIN_MISS": "1",
    })
    socket = socket_path(store)
    if socket is not None:
        env["KACHE_SOCKET_PATH"] = str(socket)
    if layout == "legacy":
        env["CARGO_UNSTABLE_BUILD_DIR_NEW_LAYOUT"] = "false"
    elif layout != "per-unit":
        raise Failure(f"layout {layout} is neither per-unit nor legacy")
    return env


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
    def __init__(self, argv: list, cwd: Path, env: dict[str, str], log_path: Path):
        self.argv = [str(arg) for arg in argv]
        self.cwd, self.env, self.log = cwd, env, log_path
        self.artifacts: list[dict] = []
        self.other_lines: list[str] = []
        self.finished_at: float | None = None
        self.first_build_at: float | None = None
        self.events: list[dict] = []
        self.units: dict = {}
        self.warnings: list[str] = []
        self.outcomes: list[str] = []
        self.kache_warnings: list[str] = []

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
            elif message.get("reason") == "build-finished":
                self.finished_at = time.monotonic()

    def wait(self) -> "Invocation":
        try:
            self.exit = self.process.wait()
        finally:
            ended = time.monotonic()
            self.reader.join()
        self.seconds = ended - self.started
        self.cargo_seconds = None if self.finished_at is None else self.finished_at - self.started
        text = self.log.read_text(errors="replace")
        lines = text.splitlines()
        self.warnings = [line for line in lines if "kache cargo-gc:" in line]
        self.outcomes = [match.group(1) + " " + match.group(2) for match in map(GC_LINE.match, lines) if match]
        self.kache_warnings = sorted({line for line in lines if line.startswith("kache: warning:")})
        return self

    def running(self) -> bool:
        return self.process.poll() is None

    def built(self) -> int:
        return sum(1 for message in self.artifacts if not message["fresh"])


def cargo_argv(arm: str, kache: Path, args: list[str]) -> list:
    cargo_args = [args[0], "--message-format", "json", *args[1:]]
    if arm == "gc":
        return [kache, "cargo-gc", "run", "--", *cargo_args]
    return ["cargo", *cargo_args]


def test_outcomes(lines: list[str]) -> collections.Counter:
    found = collections.Counter()
    for line in lines:
        match = TEST_LINE.match(line)
        if match:
            found[f"{match.group(2)} {match.group(1)}"] += 1
    return found


class Arm:
    def __init__(self, name: str, tree: Path, target: Path, env: dict[str, str], kache: Path, logs: Path):
        self.name, self.tree, self.target, self.kache, self.logs = name, tree, target, kache, logs
        self.env = dict(env)
        self.env["CARGO_TARGET_DIR"] = str(target)
        self.removed: set[str] = set()

    def invoke(self, args: list[str], label: str, events: EventLog) -> Invocation:
        before = disk_units(self.target)
        mark = events.mark()
        run = Invocation(cargo_argv(self.name, self.kache, args), self.tree, self.env, self.logs / f"{label}-{self.name}.log").start().wait()
        after = disk_units(self.target)
        removed = before - after
        self.removed |= removed
        run.events = events.since(mark)
        run.units = {"before": len(before), "after": len(after), "created": len(after - before), "removed": sorted(removed)}
        return run


def summarize_invocation(run: Invocation, arm: str) -> dict:
    compiles = [event for event in run.events if event.get("miss_reason") != "not-a-compile"]
    record = {
        "exit": run.exit,
        "seconds": round(run.seconds, 3),
        "cargo_seconds": None if run.cargo_seconds is None else round(run.cargo_seconds, 3),
        "artifacts": len(run.artifacts),
        "built": run.built(),
        "kache": dict(collections.Counter(event["result"] for event in compiles)),
        "kache_warnings": run.kache_warnings[:5],
        "units": run.units,
        "log": str(run.log),
    }
    if arm == "gc":
        record["collect_seconds"] = None if run.cargo_seconds is None else round(run.seconds - run.cargo_seconds, 3)
        record["gc_warnings"] = run.warnings
        record["gc_outcomes"] = run.outcomes
    return record


class Ledger:
    def __init__(self) -> None:
        self.units_by_key: dict[str, str] = {}
        self.history: dict[str, list[dict]] = {}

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

    def record(self, arm: "Arm", run: "Invocation", step: int, label: str) -> None:
        for unit, event in self.units_of(arm.target, run.events).items():
            self.history.setdefault(unit, []).append({"step": step, "arm": arm.name, "command": label, "result": event["result"], "reason": event_reason(event)})


def explain(unit: str | None, event: dict | None, history: dict[str, list[dict]]) -> str:
    if event is None:
        return ""
    if event["result"] == "local_hit":
        return "kache hit"
    reason = event_reason(event)
    if reason:
        return reason
    earlier = history.get(unit, []) if unit else []
    if earlier and all(entry["result"] in ("passthrough", "skipped") for entry in earlier):
        return f"never stored before: {earlier[-1]['reason']}"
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
            "explanation": explain(unit, event, ledger.history),
        })
    plain_only = sorted(built["plain"] - built["gc"])
    same_graph = everything["plain"] == everything["gc"]
    ok = (
        runs["plain"].exit == 0
        and runs["gc"].exit == 0
        and same_graph
        and not plain_only
        and all(item["removed_by_gc"] and item["explanation"] for item in extra)
        and not runs["plain"].units["removed"]
    )
    return {
        "ok": ok,
        "same_graph": same_graph,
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
        "filesystem": filesystem_type(space.work),
        "inherited_cargo_configs": space.cargo_configs,
        "toolchain_env": toolchain_env(),
        "python": platform.python_version(),
    }


class Workspace:
    def __init__(self, args: argparse.Namespace, config: dict):
        self.work = Path(args.work).resolve()
        if self.work.exists() and any(self.work.iterdir()):
            raise Failure(f"{self.work} is not empty; a run starts from empty target directories and an empty store")
        self.work.mkdir(parents=True, exist_ok=True)
        self.cargo_configs = inherited_cargo_configs(self.work)
        self.source = Path(args.source).resolve()
        if not (self.source / ".git").exists():
            raise Failure(f"{self.source} is not a git checkout; clone {config['repo']} there first")
        self.cargo_home = Path(args.cargo_home).resolve() if args.cargo_home else self.work / "cargo-home"
        self.cargo_home.mkdir(parents=True, exist_ok=True)
        self.kache = Path(args.kache).resolve()
        if not os.access(self.kache, os.X_OK):
            raise Failure(f"{self.kache} is not an executable kache")
        self.kache_config = self.work / "kache.toml"
        self.kache_config.write_text("")
        self.store = self.work / "store"
        self.logs = Path(args.logs).resolve() if args.logs else self.work / "logs"
        self.results = Path(args.results).resolve()
        self.min_free = config["min_free_gib"] * 2**30

    def env(self, config: dict, layout: str) -> dict[str, str]:
        return base_env(config, self.kache, self.store, self.cargo_home, self.kache_config, layout)

    def require_space(self) -> None:
        for path in (self.work, self.results.parent):
            free = filesystem_bytes(path)["free"]
            if free < self.min_free:
                raise Failure(f"{path} has {free / 2**30:.1f} GiB free, under the {self.min_free / 2**30:.0f} GiB minimum")


def fetch_all(commits: list[str], tree: Path, env: dict[str, str]) -> None:
    for commit in commits:
        checkout(tree, commit)
        output(["cargo", "fetch", "--locked"], tree, env)
        log(f"fetched {commit[:10]}")


def replay(args: argparse.Namespace, config: dict) -> int:
    run_config = config["runs"][args.run]
    space = Workspace(args, config)
    commits = first_parent_commits(space.source, config["head"], config["commits"])
    plan = plan_steps(commits, run_config)
    env = space.env(config, run_config["layout"])
    arms = {}
    for name in ARMS:
        tree = space.work / f"checkout-{name}"
        clone_checkout(space.source, tree, plan[0]["commit"])
        arms[name] = Arm(name, tree, space.work / f"target-{name}", env, space.kache, space.logs)
    fetch_all(sorted({step["commit"] for step in plan}), arms["plain"].tree, env)
    results = {
        "schema": SCHEMA,
        "label": args.label,
        "run": args.run,
        "layout": run_config["layout"],
        "started": now(),
        "config": {key: config[key] for key in ("project", "repo", "head", "commits", "toolchain", "jobs", "cargo_env", "commands", "test_suite")},
        "plan": [{key: step[key] for key in ("step", "kind", "index", "commit", "tests")} for step in plan],
        "provenance": provenance(space.kache, env, arms["plain"].tree, args.kache_rev, space),
        "steps": [],
        "stopped": None,
        "finished": None,
    }
    events = EventLog(space.store)
    ledger = Ledger()
    previous = None
    try:
        for step in plan:
            space.require_space()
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
                runs = {name: arms[name].invoke(cargo_args, label, events) for name in order}
                check = compare(runs, arms, ledger)
                for name in order:
                    ledger.record(arms[name], runs[name], step["step"], label)
                record["commands"].append({
                    "args": cargo_args,
                    "plain": summarize_invocation(runs["plain"], "plain"),
                    "gc": summarize_invocation(runs["gc"], "gc"),
                    "check": check,
                })
            if step["tests"]:
                record["tests"] = run_tests(config, arms, order, step, events, ledger)
            measuring = time.monotonic()
            reported = ("gc",) if not (step["tests"] or step is plan[-1]) else ARMS
            record["arms"] = {
                name: {"target_bytes": allocated_bytes(arm.target), "units": len(disk_units(arm.target)), "report": cargo_gc_report(space.kache, arm.target, env) if name in reported else None}
                for name, arm in arms.items()
            }
            record["store_bytes"] = allocated_bytes(space.store)
            record["filesystem"] = filesystem_bytes(space.work)
            record["measure_seconds"] = round(time.monotonic() - measuring, 3)
            record["ok"] = all(command["check"]["ok"] for command in record["commands"]) and (record["tests"] is None or record["tests"]["ok"])
            results["steps"].append(record)
            save(space.results, results)
            log(step_line(record))
    except (Failure, Stopped) as stop:
        results["stopped"] = str(stop)
        raise
    finally:
        results["daemon_stop"] = stop_daemon(space.kache, env)
        results["finished"] = now()
        save(space.results, results)
    failed = [record["step"] for record in results["steps"] if not record["ok"]]
    log(f"wrote {space.results}: {len(results['steps'])} steps, failed {failed}")
    return 1 if failed else 0


def run_tests(config: dict, arms: dict[str, Arm], order: tuple[str, ...], step: dict, events: EventLog, ledger: Ledger) -> dict:
    suites = []
    for position, cargo_args in enumerate(config["test_suite"]):
        label = f"{step['step']:03d}-t{position}-test"
        runs = {name: arms[name].invoke(cargo_args, label, events) for name in order}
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


def concurrent(args: argparse.Namespace, config: dict) -> int:
    scenario = config["concurrent"]
    space = Workspace(args, config)
    commits = first_parent_commits(space.source, config["head"], config["commits"])
    old, new = commits[scenario["old"] - 1][0], commits[scenario["new"] - 1][0]
    env = space.env(config, "per-unit")
    trees = {}
    for name in CONCURRENT_TREES:
        tree = space.work / f"checkout-{name}"
        clone_checkout(space.source, tree, old)
        trees[name] = Arm("gc", tree, space.work / f"target-{name}", env, space.kache, space.logs)
    fetch_all([old, new], trees["one"].tree, env)
    results = {
        "schema": SCHEMA, "label": args.label, "run": "concurrent", "started": now(),
        "config": {key: config[key] for key in ("project", "repo", "head", "toolchain", "jobs", "cargo_env")},
        "scenario": scenario, "commits": {"old": old, "new": new},
        "provenance": provenance(space.kache, env, trees["one"].tree, args.kache_rev, space),
        "phases": [], "verify": None, "ok": False, "stopped": None, "finished": None,
    }
    events = EventLog(space.store)
    since_start = events.mark()
    phases = [
        ("cold", old, ["build", "--locked"], [None]),
        ("bump", new, ["build", "--locked"], [None, scenario["lock_wait"]]),
        ("tests", new, ["test", "--locked", "--no-run"], [None]),
    ]
    try:
        for name, commit, cargo_args, probes in phases:
            space.require_space()
            results["phases"].append(concurrent_phase(name, commit, cargo_args, probes, scenario["probe_keep"], trees, space))
            save(space.results, results)
            log(f"phase {name}: {json.dumps(results['phases'][-1]['summary'])}")
        results["verify"] = concurrent_verify(config, trees, events, since_start)
        results["ok"] = all(phase["ok"] for phase in results["phases"]) and results["verify"]["ok"]
    except (Failure, Stopped) as stop:
        results["stopped"] = str(stop)
        raise
    finally:
        results["daemon_stop"] = stop_daemon(space.kache, env)
        results["finished"] = now()
        save(space.results, results)
    log(f"wrote {space.results}: ok={results['ok']}")
    return 0 if results["ok"] else 1


def concurrent_phase(name: str, commit: str, cargo_args: list[str], probes: list[int | None], keep: int, trees: dict[str, Arm], space: Workspace) -> dict:
    for tree in trees.values():
        checkout(tree.tree, commit)
    before = {key: disk_units(tree.target) for key, tree in trees.items()}
    builds = {key: Invocation(cargo_argv("gc", space.kache, cargo_args), tree.tree, tree.env, space.logs / f"conc-{name}-{key}.log") for key, tree in trees.items()}
    collects = []
    try:
        for build in builds.values():
            build.start()
        deadline = time.monotonic() + 600
        while builds["one"].first_build_at is None and builds["one"].running() and time.monotonic() < deadline:
            time.sleep(0.5)
        for position, lock_wait in enumerate(probes):
            collects.append(probe_collect(position, lock_wait, keep, name, builds["one"], trees, space))
    finally:
        for build in builds.values():
            build.wait()
    after = {key: disk_units(tree.target) for key, tree in trees.items()}
    for key, tree in trees.items():
        tree.removed |= before[key] - after[key]
    probes_ok = all(
        collect["exit"] == 0
        and collect["building_at_start"]
        and not collect["failures"]
        and (removed_nothing_while_building(collect) if collect["lock_timeout"] is None else collect["waited_for_build"] and set(collect["outcomes"]) <= {"removed", "nothing_due"})
        for collect in collects
    )
    return {
        "name": name, "commit": commit, "args": cargo_args,
        "builds": {key: {"exit": build.exit, "seconds": round(build.seconds, 3), "built": build.built(), "gc_warnings": build.warnings, "gc_outcomes": build.outcomes, "kache_warnings": build.kache_warnings[:5]} for key, build in builds.items()},
        "collects": collects,
        "removed": {key: sorted(before[key] - after[key]) for key in trees},
        "summary": {
            "exits": {key: build.exit for key, build in builds.items()},
            "seconds": {key: round(build.seconds, 1) for key, build in builds.items()},
            "collects": [{"lock_timeout": c["lock_timeout"], "outcomes": c["outcomes"], "seconds": round(c["seconds"], 1), "waited": c["waited_for_build"]} for c in collects],
        },
        "ok": all(build.exit == 0 for build in builds.values()) and probes_ok,
    }


def removed_nothing_while_building(collect: dict) -> bool:
    return set(collect["outcomes"]) <= {"skipped_cargo_lock_held", "nothing_due", "adopting"} and not collect["build_finished_before_collect_ended"]


def probe_collect(position: int, lock_wait: int | None, keep: int, phase: str, building: Invocation, trees: dict[str, Arm], space: Workspace) -> dict:
    argv = [space.kache, "--json", "cargo-gc", "collect", "--keep", str(keep), "--target-dir", trees["one"].target]
    if lock_wait is not None:
        argv += ["--lock-timeout", str(lock_wait)]
    building_at_start = building.running() and building.finished_at is None
    started = time.monotonic()
    done = subprocess.run([str(arg) for arg in argv], cwd=trees["two"].tree, env=trees["two"].env, capture_output=True, text=True, check=False)
    ended = time.monotonic()
    (space.logs / f"conc-{phase}-collect{position}.json").write_text(done.stdout + "\n" + done.stderr)
    document = json.loads(done.stdout)
    profiles = document["profiles"]
    finished = building.finished_at
    return {
        "lock_timeout": lock_wait,
        "exit": done.returncode,
        "seconds": round(ended - started, 3),
        "building_at_start": building_at_start,
        "waited_for_build": finished is not None and started < finished <= ended,
        "build_finished_before_collect_ended": finished is not None and finished <= ended,
        "outcomes": [profile["outcome"] for profile in profiles],
        "removals": sum(len(profile["removals"]) for profile in profiles),
        "failures": document["failures"],
    }


def concurrent_verify(config: dict, trees: dict[str, Arm], events: EventLog, since_start: dict) -> dict:
    checks: dict[str, dict] = {}
    ledger = Ledger()
    earlier = events.since(since_start)
    for tree in trees.values():
        ledger.learn(tree.target, earlier)
    for key, tree in trees.items():
        tree_runs = []
        for position, cargo_args in enumerate(config["commands"]):
            run = tree.invoke(cargo_args, f"verify-{position}-{key}", events)
            ledger.learn(tree.target, run.events)
            by_unit = ledger.units_of(tree.target, run.events)
            unexplained = []
            for message in run.artifacts:
                if message["fresh"]:
                    continue
                unit = unit_of_artifact(tree.target, message)
                event = by_unit.get(unit)
                if not (unit in tree.removed and explain(unit, event, ledger.history)):
                    unexplained.append({"artifact": json.loads(artifact_identity(message, tree.tree))[:3], "unit": unit, "removed": unit in tree.removed, "kache": event["result"] if event else None})
            ledger.record(tree, run, 0, f"verify-{position}")
            tree_runs.append({"args": cargo_args, "exit": run.exit, "built": run.built(), "unexplained": unexplained, "gc_warnings": run.warnings})
        smoke = subprocess.run([str(tree.target / "debug" / "nu"), "--no-config-file", "-c", "[1 2 3] | math sum"], capture_output=True, text=True, env=tree.env, check=False)
        checks[key] = {"runs": tree_runs, "nu": {"exit": smoke.returncode, "stdout": smoke.stdout.strip()}}
    suites = []
    for position, cargo_args in enumerate(config["test_suite"]):
        runs = {key: trees[key].invoke(cargo_args, f"verify-t{position}-{key}", events) for key in CONCURRENT_TREES}
        outcomes = {key: test_outcomes(runs[key].other_lines) for key in CONCURRENT_TREES}
        differing = sorted(set((outcomes["one"] - outcomes["two"]) + (outcomes["two"] - outcomes["one"])))
        suites.append({
            "args": cargo_args,
            "exit": {key: runs[key].exit for key in CONCURRENT_TREES},
            "statuses": {key: dict(collections.Counter(k.split(" ", 1)[0] for k in outcomes[key].elements())) for key in CONCURRENT_TREES},
            "differing": differing[:50],
            "ok": not differing and runs["one"].exit == runs["two"].exit and sum(outcomes["one"].values()) > 0,
        })
    trees_ok = all(
        all(run["exit"] == 0 and not run["unexplained"] for run in check["runs"]) and check["nu"]["exit"] == 0 and check["nu"]["stdout"] == "6"
        for check in checks.values()
    )
    return {"trees": checks, "tests": suites, "ok": trees_ok and all(suite["ok"] for suite in suites)}


def summary(args: argparse.Namespace) -> int:
    print(
        "| Run | FS | Layout | Steps | Final plain GiB | Final gc GiB | Peak plain GiB | Peak gc GiB | Reclaimed (final) | "
        "Saved shared / private GiB | Wall plain min | Wall gc min | gc collect min | gc-only rebuilds (hits) | Crate sets | Test checkpoints |"
    )
    print("|---|---|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|---|--:|")
    concurrent_runs = []
    for path in args.results:
        results = json.loads(Path(path).read_text())
        if results["run"] == "concurrent":
            concurrent_runs.append(results)
            continue
        steps = results["steps"]
        if not steps:
            continue
        final = steps[-1]["arms"]
        peak = {name: max(step["arms"][name]["target_bytes"] for step in steps) for name in ARMS}
        wall = {name: sum(command[name]["seconds"] for step in steps for command in step["commands"]) for name in ARMS}
        collect = sum(command["gc"]["collect_seconds"] or 0 for step in steps for command in step["commands"])
        extra = [item for step in steps for command in step["commands"] for item in command["check"]["built_gc_only"]]
        hits = sum(1 for item in extra if item["kache"] == "local_hit")
        failed = [step["step"] for step in steps if not step["ok"]]
        tests = [step["tests"]["ok"] for step in steps if step["tests"]]
        reclaimed = 1 - final["gc"]["target_bytes"] / final["plain"]["target_bytes"]
        saved = {kind: final["plain"]["report"]["total"][kind] - final["gc"]["report"]["total"][kind] for kind in ("shared", "private")}
        print(
            f"| {results['label']} | {results['provenance']['filesystem']} | {results['layout']} | {len(steps)} | "
            f"{gib(final['plain']['target_bytes'])} | {gib(final['gc']['target_bytes'])} | {gib(peak['plain'])} | {gib(peak['gc'])} | "
            f"{reclaimed * 100:.1f}% | {gib(saved['shared'])} / {gib(saved['private'])} | "
            f"{wall['plain'] / 60:.1f} | {wall['gc'] / 60:.1f} | {collect / 60:.2f} | {len(extra)} ({hits}) | "
            f"{'identical' if not failed else 'FAILED at ' + ','.join(map(str, failed))} | {sum(tests)}/{len(tests)} |"
        )
    for results in concurrent_runs:
        print(f"\n{results['label']} ({results['provenance']['filesystem']}): {'ok' if results['ok'] else 'FAILED'}\n")
        print("| Phase | Tree one exit, s | Tree two exit, s | Collect of tree one from tree two: lock timeout, outcome, s |")
        print("|---|---|---|---|")
        for phase in results["phases"]:
            builds = phase["builds"]
            probes = "; ".join(
                f"{collect['lock_timeout'] or 'default'}: {', '.join(collect['outcomes']) or 'none'} in {collect['seconds']:.1f}s{' after the build' if collect['waited_for_build'] else ''}"
                for collect in phase["collects"]
            )
            print(f"| {phase['name']} | {builds['one']['exit']}, {builds['one']['seconds']:.0f} | {builds['two']['exit']}, {builds['two']['seconds']:.0f} | {probes} |")
        verify = results["verify"]
        if verify:
            rebuilt = {key: sum(run["built"] for run in tree["runs"]) for key, tree in verify["trees"].items()}
            unexplained = sum(len(run["unexplained"]) for tree in verify["trees"].values() for run in tree["runs"])
            tests = ", ".join(f"{' '.join(suite['args'][-2:])}: {'same' if suite['ok'] else 'DIFFER'}" for suite in verify["tests"])
            print(f"\nAfterwards: rebuilt {rebuilt}, unexplained {unexplained}, nu smoke {[tree['nu']['stdout'] for tree in verify['trees'].values()]}, tests {tests}.")
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="replay.py",
        description="Replay a project's history through plain kache and through `kache cargo-gc run`, and compare disk use, wall time, compiled crates and test results.",
        epilog="Ctrl-C or SIGTERM stops after the current Cargo command, writes the results so far, stops the kache daemon and exits by the signal. A run does not resume: start again with an empty --work.",
    )
    commands = parser.add_subparsers(dest="command", required=True, metavar="COMMAND")
    helps = {
        "replay": "replay the pinned commits in two arms that share one kache store",
        "concurrent": "build two worktrees at once through `kache cargo-gc run`, collecting one from the other",
    }
    for name, text in helps.items():
        sub = commands.add_parser(name, help=text, description=text)
        sub.add_argument("--config", required=True, help="project config, such as campaigns/cargo-gc/nushell.json")
        sub.add_argument("--kache", required=True, help="kache binary used by both arms")
        sub.add_argument("--source", required=True, help="local git clone of the project that contains the pinned head")
        sub.add_argument("--work", required=True, help="empty directory for the checkouts, target directories and kache store")
        sub.add_argument("--results", required=True, help="JSON results file, rewritten after every step")
        sub.add_argument("--label", required=True, help="name of this run in the summary, such as ext4 or apfs")
        sub.add_argument("--cargo-home", help="CARGO_HOME for every Cargo command [default: <work>/cargo-home]")
        sub.add_argument("--logs", help="directory for each command's stderr [default: <work>/logs]")
        sub.add_argument("--kache-rev", default="", help="kache commit the binary was built from, recorded in the results")
        if name == "replay":
            sub.add_argument("--run", default="main", help="entry of the config's runs, main or legacy [default: main]")
    report = commands.add_parser("summary", help="print a markdown table of finished replay results", description="print a markdown table of finished replay results")
    report.add_argument("results", nargs="+", help="results files written by replay")
    return parser


def main() -> int:
    args = build_parser().parse_args()
    if args.command == "summary":
        return summary(args)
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
