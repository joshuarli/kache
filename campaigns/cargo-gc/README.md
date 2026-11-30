# Cargo build-directory GC qualification

This campaign answers one question for roadmap slice CGC-04: is `kache cargo-gc run` safe, and is it worth its cost, against plain kache? It replays a real project's history twice, with one kache store shared by both arms, and compares programs, test results, outputs, disk use and wall time.

Only one variant ran: ext4, Cargo's per-unit layout, 47 of 50 planned steps. The owner stopped the other variants on 2026-11-30, and restarts of the host's shared container daemon stopped the last three steps. [What remains unrun](#unrun) lists the rest.

## Method

### Project

The project is [nushell](https://github.com/nushell/nushell), pinned in [`nushell.json`](nushell.json) to the 48 first-parent commits ending at `5e19fc357da0` (2026-11-22 to 2026-11-29).

- It is a 43-member workspace whose `cargo build` plans about 790 units and whose `cargo test --no-run` adds about 110 more.
- Eight of the 48 commits change `Cargo.lock`: the chrono-to-jiff migration (#7), RustSec bumps of cookie and heapless (#20), bstr (#21), trash (#22), reedline as a git dependency (#23), serde-saphyr (#24), a commit that drops 18 crates (#30) and sysinfo (#41).
- A cold debug build takes about 2 minutes at `-j16` on this host, and the test build another 1 to 2.
- The donor's own benchmark measured nushell on Linux, so plain Cargo's growth on this history is known.

ripgrep was the other candidate. Only 3 of its last 50 commits change `Cargo.lock`, and its target stays under 1 GiB, so it would show little either way.

### Arms

Every step checks out one commit in two checkouts and runs, in each, `cargo build --locked` and then `cargo test --locked --no-run`:

- **plain**: Cargo with kache as `RUSTC_WRAPPER`.
- **gc**: the same commands through `kache cargo-gc run --` with its defaults (`--keep 8`, no `--max-size`).

Both arms use one kache binary, built from `6375c60d` with `cargo build --release`, and one store. They have separate checkouts and target directories. The arm that runs first alternates every step, because the first arm takes the kache misses and the second gets the hits.

The plan is commits 1 to 24, then commit 9 (15 back), commit 24 again, and commits 25 to 48: 50 steps.

### What each step records

`replay.py` writes one JSON file per run, rewritten after every step. For each command and arm it records:

- wall seconds, and for the gc arm the seconds between Cargo's `build-finished` message and the exit of `kache cargo-gc run`, which is the collection;
- every `compiler-artifact` message, keyed by package id, target kind and name, profile and features, with `fresh`;
- every `compiler-message`, with the checkout path removed (recorded from step 46 on);
- the kache event of every compile: hit, miss, duplicate or passthrough, and the reason;
- the unit directories the command created and removed;
- after the step, `du -sk` of both targets and the store, and `kache cargo-gc report --json` for the gc target, and for the plain target at the test checkpoints and the last step.

### Correctness checks

The criteria are identical programs and test results, complete outputs and identical diagnostics. Cargo may schedule a unit in the gc arm that the plain arm finds fresh, because collection removed it, so a differing set of scheduled units is not a failure in itself. The harness accounts for every such unit instead:

- Both arms exit 0 and plan the same multiset of artifacts.
- Every unit only the gc arm schedules was removed by its collection earlier, and kache served it as a hit or its event names why it missed.
- The plain arm compiles nothing the gc arm left fresh, and never loses a unit directory.
- Both arms emit the same diagnostics.
- At the first step, the branch switch, the return and the last step, both arms run `cargo test --locked --no-fail-fast --bins` (nushell's 62 unit tests) and `cargo test --locked --no-fail-fast -p nu-parser` (547 to 556 tests), and the pass, fail and ignore sets must match.
- After the run, `replay.py outputs` compares the output files of every unit present in both targets.

nushell's own integration suite (`tests/main.rs`) cannot run in Cargo's per-unit layout. `nu-test-support/build.rs` takes the profile from three levels above `OUT_DIR`, finds `build`, and every test that needs a test binary fails with "profile name `build` is reserved". The bounded suite above is what runs.

### Concurrent builds

`replay.py concurrent` checks out two trees and builds both at once through `kache cargo-gc run`, sharing one store, in three phases: a cold build of commit 19, a build of commit 24 (five lockfile changes later), and a `cargo test --no-run` of commit 24. While tree one builds, tree two runs `kache cargo-gc collect --keep 1 --target-dir <tree one's target>`. With the default 10-second lock timeout it must remove nothing while the build holds the lock; with `--lock-timeout 900` it must wait for the build and then collect. Afterwards both trees rebuild, every rebuilt unit must be one a collection removed and kache served, `nu -c '[1 2 3] | math sum'` must print 6, and the trees' test results must match. This scenario did not run.

### Filesystems and layouts

- **ext4**: the host's file system, through a bind mount into the `kache-builder:x86_64-unknown-linux-musl` container. kache restores by copy or hardlink here.
- **XFS with reflink**: a sparse loop image formatted with `mkfs.xfs -m reflink=1` in a privileged container, holding the checkouts, targets and store, so restores are reflinks. Not run.
- **btrfs**: not measured. The host's kernel has no btrfs module loaded.
- **APFS**: not measured. It needs a Mac; the command is below.

The main replay uses Cargo's default per-unit layout (`build/<package>/<hash>/`). A 10-commit replay of commits 19 to 28 in the legacy layout (`CARGO_UNSTABLE_BUILD_DIR_NEW_LAYOUT=false`, as `tests/target_gc_kache_auto_test.rs` selects it) is configured but did not run.

### Environment

Every Cargo command runs with:

- `RUSTUP_TOOLCHAIN=nightly-2026-11-09`, kache's pinned toolchain, in place of nushell's 1.98.1 pin;
- `CARGO_BUILD_JOBS=16`, a dedicated `CARGO_HOME` and `CARGO_NET_GIT_FETCH_WITH_CLI=false`;
- `CARGO_PROFILE_DEV_DEBUG=line-tables-only`;
- `KACHE_MAX_SIZE=400G`, so that store eviction never removes an entry a collected unit needs;
- `KACHE_EXPLAIN_MISS=1`, so that each event names its unit.

Before the first timed step, `cargo fetch --locked` downloads every commit's dependencies, so no arm pays for downloads.

Line-table debuginfo is a concession to the host. With full debuginfo the shared disk sustained 25 to 45 MB/s of writes, and a step wrote about 10 GB (three 850 MB executables per arm, plus store copies), so steps took 15 to 25 minutes. Line tables halve the bytes and keep the history, the unit graph and every collection decision unchanged. The first 8 steps with full debuginfo ended at 27.3 GiB plain and 20.6 GiB gc, against 12.8 and 9.8 GiB with line tables.

The registry is crates.io. `replay.py` refuses a work directory under a `.cargo/config.toml` that replaces crates.io, such as this repository's, which points at a mirror. Inherited configs that do not replace it are recorded in the results.

## Reproduce

### Linux

Build kache, then run each scenario. `linux.sh` clones nushell into `.work/cgc/src/nushell` on the host, because the image's git has no HTTPS helper, and writes results to `.work/cgc/results/`.

```sh
cargo build --release
sh campaigns/cargo-gc/linux.sh ext4 ext4-main replay --run main
sh campaigns/cargo-gc/linux.sh ext4 ext4-legacy replay --run legacy
sh campaigns/cargo-gc/linux.sh ext4 ext4-concurrent concurrent
sh campaigns/cargo-gc/linux.sh xfs xfs-main replay --run main
python3 -I campaigns/cargo-gc/replay.py outputs --work .work/cgc/runs/ext4-main --results .work/cgc/results/ext4-main-outputs.json
python3 -I campaigns/cargo-gc/replay.py summary .work/cgc/results/*.json
```

If a run stops, rerun the same command with `--resume`. It continues after the last recorded step, first running that step's commands once in both arms so that they start it in the same state.

The main replay needs about 75 GB on ext4 at its peak and about two hours on an idle host. Remove `.work/cgc/runs/<name>` after a run. The XFS image is removed when its container exits.

### macOS (APFS)

Run `replay.py` directly with Python 3.11 or newer. The work directory must be outside this checkout, because this checkout's `.cargo/config.toml` replaces crates.io.

```sh
cargo build --release
rustup toolchain install nightly-2026-11-09
mkdir -p ~/cgc && git clone https://github.com/nushell/nushell ~/cgc/nushell
python3 -I campaigns/cargo-gc/replay.py replay --run main \
  --config campaigns/cargo-gc/nushell.json --kache target/release/kache \
  --source ~/cgc/nushell --work ~/cgc/apfs-main --cargo-home ~/cgc/cargo-home \
  --results ~/cgc/results/apfs-main.json --logs ~/cgc/results/apfs-main-logs \
  --label apfs-main --kache-rev "$(git rev-parse HEAD)"
python3 -I campaigns/cargo-gc/replay.py summary ~/cgc/results/apfs-main.json
```

## Results

### ext4, per-unit layout

47 of 50 steps ran: commits 1 to 24, the switch to commit 9, the return to 24, and commits 25 to 45. Sizes are GiB. "Private" is the report's private bytes: blocks no other file shares.

| Figure | plain | gc |
|---|--:|--:|
| (a) private bytes in the target, step 26 (the return) | 18.01 | 3.17 |
| (a) private bytes in the target, step 47 | not reported | 5.28 |
| (b) private bytes among the eviction candidates the policy selected | | not measured |
| (c) allocated bytes removed, the collector's accounting, summed over the replay | | 31.06 |
| (d) observed filesystem free-space increase | | not measured |
| (e) kache store plus both targets, `du` of each, step 47 / peak | 71.94 / 71.94 | |
| (e) kache store plus the private bytes of both targets, step 26 | 45.18 | |
| target allocated bytes (`du`), step 47 / peak | 32.32 / 32.37 | 6.71 / 9.78 |
| kache store (`du`), step 47 | 32.92 | |
| (f) cumulative wall time, minutes, all 47 steps | 40.5 | 42.1 |
| (f) cumulative wall time, minutes, steps 2 to 47 | 38.7 | 41.5 |
| (f) branch-return latency, seconds (step 26, build and test build) | 57 | 149 |
| collection inside the gc arm's wall time, seconds (94 runs, longest 3.9) | | 29 |

(b) and (d) were not measured. The harness reports the gc target after each collection, not the removed paths' share of private blocks. The disk was shared with other jobs, so a `statfs` delta across a collection cannot be attributed to it. (e) counts hardlinked blocks once per tree it appears in; the second (e) row counts the store once and only the targets' private blocks. The store holds what both arms compiled, so neither arm can be charged for it alone.

Work, steps 2 to 47 (step 1 is a cold build that the plain arm ran first: 928 misses there, 918 hits in gc):

| | plain | gc |
|---|--:|--:|
| Cargo-scheduled units | 1356 | 1343 |
| kache hits | 237 | 225 |
| kache misses, with duplicates | 246 | 320 |
| kache passthroughs | 916 | 837 |
| rustc runs (misses, duplicates and passthroughs) | 1162 | 1157 |

The gc arm scheduled 93 units that the plain arm found fresh: 18 in the replay commands and 75 in the test runs. Collection had removed every one, and kache served every one as a hit. The extra work eviction caused is concentrated at the branch switch and the return. Collection removed 67 units when the replay went back to commit 9 and 75 when it returned to 24, because each lockfile no longer listed the other's versions. Their `incremental.kache-auto` state went with them, so after the switch the gc arm compiled 57 workspace units in full (kache misses) where the plain arm compiled them incrementally (passthroughs), and at the return its build restored 36 units from kache against plain's 28.

Correctness:

- Test results: all 6 suite runs (first, switch and return checkpoints) passed, failed and ignored the same tests in both arms. The last checkpoint did not run.
- Programs and outputs: of 2,736 output files in the 1,023 units both targets hold, 2,672 are byte-identical. 54 belong to workspace packages, which each arm compiles itself, incrementally, so their bytes depend on the arm's history. 10 embed their own arm's target or checkout path, such as `libz-sys`'s `zlib.pc`. None differ otherwise. One unit's file set differs: the plain arm's `nu-experimental` unit holds rustc's temporary objects from the compile the last daemon restart killed.
- Diagnostics: recorded only from step 46. All 4 commands matched.
- No step failed because of the gc arm. Two steps failed the harness's checks because the plain arm compiled more than the gc arm, both after the run was killed and resumed:
  - Step 33: the resumed run's `cargo fetch` phase checked out every commit in the plain checkout, which rewrote the sources of 21 crates there. Plain recompiled 19 build and 10 test units that gc left fresh. `--resume` no longer fetches.
  - Step 46: a daemon restart killed the plain arm mid-build after the gc arm had finished the step's build. After the resync pass, plain compiled 4 more units (`nu`, `nu-cli`, `nu-lsp`, `nu-tui`) and gc compiled none; both then built the test targets with nothing left to compile.

### Unrun

- The last three steps (commits 46 to 48) and the last test checkpoint: from 06:00 UTC another job's tests restarted the host's shared container daemon every few minutes, and each restart killed the run. Step 47 timed nothing: its resync pass did the work.
- XFS with reflink, the legacy layout, and the concurrent-builds scenario: stopped by the owner.
- btrfs, and APFS, including a macOS debug-info case: collection before checking a backtrace, with an older retained executable or a partial build.
- Figures (b) and (d) on every variant, and diagnostics before step 46.

## Conclusions

- **Safety.** On ext4 with the per-unit layout, `kache cargo-gc run` broke no build and changed no test result over 45 commits, a lockfile switch and its return. Every unit Cargo rescheduled after a collection was a kache hit. Output files matched except where each arm compiled a workspace unit itself or embedded its own path.
- **Disk.** The gc target stayed between 4.3 and 9.8 GiB allocated while the plain target grew to 32.4 GiB. At the return, the gc target held 3.2 GiB of private blocks against 18.0 GiB. On ext4 kache restores mostly by copy, so a restored unit's blocks are private to its target and removing it frees them. The kache store was 32.9 GiB by step 47 and is not touched by target collection, so the store, not the targets, dominates the physical total with collection on.
- **Where the bytes are.** At the return, plain's private bytes were 7.2 GiB of linked executables, 6.6 GiB of `incremental.kache-auto` state, 2.5 GiB of rlibs and 0.9 GiB of `deps`. Lockfile changes produce almost all of it: each one leaves a set of units, executables and incremental states that no later build uses.
- **Cost.** Collection itself took 28 seconds across 92 runs. Cumulative wall time was 3 to 7 percent higher in the gc arm, within the noise of a shared host: a single step varied by up to 280 seconds with nothing collected. The cost that is not noise is the branch return: 149 seconds against 57, because collection removes the other lockfile's units after the first build that moves on, and getting them back means restores and full recompiles of workspace units. Someone who switches between branches with different lockfiles pays that on every switch.
- **Shared against private on XFS** is not answered: the reflink variant did not run.
