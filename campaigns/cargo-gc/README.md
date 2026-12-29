# Cargo build-directory GC qualification

This campaign answers one question: is collecting Cargo build directories safe, and is it worth its cost, against kache without it? It replays a real project's history in two arms and compares programs, test results, outputs, disk use, free space and wall time.

Three variants ran:

- **ext4, `kache cargo-gc run`** (roadmap slice CGC-04): Cargo's per-unit layout, 47 of 50 planned steps, against plain kache on one shared store.
- **XFS with reflink, the cargo shim** (CGC-07): collection as it ships, after every build through the `cargo` shim, on against off, 17 of 17 steps, each arm on its own file system with its own store.
- **Two worktrees at once on ext4, the cargo shim** (CGC-07): overlapping builds, tests and a `cargo run` in two worktrees of one repository on one store, first in their own target directories and then in one shared `CARGO_TARGET_DIR`, on against off.

[What remains unrun](#unrun) lists the rest.

## Method

### Project

The project is [nushell](https://github.com/nushell/nushell), pinned in [`nushell.json`](nushell.json) to the 48 first-parent commits ending at `5e19fc357da0` (2026-11-22 to 2026-11-29).

- It is a 43-member workspace whose `cargo build` plans about 790 units and whose `cargo test --no-run` adds about 110 more.
- Eight of the 48 commits change `Cargo.lock`: the chrono-to-jiff migration (#7), RustSec bumps of cookie and heapless (#20), bstr (#21), trash (#22), reedline as a git dependency (#23), serde-saphyr (#24), a commit that drops 18 crates (#30) and sysinfo (#41). #20 changes no unit a Linux debug build plans.
- A cold debug build takes about 2 minutes at `-j16` on this host, and the test build another 1 to 2.
- The donor's own benchmark measured nushell on Linux, so plain Cargo's growth on this history is known.

ripgrep was the other candidate. Only 3 of its last 50 commits change `Cargo.lock`, and its target stays under 1 GiB, so it would show little either way.

### Arms

Every step checks out one commit in two checkouts and runs, in each, `cargo build --locked` and then `cargo test --locked --no-run`. Each run in `nushell.json` names how the arms reach Cargo and whether they share a store.

The `main` and `legacy` runs (CGC-04) use the `run` frontend and one shared store:

- **plain**: Cargo with kache as `RUSTC_WRAPPER`.
- **gc**: the same commands through `kache cargo-gc run --` with its defaults (`--keep 8`, no `--max-size`).

The arm that runs first alternates every step, because the first arm takes the kache misses and the second gets the hits. CGC-04 used a kache binary built from `6375c60d`.

The `shim` run and the concurrent scenario (CGC-07) use the `shim` frontend and a store per arm:

- Both arms run `cargo` through a kache `cargo` shim first on `PATH`, a link to kache in a directory marked `.kache-shims` as `kache install-shims` makes it, with kache as `RUSTC_WRAPPER`. This is the path an agent host takes.
- **off** sets `KACHE_CARGO_GC=0`. **on** sets nothing, so collection runs after every build with the shipped defaults: keep 8 generations, no size cap, one summary line. The concurrent scenario sets `cargo_gc.output = "verbose"` in both arms so that every skipped collection is printed; the setting changes what kache prints, not what it collects.
- Each arm has its own kache store, so each compiles what it misses itself and the stores' sizes are each arm's own. With `linux.sh xfs` or `ext4-image`, each arm also lives on its own file system, so `statfs` before and after a command or step measures that arm alone.
- The kache binary is built from `4fa9cb64`, the shipped release. The harness commits after it change nothing outside `campaigns/`.

The `main` plan is commits 1 to 24, then commit 9 (15 back), commit 24 again, and commits 25 to 48: 50 steps. The `shim` plan is commits 17 to 24, then commit 18 (6 back, before the lock-file changes of #20 to #24), commit 24 again, and commits 25 to 31: 17 steps.

### What each step records

`replay.py` writes one JSON file per run, rewritten after every step. For each command and arm it records:

- wall seconds, and the seconds between Cargo's `build-finished` message and the command's exit, which hold the collection when it is on;
- the file system's used bytes from `statfs` before the command and after it, each after `sync -f` of that file system, and at the moment Cargo prints `build-finished`;
- every `compiler-artifact` message, keyed by package id, target kind and name, profile and features, with `fresh`;
- every `compiler-message`, with the checkout path removed;
- the kache event of every compile: hit, miss, duplicate or passthrough, and the reason; build-script runs, which kache logs as misses without a compiler run, are counted apart;
- the unit directories the command created and removed, and the lines collection printed;
- before and after the step, `statfs` of each arm's file system; after it, `du -sk` of the targets and stores, and `kache cargo-gc report --json` for the collecting arm's target, and for the other at the test checkpoints and the last step.

### Correctness checks

The criteria are identical programs and test results, complete outputs and identical diagnostics. Cargo may schedule a unit in the collecting arm that the other arm finds fresh, because collection removed it, so a differing set of scheduled units is not a failure in itself. The harness accounts for every such unit instead:

- Both arms exit 0 and plan the same multiset of artifacts.
- Every unit only the collecting arm schedules was removed by its collection earlier, and kache served it as a hit, or its event names why it missed, or it missed a key that no earlier compile in that store had stored. A miss of a key the store once held would mean kache lost an entry; it stays unexplained.
- The other arm compiles nothing the collecting arm left fresh, and never loses a unit directory.
- Both arms emit the same diagnostics.
- At the first step, the branch switch, the return and the last step, both arms run `cargo test --locked --no-fail-fast --bins` (nushell's 62 unit tests) and `cargo test --locked --no-fail-fast -p nu-parser` (547 to 556 tests), and the pass, fail and ignore sets must match.
- After the last step, the output files of every unit present in both targets must have the same names, and the same bytes unless they differ only where each arm's root directory appears, both embed their own arm's path, or they belong to a workspace package each arm compiled itself.

nushell's own integration suite (`tests/main.rs`) cannot run in Cargo's per-unit layout. `nu-test-support/build.rs` takes the profile from three levels above `OUT_DIR`, finds `build`, and every test that needs a test binary fails with "profile name `build` is reserved". The bounded suite above is what runs.

### Concurrent builds

`replay.py concurrent` clones the project once per arm and adds two worktrees to it with `git worktree add`, `a` and `b`, which share the arm's store. Each phase checks out a commit in each worktree and starts both worktrees' command lists at once; within a worktree the commands run in order. The phases, from `nushell.json`:

| Phase | Target directories | Worktree a | Worktree b |
|---|---|---|---|
| cold | own | #19: build, test --no-run | #19: build, test --no-run |
| diverge | own | #24: build, test -p nu-parser | #21: test --bins, build |
| return | own | #24: test --bins | #19 again: build, test -p nu-parser |
| shared-cold | one shared | #24: build | #19: build |
| shared-tests | one shared | #24: test -p nu-parser, run `nu -c 'sleep 40sec; [1 2 3] \| math sum'` | #19: build, test --bins |
| shared-swap | one shared | #24: build, test --no-run | #19: test -p nu-parser, run the same program |
| shared-alone | one shared | #24: build, test --no-run | nothing |
| shared-back | one shared | nothing | #19: build, test --bins |
| shared-lease | one shared | #24: run the program with `sleep 120sec` | #21, once a's program runs: build, test -p nu-parser |
| shared-after | one shared | #24: build, test --bins | nothing |
| shared-return | one shared | nothing | #19 again: build, test -p nu-parser |

In the first three phases each worktree builds in its own `target/`; in the rest both set `CARGO_TARGET_DIR` to one directory, as an agent host with a global target directory does. #19, #21 and #24 have three different lock files. kache counts every lock file a build in a directory used as current, so in the shared directory a unit becomes outdated only when no worktree's lock file lists it any more: after `shared-alone` and `shared-back` both lock files are known, and in `shared-lease` worktree b moves to #21, which makes #19's units outdated while worktree a's `cargo run` holds the build directory's lease. `shared-after` is the first build after the lease ends, and `shared-return` brings b back to #19.

The arm order alternates every phase. The harness checks:

- every command exits 0, every test passes, and every program prints 6;
- no stderr line says `could not execute process`, names a missing file, a missing or mismatched crate or a missing shared object, or starts with `error`;
- every skipped collection is accounted for by a command of the other worktree in the same build directory: `skipped_in_use` by one that held the lease (a `test` or `run`) while the collection ran, `skipped_cargo_lock_held` by one that was still building, `skipped_collector_busy` by one that was collecting, and `skipped_unnamed_units`, a collection that found units its own build's log did not name, by one that built units while the collecting command ran;
- per worktree and command, the off and on arms have the same test results and diagnostics; in the own-target phases, every unit only the on arm built was removed by its collection and was a kache hit or a key never stored;
- the off arm never collects and never loses a unit directory;
- after the last phase, the output files of every unit present in both arms' targets match, as above.

### File systems and layouts

- **ext4**: the host's file system, through a bind mount into the `kache-builder:x86_64-unknown-linux-musl` container. kache restores by copy or hardlink here.
- **ext4 loop images** (`ext4-image`): one sparse image per arm, formatted with `mkfs.ext4 -m 0` in a privileged container, holding the arm's checkouts, targets and store. The concurrent scenario ran on these.
- **XFS with reflink** (`xfs`): one sparse image per arm, formatted with `mkfs.xfs -m reflink=1`. kache stores by reflink and restores by reflink here, so a restored unit shares its blocks with the store. `container.sh` refuses this mode unless the kernel runs in a virtual machine: on a shared Linux 7.3.9 host, a file-heavy benchmark on loop-mounted XFS left 31,046 `xfs-conv/loop0` kworkers behind and exhausted the host's PIDs. Point `DOCKER_HOST` at a daemon in a disposable VM.
- **btrfs**: not measured. The host's kernel has no btrfs module loaded.
- **APFS**: not measured. It needs a Mac; the command is below.

The replays use Cargo's default per-unit layout (`build/<package>/<hash>/`). A 10-commit replay of commits 19 to 28 in the legacy layout (`CARGO_UNSTABLE_BUILD_DIR_NEW_LAYOUT=false`, as `tests/target_gc_kache_auto_test.rs` selects it) is configured but did not run.

### Environment

Every Cargo command runs with:

- `RUSTUP_TOOLCHAIN=nightly-2026-11-09`, kache's pinned toolchain, in place of nushell's 1.98.1 pin;
- `CARGO_BUILD_JOBS=16`, a dedicated `CARGO_HOME` and `CARGO_NET_GIT_FETCH_WITH_CLI=false`;
- `CARGO_PROFILE_DEV_DEBUG=line-tables-only`;
- `KACHE_MAX_SIZE=400G`, so that store eviction never removes an entry a collected unit needs;
- `KACHE_EXPLAIN_MISS=1`, so that each event names its unit.

Before the first timed step, `cargo fetch --locked` downloads every commit's dependencies, so no arm pays for downloads. `CARGO_HOME` is on the host, outside the measured file systems.

Line-table debuginfo is a concession to the host. With full debuginfo the shared disk sustained 25 to 45 MB/s of writes, and a step wrote about 10 GB (three 850 MB executables per arm, plus store copies), so steps took 15 to 25 minutes. Line tables halve the bytes and keep the history, the unit graph and every collection decision unchanged. The first 8 steps with full debuginfo ended at 27.3 GiB plain and 20.6 GiB gc, against 12.8 and 9.8 GiB with line tables. CGC-07 kept line tables so that its figures compare with CGC-04's.

The registry is crates.io. `replay.py` refuses a work directory under a `.cargo/config.toml` that replaces crates.io, such as this repository's, which points at a mirror. Inherited configs that do not replace it are recorded in the results.

## Reproduce

### Linux

Build kache, then run each scenario. `linux.sh` clones nushell into `.work/cgc/src/nushell` on the host, because the image's git has no HTTPS helper, and writes results to `.work/cgc/results/`.

```sh
cargo build --release
sh campaigns/cargo-gc/linux.sh xfs xfs-shim replay --run shim
sh campaigns/cargo-gc/linux.sh ext4-image conc-ext4 concurrent
sh campaigns/cargo-gc/linux.sh ext4 ext4-main replay --run main
sh campaigns/cargo-gc/linux.sh ext4 ext4-legacy replay --run legacy
python3 -I campaigns/cargo-gc/replay.py summary .work/cgc/results/*.json
```

If a run stops, rerun the same command with `--resume`. A replay continues after the last recorded step, first running that step's commands once in both arms so that they start it in the same state. The concurrent scenario reruns the phase it stopped in, in the arm it stopped in. Restarts of the host's container daemon kill the container, so a loop that reruns with `--resume` until the results are complete is the practical way to run it.

The loop images stay in `.work/cgc/images` so that a resumed run continues on them; remove them once the results are written. The `shim` replay ended at 31 GiB and 23 GiB used in its two images and took 29 minutes; the concurrent scenario peaked at 28 GiB and 23 GiB and took 18 minutes. The `main` replay needs about 75 GB on ext4 at its peak and about two hours on an idle host; remove `.work/cgc/runs/<name>` after it.

### macOS (APFS)

Run `replay.py` directly with Python 3.12 or newer. The work directory must be outside this checkout, because this checkout's `.cargo/config.toml` replaces crates.io. Both arms then share the one APFS volume, so the `statfs` figures cover both.

```sh
cargo build --release
rustup toolchain install nightly-2026-11-09
mkdir -p ~/cgc && git clone https://github.com/nushell/nushell ~/cgc/nushell
python3 -I campaigns/cargo-gc/replay.py replay --run shim \
  --config campaigns/cargo-gc/nushell.json --kache target/release/kache \
  --source ~/cgc/nushell --work ~/cgc/apfs-shim --cargo-home ~/cgc/cargo-home \
  --results ~/cgc/results/apfs-shim.json --logs ~/cgc/results/apfs-shim-logs \
  --label apfs-shim --kache-rev "$(git rev-parse HEAD)"
python3 -I campaigns/cargo-gc/replay.py summary ~/cgc/results/apfs-shim.json
```

## Results

### ext4, `kache cargo-gc run` (CGC-04)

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

### XFS with reflink, the cargo shim (CGC-07)

All 17 steps ran: commits 17 to 24, the switch to commit 18, the return to 24, and commits 25 to 31. Each arm ran on its own 150 GiB XFS image with its own store, in 29 minutes. Sizes are GiB. An empty image already reports 2.93 GiB used, XFS's reservation for its reflink and reverse-mapping metadata; (d) is unaffected, since it is a difference.

| Figure | off | on |
|---|--:|--:|
| (a) private bytes in the target, step 1 (commit #17) | 0.05 | 0.05 |
| (a) private bytes in the target, step 9 (switch to #18) | 8.04 | 0.08 |
| (a) private bytes in the target, step 10 (return to #24) | 8.41 | 0.05 |
| (a) private bytes in the target, step 17 (commit #31) | 16.36 | 3.08 |
| (c) allocated bytes removed (collector accounting), cumulative | 0 | 21.14 |
| (d) observed free-space change, statfs before and after each step, cumulative | -31.02 | -20.07 |
| (d) of which across the seven collections (statfs at Cargo's `build-finished` and after the command) | | +13.10 |
| (e) kache store plus all targets, du of each, step 17 / peak | 36.44 / 36.44 | 23.12 / 23.12 |
| (e) file system used bytes, statfs, step 17 / peak | 33.95 / 33.95 | 23.00 / 23.00 |
| target allocated bytes (du), step 17 / peak | 22.38 / 22.38 | 6.53 / 7.53 |
| kache store (du), step 17 | 14.07 | 16.59 |
| (f) cumulative wall time, minutes, build and test build of all 17 steps | 11.8 | 13.1 |
| (f) cumulative wall time, minutes, test checkpoints | 1.0 | 1.0 |
| (f) branch-switch latency, seconds (step 9, build and test build) | 15 | 67 |
| (f) branch-return latency, seconds (step 10, build and test build) | 2 | 4 |
| seconds after Cargo's `build-finished`, summed over 42 commands (the collection, when on) | 3 | 6 |

(c) and (d) differ where a unit's blocks are shared. kache stored every compile by reflink (15.1 and 17.8 GB, against 8 MB copied) and restored every hit by reflink (1.9 and 3.0 GB, nothing copied or hardlinked), so a unit that came from the store shares its blocks with it, and the collector's accounting counts them as removed. Each collection, against the free space it returned:

| Step | Collected (collector accounting) | Free space returned |
|---|---|--:|
| 5, commit #21 (bstr) | 73 stale units 2.7, 60 kache-auto states 2.8 | 5.05 |
| 6, commit #22 (trash) | 14 stale units 1.8 | 0.00 |
| 8, commit #24 (serde-saphyr) | 23 stale units 1.9, 21 kache-auto states 1.2 | 2.96 |
| 9, switch to #18, build | 68 stale units 2.4 | 0.01 |
| 9, switch to #18, test build | 91 stale units 0.24 | 0.01 |
| 10, return to #24 | 75 stale units 2.7 | 0.04 |
| 16, commit #30 (drops 18 crates) | 129 stale units 2.7, 73 kache-auto states 2.7 | 5.03 |

The three collections that removed incremental state, together with the workspace units compiled incrementally beside it, returned 13.04 of 14.0 GiB: those blocks never enter the store. The four that removed units kache had restored returned 0.07 of 7.1 GiB. The off arm, across the same seven commands, returned 0.05 GiB, which is what flushing after a command does by itself. The file system still ended 10.95 GiB emptier with collection, because the off arm's target keeps everything compiled outside the store: at step 17 it held 8.3 GiB of private `incremental.kache-auto` state, 5.4 GiB of private executables and 2.6 GiB of private rlibs, against 1.5, 1.0 and 0.5 with collection.

Work, all 17 steps and test checkpoints:

| | off | on |
|---|--:|--:|
| Cargo-scheduled units | 1457 | 1644 |
| kache hits | 15 | 160 |
| kache misses, with duplicates | 1201 | 1263 |
| kache passthroughs | 243 | 224 |
| rustc runs (misses, duplicates and passthroughs) | 1444 | 1487 |
| rustc runs that link (bin, test, proc-macro, build script) | 232 | 233 |
| build-script runs: kache hits / misses | 1 / 105 | 14 / 105 |

Each arm has its own store, so both compile every unit the first time; 14 of the off arm's 15 hits are the return to #24, where workspace units it had compiled and stored at step 8 came back. The on arm scheduled 185 units the off arm found fresh, all of them removed earlier by its collection: 102 in the build and test-build commands, 51 at the switch and 51 at the return, and 83 in the nu-parser test run at the switch. 143 were kache hits. The other 42, all at the switch, are the extra work: 40 workspace libraries and 2 build scripts compiled in full, because their last compile at commit 18's source, in step 2, was incremental and passed through, so no store entry existed. That is 43 more rustc runs than the off arm and 19 fewer incremental passthroughs, and the 52 seconds the switch cost. The return to #24 restored all 51 units from kache, in 4 seconds against 2.

Correctness:

- Test results: all 8 suite runs (first, switch, return and last steps) passed the same tests in both arms: 62 unit tests, and 556 nu-parser tests with 2 ignored.
- Diagnostics: all 34 commands emitted the same diagnostics in both arms.
- Outputs: of 2,795 output files in the 1,059 units both targets hold, 2,474 are byte-identical and 292 are identical once each arm's root path is replaced. The other 29 belong to workspace packages, which each arm compiles itself; 11 of those, such as `nu-cmd-lang`'s `shadow.rs` and the `nu` executables, embed their arm's path in another form. No file differs otherwise and no unit's file set differs.
- No step failed the harness's checks, and in neither store did kache miss a key that an earlier compile had stored.

A first run of the same plan gave the same figures within a second or two per step: (c) 21.14 GiB, (d) -31.01 and -20.07 GiB, 13.07 GiB returned by the collections, switch 15 and 69 seconds. Its harness lacked the never-stored rule and failed step 9 on the 42 full compiles; the check of its event logs above found no miss of a key either store had held.

### Two worktrees at once on ext4, the cargo shim (CGC-07)

All 11 phases ran in both arms, each arm on its own ext4 loop image with its own store, in 18 minutes. Sizes are GiB. Phase times are the longer worktree's.

| Phase | Targets | Wall seconds, off / on | Units built, off / on | kache hits, off / on | Collected (collector accounting), on | Free-space change, off / on | Skipped collections, on |
|---|---|--:|--:|--:|--:|--:|---|
| cold | own | 111 / 118 | 1648 / 1648 | 815 / 815 | 0 | -12.04 / -12.04 | |
| diverge | own | 59 / 58 | 219 / 219 | 57 / 57 | 4.80 | -4.64 / -0.77 | |
| return | own | 20 / 20 | 167 / 173 | 149 / 155 | 1.70 | -1.75 / -0.99 | |
| shared-cold | shared | 39 / 38 | 756 / 756 | 741 / 741 | 0 | -4.30 / -4.28 | 2 unnamed units |
| shared-tests | shared | 60 / 44 | 198 / 206 | 189 / 197 | 0 | -1.83 / -1.59 | 4 unnamed units |
| shared-swap | shared | 71 / 43 | 46 / 54 | 35 / 43 | 0 | -2.80 / -2.66 | 4 unnamed units |
| shared-alone | shared | 2 / 1 | 16 / 6 | 16 / 6 | 0 | -0.01 / 0.00 | |
| shared-back | shared | 4 / 3 | 14 / 14 | 14 / 14 | 0 | 0.00 / +0.17 | |
| shared-lease | shared | 123 / 121 | 43 / 16 | 36 / 9 | 0 | -0.94 / -0.94 | 2 in use, 1 unnamed units |
| shared-after | shared | 4 / 4 | 41 / 14 | 39 / 12 | 1.70 | -0.02 / +1.24 | |
| shared-return | shared | 2 / 2 | 25 / 33 | 25 / 33 | 0 | 0.00 / -0.88 | |

| Figure | off | on |
|---|--:|--:|
| (a) private bytes in target a, after the last phase | 4.39 | 2.08 |
| (a) private bytes in target b, after the last phase | 3.94 | 1.61 |
| (a) private bytes in the shared target, after the last phase | 6.89 | 5.94 |
| (c) allocated bytes removed (collector accounting), cumulative | 0 | 8.20 |
| (d) observed free-space change, statfs before and after each phase, cumulative | -28.33 | -22.73 |
| (e) kache store plus all targets, du of each, after the last phase / peak | 32.39 / 32.39 | 25.93 / 26.72 |
| (e) file system used bytes, statfs, after the last phase / peak | 28.38 / 28.38 | 22.79 / 23.15 |
| kache store (du), after the last phase | 11.97 | 11.97 |
| (f) cumulative wall time, minutes | 8.2 | 7.5 |
| (f) branch-return latency, seconds: worktree b back to #19 in its own target (build, test -p nu-parser) | 15.0 | 15.5 |
| (f) branch-return latency, seconds: worktree b back to #19 in the shared target after collection (build, test -p nu-parser) | 2 | 2 |
| Cargo-scheduled units | 3173 | 3139 |
| kache hits | 2116 | 2082 |
| kache misses, with duplicates | 1054 | 1054 |
| kache passthroughs | 11 | 11 |
| rustc runs (misses, duplicates and passthroughs) | 1065 | 1065 |
| units Cargo scheduled that link, compiled rather than restored | 162 | 166 |
| build-script runs: kache hits / misses | 153 / 131 | 157 / 130 |
| commands that failed, of 32 per arm | 0 | 0 |
| stderr lines naming a missing file, crate or process, or `could not execute process` | 0 | 0 |
| skipped collections no command of the other worktree accounts for | | 0 of 13 |

(c) is what the collector counted as removed: 4.80 GiB at `diverge`, 1.70 at `return` and 1.70 at `shared-after`. The observed free-space change is smaller: at `diverge` the on arm used 3.87 GiB less than the off arm, not 4.80, because on ext4 kache restores some outputs by hardlink to the store, and removing a hardlinked file frees nothing. (e) counts a hardlinked file once per tree it appears in.

Wall time in the shared phases depends on which worktree takes Cargo's build-directory lock first, not on collection: in `shared-tests` and `shared-swap` the off arm's worktrees happened to serialize their builds in the slower order.

Concurrency:

- **No build or test failed.** All 32 commands per arm exited 0. The 11 test runs per arm passed all 62 unit tests (5 runs) or 556 nu-parser tests with 2 ignored (6 runs), with the same results in both arms per worktree and command, and all 3 `cargo run`s per arm printed 6. No stderr line said `could not execute process`, named a missing file, crate or shared object, or started with `error`. Per worktree and command, both arms emitted the same diagnostics.
- **Every skipped collection is accounted for.** The on arm skipped 13 collections, all in the shared target:
  - 11 `skipped_unnamed_units`: Cargo had built units in the profile that the collecting build's log did not name. In every case a command of the other worktree that built units overlapped the collecting command. kache removes nothing then and does not record the run, so in the overlapping phases (`shared-cold`, `shared-tests`, `shared-swap`) nothing was collected in the shared directory at all.
  - 2 `skipped_in_use`, both in `shared-lease`: worktree b, switched to #21, built and then ran the nu-parser tests while worktree a's `cargo run` slept 120 seconds in the same directory. #19's units were outdated under both lock files, so collection was due, and both collections stopped at a's lease. The next build alone, a's in `shared-after`, removed them (1.70 GiB), and b's return to #19 in `shared-return` restored 8 more units than the off arm from kache, all hits.
  - No `skipped_cargo_lock_held` occurred. kache checks for unnamed units before it waits for a lock another Cargo holds, and a Cargo that holds the build lock has nearly always written units by then.
- **Own target directories collect as one worktree does.** The only units the on arm scheduled that the off arm found fresh were 6 units of worktree b's return to #19, all removed by its collection at `diverge` and all kache hits. The off arm compiled nothing the on arm left fresh and lost no unit directory.
- **The shared target keeps both lock files' units.** kache treats every lock file a build in a directory used as current, so neither worktree's units become outdated while the other's lock file still lists them; a unit goes only when no lock file seen there lists it, as #19's did once b moved to #21.
- **Outputs.** In the units both arms' targets hold, 6,522 of 6,988 output files are byte-identical and 438 more are identical once each arm's root path is replaced; the other 28 embed their own arm's path in another form. No file differs for another reason and no unit's file set differs, with one exception that is a kache defect independent of collection: the on arm's worktree-a `nu-std` unit holds `rmetagPiJ27/`, rustc's metadata temporary directory. Its event is a hit with `dep_info_runs` 1 and `compiler_runs` 0, so kache started rustc, learned the key from its dep-info, found the entry and killed rustc, which had already created the directory. The off arm took the same hit at the same point without leaving one, and a first run of this scenario left the same kind of directory in another unit. Cargo and rustc ignore it, and collection removes it with its unit.

### Unrun

- btrfs, because the host's kernel has no btrfs module, and APFS, which needs a Mac, including a macOS debug-info case: collection before checking a backtrace, with an older retained executable or a partial build. Both clone like XFS.
- The legacy layout. The `legacy` run is configured but did not run.
- The last three ext4 steps of CGC-04 (commits 46 to 48) and its last test checkpoint: restarts of the host's container daemon killed the run.
- (b), the private bytes among the eviction candidates the policy selected, on every variant: the harness reports the target after each collection, not the removed paths' share of private blocks. On XFS, the free-space change across each collection stands in for it.
- A `skipped_cargo_lock_held` outcome in the concurrent scenario. kache checks for unnamed units before it waits for a Cargo lock, so a collection that meets another Cargo's build stops as `skipped_unnamed_units` whenever that build has written units; none of the 13 skipped collections met a lock-holding Cargo that had not.
- The concurrent scenario on XFS, and the replay through the shim on ext4. The ext4 replay ran `kache cargo-gc run`, which applies the same retention after a build as the shim, but waits up to 10 seconds for Cargo's locks instead of 1.

## Conclusions

- **Safety.** No variant broke a build, changed a test result or a program's output, or left an output incomplete. Every unit Cargo scheduled again after a collection was a kache hit, or a full compile of a key the store had never held. With two worktrees in one target directory, every collection that overlapped the other worktree's build or program stopped, as `skipped_unnamed_units` or `skipped_in_use`, and each skip is accounted for; the units went with the next build that ran alone.
- **Reflink file systems.** On XFS, collection's own accounting overstates what it frees: of 21.1 GiB it counted as removed, 13.1 GiB came back as free space. Units kache restored share their blocks with the store, so removing them returned 0.07 of 7.1 GiB; the space comes from `incremental.kache-auto` state and from workspace units compiled incrementally, which never enter the store (13.0 of 14.0 GiB). Over 15 commits the file system still ended 10.95 GiB emptier with collection, and the target held 3.1 GiB of private blocks against 16.4.
- **Shared target directories.** Collection is safe there and frees little: a collection removes nothing while another Cargo's build overlaps it, and a unit stays while any lock file built there still lists it. In this schedule the shared target was collected once, 1.70 GiB, after the lease ended.
- **Cost.** Collection adds seconds over a replay. The cost is a switch to a lock file whose units collection already removed: on ext4 the return took 149 seconds against 57; on XFS the switch back to #18 took 67 seconds against 15, because collection removed 40 workspace units whose compiles at that source had been incremental and never stored, and the return to #24 took 4 against 2, all hits. Two worktrees took the same time in both arms, apart from the order in which Cargo's build-directory lock served them.
- **A kache defect outside collection.** A hit that kache takes after starting rustc, by killing it once its dep-info gives the key, can leave rustc's metadata temporary directory (`rmeta??????/`) in the unit's output directory. It happened twice in the on arm of the concurrent scenario's runs and never in the off arm or on XFS; the event of the hit is identical in both arms, so collection only adds hits where the race can happen.
