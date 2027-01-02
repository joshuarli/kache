# Roadmap

This is the single plan for this repository: all current and future work, and the handoff for resuming it. Campaigns are sections below, and their items interleave in **Sequence**. "Resume the roadmap" means continue from **Status**.

## Status

**Smolrunners cold misses (2026-12-19).** Include the pinned
[kache-format guest](https://github.com/joshuarli/niceforge/blob/15871ff/smolrunners/docs/mac-throughput.md)
in cache performance qualification. At `bb319c22` on two-slot M1 Max
guests, a cold build took 111.96 s with an empty store versus 63.61 s
uncached. The warm build took 38.62 s versus 50.35 s. Even with all 24
eligible hits, overall guest latency increased 22.7%.

The gap between compiler exit and wrapper return came from a 10 ms status
poll that macOS stretched to about 89 ms; the daemon now waits for the exit
event. On a busy M1 Max host that cut `kache rustc -vV` from 94 to 35 ms
(bare rustc 30 ms), but a cold kache-format build stayed near 5.4 s against
3.8 s uncached. The 45–65 ms between the
`build_script_inputs` and `compiler_identity` phases in six units is
`rustc --print sysroot`; `rustc -vV` follows it. Packages that ship a
`rust-toolchain` file repeated both, and units that start together on an
empty memo each run both. The first workspace unit also spent 305 ms hashing
the workspace tree one file at a time before its compile. Its published
prediction needs that digest, so make the walk faster rather than skip it.

Still isolate wrapper startup. A separate four-job Mac host replay left 2,090 ms of
aggregate miss time unattributed, compared with 912 ms startup, 514 ms
store and 199 ms keying. Measure process launches, IPC and publication
separately before changing hashing or verification. Reproduce with
`cargo test --locked --offline -p kache-format` in clean checkouts,
incremental disabled, the pinned release pair and verified restores.
Capture `kache report --format json` per build root. Compare plain Cargo,
empty store and a populated store from an independent guest with the same
inputs. Include transfer, startup, tests and cleanup. Require cold overhead
≤3%, ≥99% eligible hits, equal outputs and lower total job latency.

- **Active, immediate priority (owner direction 2026-12-15):** [Forge cache consolidation](#campaign-forge-cache-consolidation), FKC-00 first. Make kache the fleet's shared compilation cache, including Forge workloads; retain Forge's compiler/backend and LTO semantics. Play is the first real consumer, then XSH and Chromium/native-heavy builds. Resume the paused MBX shootout, GC rollout and C/C++ parity after this campaign; keep their existing evidence and prerequisites. Correctness and measured noninferiority are mandatory for Forge cache cutover; the historical performance waiver does not apply.
- **parked behind Forge cache consolidation** (owner direction 2026-12-04): [mr-boxington 2.0 shootout](#campaign-mr-boxington-20-shootout), KACH-96. MBX-00 is complete (2026-12-04, [evidence](../campaigns/mbx/mbx-00/)): fork binaries pinned at `b4aeca6c` against checksum-verified mbx v2.0.0 (musl) and plain Cargo on threadripper; the smoke is qualified in all arms after two harness fixes forced by the host (`f78f172d`), and its walls are preliminary overhead-scale numbers. MBX-01 starts now. Resume deferred GC rollout and C/C++ parity after this campaign; KACH-95 is a reliability prerequisite for loaded/macOS trials. The earlier performance waiver does not apply to MBX acceptance.
- **parked behind MBX** (owner direction 2026-11-29; default-on and ship by owner direction 2026-11-30): [Cargo build-directory GC](#campaign-cargo-build-directory-gc). CGC-01 to CGC-03 are integrated (#187–#189): measurement, `kache cargo-gc run`/`collect` with cargo-gc's liveness model under Cargo's locks, and `incremental.kache-auto` retirement by `cargo-unit.json` markers. CGC-05 is integrated (#191): the cargo shim and `kache cargo` collect after `build`, `check`, `test`, `bench`, `run`, `doc`, `rustc`, `rustdoc` and `clippy`, on by default; `cargo_gc.auto = false` or `KACHE_CARGO_GC=0` opts out, and a config that exists but cannot be read turns collection off with a warning. CGC-06 (#193) leases the build directory for `test`, `bench` and `run`, so no collector removes what a running test or program still needs; other commands run under Cargo's own lock and pay nothing. CGC-04 (#192) ran one ext4 replay (nushell, 45 commits with a branch switch and return, per-unit layout): no correctness failure; target `du` 6.7 GiB with collection against 32.3 GiB without at the end (peak 9.8 against 32.4); collection 29 s over 94 runs; branch-return latency 149 s against 57 s because the other lock file's units are removed with their incremental state. Shipped as `release-4fa9cb64` (all three targets green, including the macOS debug-map test); the owner's dotfiles route every agent's cargo through kache's cargo-only shim. CGC-07 (#194) qualified the shipped path through the shim: on XFS with reflink no correctness failure, the file system ended 11.0 GiB emptier over 15 commits (13.1 GiB returned against 21.1 GiB counted, since cloned restores free almost nothing), switch back 67 s against 15 s; two worktrees on one store on ext4, separate and shared targets, 32 commands per arm exit 0 with identical results, 13 skips accounted for (11 `skipped_unnamed_units`, 2 `skipped_in_use`). It found KACH-89, a rustc temp directory left when kache kills rustc on a hit, not caused by collection. APFS (m1-max, `kache cargo-gc --dry-run` on xsh's target): 5.65 GiB allocated, 2.11 GiB shared with the store by clone, 3.54 GiB private (incremental.kache-auto 1.56, executables 1.06, rlibs 0.64), so as on XFS collection reclaims incremental state and uncached units. Deployed 2026-11-30 with `setup-kache --version release-4fa9cb64` and the cargo-only shim on threadripper, lisa and m1-max; `work` was unreachable. m1-max has no GUI login, so launchd's `gui/<uid>` domain does not exist and kache's service start failed (fixed in lane/launchd-headless); it runs with the daemon spawned directly. Decision (owner priority on disk, 2026-11-30): outdated units are still removed at the first build on a new lock file. A switch back costs one rebuild of workspace units (52–92 s in the replays); keeping them would hold their incremental state on every host. Revisit only if agents report switch-back latency. Unmeasured: btrfs, the legacy layout, eviction-candidate private bytes, a real `skipped_cargo_lock_held`. KACH-89 is fixed for Cargo's per-unit layout (#195; the shared `deps/` layout is KACH-90) and launchd runs the agent without a GUI login (#196, `user/<uid>` with Background session type; init rewrites outdated plists, restarting each Mac's daemon once). Next: release, redeploy to every host, confirm a GUI Mac loads the Aqua+Background plist once.
- **complete** (owner direction 2026-11-28): [Chromium build cache](#campaign-chromium-build-cache). CBC-00 and CBC-01 are integrated at `a29bd60`: KACH-81 (#172) and KACH-80 (#173) close the review's two underkeying bugs, each with a blocking oracle case that fails on `8dc2286`; KACH-78 (#174) caches GN's explicit dep-info/metadata destinations and fixes store's missing dep-info anchor outside Cargo. Merged by owner direction without waiting for CI; local `make check` passed on each branch, Linux CI on main is still to be read. CBC-04 (KACH-50/53/51) is integrated at `a99e889` (#175): `make check` passes with `TMPDIR` under `.work/tmp` and `KACHE_CACHE_DIR` exported, and the load-sensitive tests passed 20 rounds under CPU load; that run leaked a daemon (KACH-83). CBC-03 (KACH-77) and the flag half of CBC-02 are integrated at `4ab3a07` (#176): time-free inputs reuse the direct memo under epoch passthrough, `-mprefer-vector-width=` and `-mllvm -enable-ext-tsp-block-placement=` are keyed, and probe rejections now log line and directive. CBC-02's remaining probe passthroughs (KACH-79) are diagnosed from CBC-05's rebuild logs instead of guessed, because the named v8 headers contain no literal `__has_include`. CBC-06 (KACH-82) is integrated at `c7817d4` (#177): failed publications no longer leave adoptable uncommitted metadata, retries and failed publications are distinct events, and eligible = hits + misses + duplicate misses + passthroughs + skipped + errors; two independent reviews closed its findings. CBC-05's first measurement (2026-11-29, `1998c34`, Manganese oracle cold then warm `chrome`) failed acceptance: warm C/C++ 43,975 hits of 44,161 (0.42% uncached), but 234 compiles across both passes fell to passthrough with `store unavailable: opening index database` (SQLITE_BUSY_RECOVERY on a 138 GB WAL after a daemon restart), Rust 52 of 338 passed through (27 build-script links: gnu-libc identity behind a sysroot wrapper linker; 25 proc-macro links: relative linker input), and 26 C/C++ compiles were refused as header probes that are not probes. CI on `1998c34` was red on a stale assertion, fixed by #178 (`b50b3b5`). That split the remaining work into CBC-07, CBC-08 and CBC-09, integrated at `3758e98` with green CI on each branch: #180 packs memo read sets (12.7x fewer WAL frames per put), bounds the WAL with `journal_size_limit` and prunes past a missing table or malformed read set; #179 keys relative linker inputs and shebang wrapper-linker bytes; #181 refuses trigraphs only where they can change probe recognition and accepts a `$` macro's own `#define`, which closes the KACH-79 shapes (CBC-02's probe half; the CBC-05 rerun confirms they miss then hit). CBC-10 (KACH-84) is integrated at `35d84f5` (#183, CI green): a native link whose libc the getconf/ldd probe cannot name, linked through a C driver, folds a fixed `link-read-set` marker instead, records every file its `--dependency-file` lists with its digest in the entry's put transaction (index generation 16), and validates them on hit; a missing or unparseable dependency file is not stored. Glibc hosts the probe identifies keep byte-identical keys; there a sysroot wrapper is still keyed by the host libc version. The CBC-05 rerun on `35d84f5` (2026-11-29) reached warm C/C++ 44,149 hits and 14 passthroughs with no store-unavailable passthroughs (the WAL stayed at its 16 MiB limit) and Rust 313 hits and 25 passthroughs; the remainder split into CBC-11 (#185, a header probe is accepted only when all four trigraph and `$` dialects agree) and CBC-12 (#184, thin static archives keyed by their external members). **CBC-05 is accepted** at `3e9bb2b` (2026-11-29, Manganese oracle, kache built with `make release` from that revision): the cold pass had 44,223 C/C++ hits, 13 misses and 0 passthroughs and Rust 313 hits and 25 misses; the warm `chrome` rebuild (11m20s) had 44,202 C/C++ and 338 Rust hits with 0 misses, passthroughs, skips, errors or store failures. `kache stats --since 704s` reports 44,614 eligible and 44,614 hits, which reconciles with the event log: 44,540 events inside the report window plus 74 `chrome_sandbox` hits before it. Next: cut a release from main and pin it in Manganese; then the campaign is complete and C/C++ parity (KACH-26) resumes. C/C++ parity (KACH-26) is paused behind it; its state below is unchanged.
- Last accepted revision: `fc43a9a005ecfe122a8db72fdb64889d3f631a39`; the ledger reports earlier integrated main checks green, but integration at this revision is not established here.
- No parked branch or retry condition is recorded for the current slice. Earlier work branches are historical; check Git before reuse.
- Parked branches outside the current slice (recorded 2026-12-12, none scheduled): `park/cc-caller-prefix-map` (`8010e5e9`) holds an untested experiment from the Bun caller-map proof for #207, a `KACHE_CC_PATH_NORMALIZE=caller` mode that keys and runs a clang compile under the caller's own `-ffile-prefix-map` for `KACHE_BASE_DIR`; it needs an owner decision before tests and docs. `deslop/k1` to `deslop/k7` hold the unmerged 2026-11-20 deslop records with their small refactors and tests, based on `11cbdba8`; each must be rebased past the Windows and clang-cl removals and pass `make check` before reuse.
- MBX resume (after Forge cache consolidation): MBX-01 is PAUSED (owner needed the host for perf-sensitive work, 2026-12-04 ~22:50Z): the hk pull lane is measured and committed (`campaigns/mbx/mbx-01/hk/`, 5 paired samples, no qualification failures; mbx medians 68.8% under kache cold, 52.4% under on pull) plus its 3-pass cargo supplement, and 11 of 20 mise-matrix records are preserved in `campaigns/mbx/mbx-01/mise-partial/` (kache cold +39% over cargo, mbx pull 60.8s matching upstream oracle shape; see `mbx-01/ANALYSIS.md` for open analysis questions). All lane processes are killed; scratch is wiped. Resume: decide whether to restart the mise matrix from scratch (`rm -rf /var/tmp/mbx-lanes/mise-pull/run-01` first — bench-pull refuses existing outputs) or keep the partial and continue; `sh campaigns/mbx/run-remaining-lanes.sh` re-enters and skips completed lanes — note it does not retry partial ones without the wipe. Then aube top-crate and aube-mid lanes, the fork itself, one C-heavy consumer, the interval/acceptance analysis, then MBX-02; after MBX acceptance, resume the parked GC rollout and first dependency-ready C/C++ oracle.
- Performance acceptance is waived; macOS CI is disabled and Linux CI is reconciled after local L3 verification and merge, per the 2026-11-23 owner ruling. Missing matrix evidence remains missing.

## Sequence

| ID | Campaign | Owned files | Prerequisites | Acceptance command |
|---|---|---|---|---|
| FKC-00 | Forge cache consolidation | existing benchmark harness, `docs/roadmap.md` | none | pinned Forge/kache/LLVM controls; actual wrapper/store routing and output inventory; paired Play and XSH baseline |
| FKC-01 | Forge cache consolidation | `src/compiler/rustc.rs`, `src/cache_key.rs`, wrapper/store tests; coordinated Forge frontend | FKC-00 | strict Forge rustc units miss then hit through kache, including all IR sidecars; backend/flag/input changes miss; no wrapper recursion or silent LLVM fallback |
| FKC-02 | Forge cache consolidation | existing store/protocol and native compiler paths; coordinated Forge LTO | FKC-01 | Forge whole-program cache artifacts share kache storage with independently validated semantic keys, FRG-2 resolved for cutover, native C/C++ objects use kache; no redundant blob store |
| FKC-03 | Forge cache consolidation | existing integration/oracle/performance gates | FKC-02 | native Play and XSH cold/warm/relocated/concurrent builds, mutation/fault controls, release execution and performance noninferiority |
| FKC-04 | Forge cache consolidation | consumer pins, Buildlib setup and docs, coordinated Forge fork | FKC-03 | qualified kache default for Forge fleet builds; old duplicate caching paths retired where proven; explicit uncached reference and rollback retained |
| MBX-00 | mr-boxington shootout | `campaigns/mbx/`, `scripts/bench-mbx-ci.py` | none | pinned native binaries, dependency-free smoke, correct outputs and cache/state reports; raw baseline recorded |
| MBX-01 | mr-boxington shootout | `scripts/bench/`, `campaigns/mbx/` | MBX-00 | pinned hk/aube/mise and fork build scenarios; actual cache behavior and raw paired results |
| MBX-02 | mr-boxington shootout | `scripts/bench/`, `campaigns/mbx/` | MBX-00, MBX-01 | same-path and relocated fresh-target and fresh-runner CI, registry repack and action/store-only arms; state on/off; restore/build/save and bytes |
| MBX-03 | mr-boxington shootout | `scripts/bench-edit-loop.py`, `scripts/bench-contention.py`, `campaigns/mbx/` | MBX-00; KACH-95 for loaded/macOS | first/steady edit, worktree and six-job contention, GC replay and disk/RSS evidence |
| MBX-04 | mr-boxington shootout | measured bottlenecks only | MBX-01–03 | profile-led fixes, correctness and fault oracles; incremental portability prototype only if justified |
| MBX-05 | mr-boxington shootout | `campaigns/mbx/`, `docs/` | MBX-04 | integrated paired matrix, correctness and noninferiority/lead gates; report remaining losses explicitly |
| CGC-01 (done) | Cargo build-directory GC | `src/target_gc/`, `src/cli*.rs`, `tests/` | none | `kache cargo-gc --dry-run --json` on a target directory reports, per profile and for both Cargo layouts, its units and its allocated bytes split into blocks shared with other files (kache store clones and hardlinks) and blocks private to the target, with the private part broken down by unit kind, `incremental/`, `incremental.kache-auto` and stale codegen objects; an integration test checks the split against a target built through kache with a known restored and a known private unit |
| CGC-02 (done) | Cargo build-directory GC | `src/target_gc/` | CGC-01 | `kache cargo-gc run -- <cargo args>` observes unit liveness from Cargo's fingerprint log; outdated units, generations and superseded objects are removed under Cargo's build-directory locks, one rename per unit (legacy layout: fingerprint first); a removed unit restores as a kache hit on the next build |
| CGC-03 (done) | Cargo build-directory GC | `src/target_gc/`, `src/incremental_policy.rs` | CGC-02 | `incremental.kache-auto` state of units no kept generation uses is removed |
| CGC-04 (ext4 per-unit done) | Cargo build-directory GC | `campaigns/`, `docs/` | CGC-03 | replayed commit history with branch switches on APFS, reflink XFS or btrfs and ext4, both layouts, concurrent builds in two worktrees: identical program and test results and outputs; Cargo-scheduled units, kache hits, misses, passthroughs and real compiles counted with and without collection; private bytes, eviction-candidate private bytes, allocated bytes removed, observed free-space change, store plus targets, cumulative wall time and branch-return latency reported separately |
| CGC-05 (done) | Cargo build-directory GC | `src/cargo_proxy.rs`, `src/target_gc/`, `crates/kache-config/` | CGC-03 (CGC-04 assumed by owner direction 2026-11-30) | on by default (owner, 2026-11-30), a plain `cargo build`/`test`/`check`/`run` through the kache cargo shim or `kache cargo` collects after cargo exits; with it off the shim is byte-for-byte unchanged; stdout, stdin, exit status and signals match plain cargo; a GC error never changes cargo's exit status; nested cargo does not deadlock; no-op overhead measured |
| CGC-06 (done) | Cargo build-directory GC | `src/target_gc/`, `src/cargo_proxy.rs` | CGC-05 | while a `test`, `bench` or `run` started through the shim, `kache cargo` or `kache cargo-gc run` executes, no collector removes anything from its build directory (`skipped_in_use`); a two-process test with a harness blocked on a barrier fails without the lease; other commands run no metadata query |
| CGC-07 (done) | Cargo build-directory GC | `campaigns/`, `docs/` | CGC-06 | the shipped cargo-shim path on XFS with reflink and in two concurrent worktrees on one store (own and shared targets): identical results and outputs, counted work, observed statfs free space separate from collector accounting |
| CBC-00 (done) | Chromium build cache | `src/compiler/cc.rs`, `campaigns/cpp/` | none | VFS per-file `use-external-name: false` (KACH-80) and the last `-fprofile-use=` directory (KACH-81) each miss after an edit through the public wrapper; a profile directory symlink cycle refuses |
| CBC-01 (done) | Chromium build cache | `src/args.rs`, `src/compiler/rustc.rs`, `tests/` | none | GN-style `rustc --emit=dep-info=PATH,link -o OUT` misses then hits with byte-identical rlib and dep-info (KACH-78) |
| CBC-02 (done) | Chromium build cache | `src/compiler/cc.rs`, `campaigns/cpp/` | none | the KACH-79 compiles miss then hit with raw-identical objects |
| CBC-03 (done) | Chromium build cache | `src/compiler/cc.rs` | none | warm pass under `KACHE_CC_SOURCE_DATE_EPOCH=passthrough` reports `preprocessor_runs=0` for time-free inputs; a `__TIME__` case still misses (KACH-77) |
| CBC-04 (done) | Chromium build cache | test fixtures | none | `make check` passes with `TMPDIR` under `.work/tmp` and `KACHE_CACHE_DIR` exported (KACH-50), and the KACH-53/51 tests pass under host load |
| CBC-06 (done) | Chromium build cache | `crates/kache-store/`, event log | none | fault-injected publication at each stage and concurrent puts keep the store consistent; failed publications are distinct events (KACH-82) |
| CBC-07 (done) | Chromium build cache | `crates/kache-store/` | none | 5 memo puts of 1,300 shared inputs write at least 10x fewer WAL frames than `1998c34`; prune succeeds without `cc_probe_resolutions` and past a malformed read set; the WAL truncates to `journal_size_limit` on reset |
| CBC-08 (done) | Chromium build cache | `src/cache_key.rs` | none | a relative linker input file is keyed by content and an unresolvable one refuses; a shebang wrapper linker's bytes change the key |
| CBC-09 (done) | Chromium build cache | `src/compiler/cc.rs` | none | the Chromium non-probe shapes (KACH-79) no longer refuse, and a real probe stays detected or refused in both trigraph modes |
| CBC-10 (done) | Chromium build cache | `src/cache_key.rs`, rustc wrapper | CBC-08 | a native Linux rustc link through a wrapper linker that adds `--sysroot` to a fixture glibc, on a musl host, misses then hits, and a change to the libc file the link actually read (including through a `libc.so` linker script) misses (KACH-84) |
| CBC-11 (done) | Chromium build cache | `src/compiler/cc.rs` | CBC-09 | the CBC-05 rerun's three refused shapes (a `??/` literal, a function-like `$` macro, `$` in a macro body) are accepted, and a probe the trigraph or `$` dialect changes still refuses |
| CBC-12 (done) | Chromium build cache | `src/cache_key.rs`, `src/native_archive.rs` | CBC-08 | a rustc link against a GNU thin archive misses, hits, and misses after a member changes; a missing member refuses |
| CBC-05 (done) | Chromium build cache | `docs/roadmap.md` | CBC-00, CBC-01, CBC-03, CBC-06, CBC-07, CBC-08, CBC-09, CBC-10, CBC-11, CBC-12; CBC-02's flag half | warm Chromium rebuild with a release built from the integrated revision reconciles eligible invocations, hits, misses, passthroughs and successful and failed publications for C/C++ and Rust; Rust targets no longer pass through |
| CCP-02 | C/C++ parity | `src/cache_key/`, `src/compiler/`, `campaigns/cpp/` | CCP-01 runner | `make cc-oracle CASE=<id>` |
| CCP-03 | C/C++ parity | `src/compiler/`, `campaigns/cpp/` | CCP-01 and relevant CCP-02 guards | `make cc-oracle CASE=<id>` |
| CCP-04 | C/C++ parity | `src/compiler/`, `campaigns/cpp/` | CCP-02; CCP-03 for response cases | `make cc-oracle CASE=<id>` |
| CCP-05 | C/C++ parity | `src/compiler/`, `src/wrapper/`, `campaigns/cpp/` | CCP-02 and relevant CCP-03 parsing | `make cc-oracle CASE=<id>` |
| CCP-06 | C/C++ parity | `src/compiler/`, `campaigns/cpp/` | CCP-02, CCP-03, CCP-05 | `make cc-oracle CASE=<id>` |
| CCP-07 | C/C++ parity | `campaigns/cpp/`, `scenarios/`, launcher and compiler paths | applicable CCP-03–06 | `make cc-project-autotools TOOLCHAINS="gcc clang cc"` and applicable project gates |
| CCP-08 | C/C++ parity | `src/`, `crates/kache-store/`, `campaigns/cpp/` | CCP-01; alongside CCP-02–07 | `make cc-oracle CASE=<id>` and affected store/wrapper tests |

## Campaign: Forge cache consolidation

### Goal and ownership

Owner direction (2026-12-15): consolidate the overlapping compiler caches in [joshuarli/kache](https://github.com/joshuarli/kache) and [laputa-systems/forge](https://github.com/laputa-systems/forge). Forge owns rustc backend selection, compiler/IR optimization, LTO and compiler-specific semantic inputs; kache owns shared compilation caching, content-addressed storage, validation, atomic publication/restore, deduplication, concurrency, eviction and reporting. The end state is one cache service and storage lifecycle for qualified fleet compilation, not nested wrappers or duplicated stores. Keep ordinary Cargo/LLVM and GCC/Clang workflows unchanged; retain Forge's uncached mode for independent verification. Preserve standalone Forge usability; no mandatory kache dependency for upstream or a network service. Implement jointly in the fleet forks rather than assuming one project can solve both sides alone.

Why now: Play reports 14.7 s second-worktree Forge build versus 351 s cold Cargo, using Forge's own store, not kache ([Play metrics](https://github.com/joshuarli/play/blob/0a88c22557cdb220b6dd33694e71626ffeb10128/docs/metrics.md)). That is a useful iteration result, not a controlled cache-versus-cache comparison. Forge already wraps rustc, caches native C/C++ objects (or delegates to ccache), and stores `.forge-lto` IR sidecars and whole-program objects ([architecture](https://github.com/laputa-systems/forge/blob/main/docs/architecture.md)). Kache already has native compiler and rustc adapters, store, scheduler, relocation, GC, fault tests and diagnostics. Prefer reuse, remove duplication after qualification, and transfer only genuinely useful Forge-specific functionality.

### Execution

- **FKC-00 — baseline and feasibility.** Pin exact kache, Forge backend/frontend, rustc and native tools. Inspect both wrapper entrypoints, output discovery, native compiler routing, Forge LTO cache/key implementation, and kache protocol/store/GC contracts. Reproduce Play's result with distinct stores and target directories; run plain Cargo/LLVM uncached, LLVM+kache, Forge uncached, Forge native store, and Forge+kache prototype where available. Use identical compiler/backend within cache comparisons; account separately for Cargo skipping invocations, native objects, IR artifacts, linking, and compiler speed. Exercise cold, no-op, warm fresh target, relocated worktree, edit, and concurrent builds; count actual invocations/hits/passthroughs, bytes/private allocated blocks, wall/CPU/RSS and cache overhead. Start with small witnesses and Play on macOS; use native x86-64 musl for XSH/Play Linux, not emulated timings. Reuse existing benchmarks, no parallel harness. Establish where the native store genuinely wins before designing the adapter.
- **FKC-01 — one wrapper boundary.** Prototype a minimal explicit composition: Forge selects the effective compiler/backend and passes the fully specified compile request to kache, or a proven alternative with equivalent identity and one cache decision. Both tools currently occupy `RUSTC_WRAPPER`; do not blindly stack wrappers, recurse into the cargo shim, mutate global user config, or treat opaque wrapper bytes as proof of backend identity. Keep `--no-llvm-fallback` semantics and distinguish intentional host/LLVM jobs from Forge target units; a failed Forge compile must not be cached as a successful Forge result through fallback. Extend existing rustc key/output paths and tests, not a second rustc cache. Include exact rustc/host/target, backend binary and semantic config identity, codegen/LTO/ISA/feature flags, environment, sysroot, external/owned linker and dependency content as applicable; maintain correct relocation/debug paths. Discover and restore all required rlibs, metadata, dep-info, native objects, diagnostics and `.forge-lto` sidecars as a complete atomic artifact set. Test missing/changed/corrupt sidecar and backend, lazy rlibs, proc macros/build scripts, split compile/link and restore followed by real downstream LTO; unsupported invocations refuse or pass through transparently without unsafe hits.
- **FKC-02 — whole-program and native cache.** Forge's compiler remains the authority for semantic whole-program keys (including actual IR module bytes, link inputs, backend options, target/features and dependency closure); preserve its specialized LTO optimizations and lazy-library semantics. Reuse kache's existing verified CAS/publication/eviction via the smallest suitable typed artifact interface, only if ordinary compiler outputs cannot cover this boundary. Do not create a generic second RPC framework or move compiler policy into kache. Audit lifetime of restored IR/object sidecars under Cargo GC and concurrent links, and avoid double caching. Route Forge's native cc/clang/gcc invocations through existing kache native adapters rather than Forge's native-object cache or ccache, with identity, dependencies and diagnostics intact. Coordinate with Forge on [FRG-2](https://github.com/laputa-systems/forge/blob/main/TODO.md): store vs no-store XSH dist executables differed despite equal IR sidecars; reproduce and resolve that compiler/cache semantic discrepancy before trusting shared LTO results. Prove changed owned inputs invalidate cached links. Don't hide the discrepancy by replacing the store or weakening equality.
- **FKC-03 — qualification and hillclimb.** Use existing cache-key underkeying tests, store fault and concurrent-publication tests, e2e/oracle and `make check` gates. Add narrow executable negative controls: backend switch/rebuild, semantic options, target/ISA, dependency/IR and linker changes, corrupted or missing artifacts, relocation, concurrent identical requests, interrupted producers and daemon unavailability, eviction/GC with live links. Compare Forge uncached, cold and warm cached outputs byte-for-byte where deterministic (including whole-program artifacts); where nondeterminism is intrinsic, document and independently prove equivalent behavior rather than allowing cache-induced differences. Require matching diagnostics/exit semantics, no silent fallback, correct outputs, downstream link and execution, and actual reuse. Run strict Forge Play dev/dist and extracted release tests, representative media correctness checks, XSH release-shaped fat LTO and owned linker, then native-heavy Chromium workloads as available. Include native macOS arm64 and Linux x86-64 musl; native aarch64 musl for fleet rollout when provisioned. Pair on quiet hosts; compare Forge+kache to Forge native store with equally primed state and inputs. No material regression in cold/warm/edit/relocated/concurrent wall time, disk or correctness; optimize measured losses, including client/daemon overhead, clone restoration and shared-store locking. Use established performance methodology and report missing cells as unqualified. Do not confuse compiler runtime quality with cache performance.
- **FKC-04 — cutover.** Once verified, ship pinned versions via the existing release/Buildlib mechanisms; update Forge and first consumer (Play) setup so kache is the normal fleet cache, then XSH and other qualified consumers. Disable redundant Forge unit/native/LTO storage in integrated mode only after equivalent capabilities are proven, and remove duplicate fleet-fork paths once no supported caller needs them. Keep explicit uncached operation and a git/pin rollback; no permanent second active cache for the same artifacts. Do not delete users' old stores or migrate raw bytes implicitly. Preserve standalone/upstream compatibility; if a specialized compiler cache cannot yet be safely replaced, isolate it, record why and keep the migration open. Close only on actual end-to-end evidence, not a new config flag.

### Results

**2027-01-02, XSH on Linux x86_64 musl.** Forge `8a53f9c1` runs Kache `ebc800d6` as its artifact provider: Forge asks
`kache-engine` for a unit by its own key and compiles when there is none. Rustc is wrapped once. This is the
alternative FKC-01 allows, so nothing stacks `RUSTC_WRAPPER`. The comparison with Forge's own store used the same
compiler, inputs and flags for 270 units of XSH:

| | Forge's store | Kache |
|---|---:|---:|
| Build that fills the store | 199.1 s | 182.7 s |
| Three builds that restore everything | 1.57, 1.50, 1.64 s | 1.84, 1.79, 3.25 s |
| Store size | 1,058 MB | 465 MB |

- All eight builds exited 0 with the same executables, and each warm build restored 270 of 270 units.
- With a backend Kache does not trust, the provider refused the request and Forge compiled the 47 units itself.
- In XSH's own lint container the first build took 185 s and the next, in an empty target directory, 44 s. Both exited 0.
- The host was shared, so read the times as "no large loss", not as a gain. A warm restore costs 0.2 to 0.3 s more.

**2027-01-02, generated workspace on Linux x86_64 musl.** `scripts/ci/forge_provider.xsh` takes an installed Forge, a
Kache binary and a new work directory. CI runs it on x86_64 and ARM64 Linux in the musl `e2e` job, with the Forge release
that `.github/tools.lock.json` pins. It builds 24 small crates and one program with whole-program optimization, and
compares every build through Kache with a build that uses no cache: same executable, exit status and diagnostics.

| Case | Result with Forge `ff0c13fd` |
|---|---|
| Restore all units | 25 of 25 restored, the same 24 warnings |
| A crate that fails to compile | exit 101 and the same errors twice, nothing stored |
| A new comment in the program | one crate compiled, the optimized whole program restored |
| One C file from a build script, built three times | compiled, restored, then compiled again after a header edit |
| A new compiler flag, then an edited crate | nothing reused, then 2 of 25 compiled |
| Each of the 159 stored files flipped, shortened or removed | 477 cases, every executable correct |
| 3 rounds of 8 builds that fill one empty store | no failed store, then a full restore |
| 33 builds killed at different times | every next build correct, every store complete after it |
| `kache gc` during 20 builds | 460 of 500 units reused, every executable correct |

Kache `ebc800d6` fails the row with 8 builds at a time: a writer that lost the race refused with "unit
files changed while storing" and removed the winner's valid entry. The fix judges only the files a writer stored itself.
An `index.db` cut to half its size gives correct builds that store nothing until the index is removed (KACH-156).

**2027-01-02, fastermod on Linux x86_64 musl.** 245 units and 128 C objects, whole-program optimization, 12 jobs, three
interleaved runs on a shared host. Forge without a provider uses its own store for units and ccache for C.

| Median wall time | Forge's store and ccache | Kache |
|---|---:|---:|
| Build that fills an empty cache | 32.0 s | 32.8 s |
| One comment edited in the program | 0.64 s | 0.98 s |
| One function edited in the program | 3.10 s | 3.88 s |

- Before this measurement Kache needed 40.1 s for the first row. It scanned each large tree-sitter parser for header probes
  at about 20 MB/s, and four times when the source had a `$`.
- The edited function costs more because Forge's own store also keeps snapshots of single functions, which the provider
  does not.

What this does not cover, by slice:

- **FKC-00:** Play, and the plain Cargo and LLVM controls on a quiet host.
- **FKC-02:** with GCC, only a build in the same target directory reuses a C object: Kache keys GCC's whole environment.
- **FKC-03:** macOS.
- **FKC-04:** XSH's Lint and Test jobs are the first consumer. Forge's own store stays the default until the rows above
  pass.

Keep work small: initial baseline and minimal adapter first, then one artifact class at a time. Do not invent another caching service, universal compiler interface, new bookkeeping system or policy layer. Use existing kache releases, protocol, tests and metrics; changes in Forge should be narrow and upstreamable where appropriate. Follow both repositories' verification rules and the fleet's executable-contract standard. No cache speedup justifies an incorrect hit.

## Campaign: mr-boxington 2.0 shootout

Immediate next work (KACH-96): [campaign protocol, targets and executable smoke](../campaigns/mbx/README.md). Compare this fork against released mbx 2.0.0 and plain Cargo, including fresh CI incremental-state reuse, edit latency, parallel builds, storage/GC and correctness. Retain the existing C/C++ oracle; do not infer the fork's performance from upstream kache benchmark rows. The initial experiment is deliberately local and dependency-free; real fresh-runner transport and project lanes remain required.

## Campaign: Cargo build-directory GC

Remove Cargo build-directory units that no build will use again, as an opt-in kache subsystem in an isolated `target_gc` module that Cargo's own artifact GC can later replace. Donor: [cargo-gc](https://github.com/leostera/cargo-gc) (MIT, created 2026-11-27): unit liveness from Cargo's `prepare_target` fingerprint log, lockfile-outdated units and their dependents, generations, superseded codegen objects, removal under Cargo's locks.

Why measure first: kache restores outputs into `target/` by clone or hardlink, so deleting a restored unit frees little until the store evicts its entry. What target GC can reclaim under kache is what kache does not share: incremental workspace crates, stale per-invocation codegen objects, `incremental/`, kache's own `incremental.kache-auto` (which neither kache nor cargo-gc prunes today) and passthrough units. CGC-01 reports that split on real trees before any deletion code exists; CGC-02 proceeds only if the private share is worth reclaiming.

## Campaign: Chromium build cache

Make kache fully cache the Manganese/Chromium build, Rust included, with a test suite that is reliable on the hosts that build it. The accepted Chromium measurement (99.73% warm hits) counts C/C++ only; every Rust target passes through (KACH-78). That figure is the non-passthrough rate, not a reconciled hit rate. An external review of `8dc2286` (2026-11-28) found two possible underkeying bugs that come first (CBC-00) and the publication-loss risk behind the 69 entries lost at -j32 (CBC-06). Items CBC-01 to CBC-03 and CBC-06 are independent; CBC-04 can run beside them; CBC-05 measures the integrated result and is the campaign's acceptance. Its consumer is Manganese, which pins the resulting release in `scripts/setup-dev` and `oracle/capture/kache.patch` and resumes its own roadmap afterwards. Full ccache parity, the rest of the CCP inventory and the review's input-discovery consolidation stay with KACH-26; consolidate only duplication these fixes touch.

## Campaign: C/C++ parity

### Goal and state

KACH-26: match the pinned ccache's safe local compiler-cache coverage and observable behavior on macOS and Linux. Ccache is the reuse reference; the raw compiler is the correctness oracle. Preserve Rust support, local storage, scheduling and cross-worktree reuse. Correct passthrough is not cached parity. Work the [ticket backlog](../work/tickets).

CCP-00 bootstrap and CCP-01 runner exist. CCP-02–08 have landed substantial coverage but remain incomplete; the inventory is authoritative. The latest ledger records 196 inventory entries: 143 oracle, 43 planned, 6 conditional and 4 out of scope; 139 cases block and four remain open: `cc-eqp-comment-only`, `cc-eqp-unused-macro`, `cc-eqp-inactive-conditional`, and `cc-input-token-paste-probe`. Recount from the inventory before relying on these figures.

- CCP-02: cover header appearance, shadowing, symlinks, generated probes, compiler replacement, tool/config files, time macros, policy changes and input races. Resolve token-pasted header probes without stale hits.
- CCP-03: cover response quoting, nesting, encoding, paths and failure behavior; driver options, flags and invocation shapes must either key all inputs or preserve fallback.
- CCP-04: compare safe equivalent-preprocessing reuse with ccache while preserving observable warnings, debug information and time-sensitive behavior.
- CCP-05: restore complete object, dependency, diagnostic and sidecar sets; exercise missing, corrupt and partial output behavior.
- CCP-06: exercise supported PCH and explicit module consumers with their prerequisites and conservative invalidation.
- CCP-07: validate universal objects, SDKs, frameworks and launchers, plus pinned zlib, LLVM, Chromium, `cc`-crate, Meson and Autotools builds through cold, warm, edit, revert and relocation phases.
- CCP-08: cover store damage, eviction, concurrency, cancellation, interrupted publication and diagnostics. KACH-22 tracks mutation testing.

### Decisions

- Wrong output and stale hits outrank reuse and feature expansion. Preserve exact compiler status, diagnostics, side effects and complete output sets. Failed compiles cannot become hits.
- Equivalent preprocessing reuse for comment-only and similar edits is declined where observable debug or warning behavior makes it unsound; preserve the open cases and distinguish correct misses from parity.
- Response-file cycles hang pinned ccache; `cc-rsp-cycle` disables that reference arm and requires raw compiler agreement. GCC rejects a UTF-8 BOM that Clang accepts.
- Profile inputs, path-named Clang config and GCC specs files, and supported VFS overlays are content-keyed. Bare searched configs, nested config `@` files, specs `%include`, and overlays with `use-external-names: false` pass through. Sidecars under `-S`, implicit modules and module production pass through.
- CCP-08 store race and damage regressions cover materialization, missing/corrupt entries, cancellation and stale locks. `cc-rel-size-limit-eviction` is constrained by eviction grace; stats reset does not apply to event-log-derived statistics. Read-only mode remains KACH-35.
- Quoted rooted macro collision was fixed with a capture guard; keep the shared-cache cross-checkout regression. Do not repeat the already completed warm-regression bisect absent new evidence.
- The 2026-11-23 owner ruling waives performance acceptance and macOS CI; Linux CI runs in the background after local L3 verification. It supersedes older timing and CI requirements. Feature completion comes first. Include gluon Meson/Ninja launcher integration in CCP-07.

### Baseline

The initial source baseline was `4401c7a09498d2225ab22e7d1e74bef20211ca8f`. L3 was Alpine 3.25 x86_64 musl, GCC 15.2, Clang 23.1.4 and ccache 4.14.3. Autotools/libtool passed locally on Ubuntu 22.04 GCC 11.4 and Clang 14; macOS and musl cells remain unverified. The last formal L1 performance rerun at `ee2402bf` failed all six workloads; no formal result includes the later connection pool. M1 timing was ineligible and L2 and newer L1 timings were missing. These historical performance results do not establish current performance. [Reports](../campaigns/cpp/reports/) retain dated evidence.

### Acceptance

CCP-01 is the differential and transition runner: `make cc-oracle`, `make cc-oracle CASE=<id>`, `make cc-oracle-full`, and `make cc-oracle-negative-control`. Each arm has isolated state and identical fixture paths. Compare raw, ccache and kache status, ordered diagnostics, output inventory, bytes, dependencies and sidecars. Prove actual hits and avoided code generation after output deletion; exercise semantic edit, revert, irrelevant edit, relocation and policy/toolchain changes as applicable. Negative controls must detect stale results, missing sidecars, disabled invalidation and disabled caching. Report wrong output, missed reuse, reference defects, nondeterminism and unavailable tools separately.

Use transparent (`KACHE_CC_PATH_NORMALIZE=0`, `KACHE_CC_SOURCE_DATE_EPOCH=passthrough`) and reproducible profiles with equivalent effective flags. Never enable ccache sloppiness globally; PCH and limited implicit modules need declared assumptions and violation tests. Raw behavior wins on ccache defects. Establish raw-versus-raw stability before interpreting byte differences.

For final correctness, classify every applicable pinned behavior, run its transitions in both profiles without unresolved stale hits, demonstrate required safe reuse, validate real projects and local fault controls, and document unsupported cases. Run `make check`, applicable `make e2e`, `make e2e-negative-control`, oracle controls and affected tests under the governing verification rules. Preserve Rust coverage. Required correctness matrix evidence covers M1 Apple and standalone LLVM Clang, L1/L2 glibc and L3/L4 musl with GCC and Clang, current and prior supported compiler versions; unrun cells are not passes. The owner's CI and performance waiver above applies to completion gates, not to claims of measured coverage.

### Needs environment

Native L3 is provisioned for correctness. Standalone LLVM Clang on M1 was unavailable; retry that cell when installed. Autotools macOS/musl, Chromium and Meson launcher cells need their provisioned hosts and pinned project inputs. Native ARM64 and M1 evidence cannot be inferred from cross-compilation. Timing, if later reinstated, needs quiet native hosts and the locked paired protocol; the earlier loaded M1 run was ineligible.

### Execution boundary and non-goals

Prioritize local C/C++ compatibility: GCC, Clang, Apple Clang, C/C++, existing Objective-C, Objective-C++, preprocessed assembly and available clang-cl; preserve correct fallback for unsupported shapes. Native Windows/MSVC, CUDA/HIP, distributed execution, general C++ module production and remote storage are outside this campaign. PCH and explicit module consumers remain in scope. Use isolated worktrees and disposable stores. Follow current repository verification and PR rules.

### Reference

Pinned [ccache 4.14.3](https://ccache.dev/manual/4.14.3.html), tag `v4.14.3`, commit `16464deae5188f8ef333cc693c58b63ee884e43e`; identities, matrix and project pins are in [lock.toml](../campaigns/cpp/lock.toml), cases in [cases.toml](../campaigns/cpp/cases.toml), and fixtures in [oracle](../campaigns/cpp/oracle/). Reference updates require an explicit baseline change and differential rerun. Use ccache's pinned upstream suites to validate its installation, and write original behavioral adapters rather than copying implementation text.

## Later

- Remote storage: after local parity, decide whether to pursue versioned artifacts, backend selection, verified transfers, authentication, retention and independent operational acceptance.
- Firefox cross-checkout: productionize and upstream the cache-agnostic patches; address vendored checksums, system-NSS, bare-Cargo and Windows support, and consider the `remote_settings` residual (#167).
- Firefox: consider a config-file `path_only_env_vars` setting and dedicated test, retaining the include-only safety gate.
- Other open work: see [work/tickets](../work/tickets).
