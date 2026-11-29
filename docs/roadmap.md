# Roadmap

This is the single plan for this repository: all current and future work, and the handoff for resuming it. Campaigns are sections below, and their items interleave in **Sequence**. "Resume the roadmap" means continue from **Status**.

## Status

- **active** (owner direction 2026-11-29): [Cargo build-directory GC](#campaign-cargo-build-directory-gc), spike first (CGC-01). The Chromium build-cache campaign below is complete; its release and Manganese pin follow from `c1607aa`.
- **complete** (owner direction 2026-11-28): [Chromium build cache](#campaign-chromium-build-cache). CBC-00 and CBC-01 are integrated at `a29bd60`: KACH-81 (#172) and KACH-80 (#173) close the review's two underkeying bugs, each with a blocking oracle case that fails on `8dc2286`; KACH-78 (#174) caches GN's explicit dep-info/metadata destinations and fixes store's missing dep-info anchor outside Cargo. Merged by owner direction without waiting for CI; local `make check` passed on each branch, Linux CI on main is still to be read. CBC-04 (KACH-50/53/51) is integrated at `a99e889` (#175): `make check` passes with `TMPDIR` under `.work/tmp` and `KACHE_CACHE_DIR` exported, and the load-sensitive tests passed 20 rounds under CPU load; that run leaked a daemon (KACH-83). CBC-03 (KACH-77) and the flag half of CBC-02 are integrated at `4ab3a07` (#176): time-free inputs reuse the direct memo under epoch passthrough, `-mprefer-vector-width=` and `-mllvm -enable-ext-tsp-block-placement=` are keyed, and probe rejections now log line and directive. CBC-02's remaining probe passthroughs (KACH-79) are diagnosed from CBC-05's rebuild logs instead of guessed, because the named v8 headers contain no literal `__has_include`. CBC-06 (KACH-82) is integrated at `c7817d4` (#177): failed publications no longer leave adoptable uncommitted metadata, retries and failed publications are distinct events, and eligible = hits + misses + duplicate misses + passthroughs + skipped + errors; two independent reviews closed its findings. CBC-05's first measurement (2026-11-29, `1998c34`, Manganese oracle cold then warm `chrome`) failed acceptance: warm C/C++ 43,975 hits of 44,161 (0.42% uncached), but 234 compiles across both passes fell to passthrough with `store unavailable: opening index database` (SQLITE_BUSY_RECOVERY on a 138 GB WAL after a daemon restart), Rust 52 of 338 passed through (27 build-script links: gnu-libc identity behind a sysroot wrapper linker; 25 proc-macro links: relative linker input), and 26 C/C++ compiles were refused as header probes that are not probes. CI on `1998c34` was red on a stale assertion, fixed by #178 (`b50b3b5`). That split the remaining work into CBC-07, CBC-08 and CBC-09, integrated at `3758e98` with green CI on each branch: #180 packs memo read sets (12.7x fewer WAL frames per put), bounds the WAL with `journal_size_limit` and prunes past a missing table or malformed read set; #179 keys relative linker inputs and shebang wrapper-linker bytes; #181 refuses trigraphs only where they can change probe recognition and accepts a `$` macro's own `#define`, which closes the KACH-79 shapes (CBC-02's probe half; the CBC-05 rerun confirms they miss then hit). CBC-10 (KACH-84) is integrated at `35d84f5` (#183, CI green): a native link whose libc the getconf/ldd probe cannot name, linked through a C driver, folds a fixed `link-read-set` marker instead, records every file its `--dependency-file` lists with its digest in the entry's put transaction (index generation 16), and validates them on hit; a missing or unparseable dependency file is not stored. Glibc hosts the probe identifies keep byte-identical keys; there a sysroot wrapper is still keyed by the host libc version. The CBC-05 rerun on `35d84f5` (2026-11-29) reached warm C/C++ 44,149 hits and 14 passthroughs with no store-unavailable passthroughs (the WAL stayed at its 16 MiB limit) and Rust 313 hits and 25 passthroughs; the remainder split into CBC-11 (#185, a header probe is accepted only when all four trigraph and `$` dialects agree) and CBC-12 (#184, thin static archives keyed by their external members). **CBC-05 is accepted** at `3e9bb2b` (2026-11-29, Manganese oracle, kache built with `make release` from that revision): the cold pass had 44,223 C/C++ hits, 13 misses and 0 passthroughs and Rust 313 hits and 25 misses; the warm `chrome` rebuild (11m20s) had 44,202 C/C++ and 338 Rust hits with 0 misses, passthroughs, skips, errors or store failures. `kache stats --since 704s` reports 44,614 eligible and 44,614 hits, which reconciles with the event log: 44,540 events inside the report window plus 74 `chrome_sandbox` hits before it. Next: cut a release from main and pin it in Manganese; then the campaign is complete and C/C++ parity (KACH-26) resumes. C/C++ parity (KACH-26) is paused behind it; its state below is unchanged.
- Last accepted revision: `fc43a9a005ecfe122a8db72fdb64889d3f631a39`; the ledger reports earlier integrated main checks green, but integration at this revision is not established here.
- No parked branch or retry condition is recorded for the current slice. Earlier work branches are historical; check Git before reuse.
- Next: choose the first dependency-ready planned case in `campaigns/cpp/cases.toml`, add its oracle and fix any correctness failure on L3.
- Performance acceptance is waived; macOS CI is disabled and Linux CI is reconciled after local L3 verification and merge, per the 2026-11-23 owner ruling. Missing matrix evidence remains missing.

## Sequence

| ID | Campaign | Owned files | Prerequisites | Acceptance command |
|---|---|---|---|---|
| CGC-01 | Cargo build-directory GC | `src/target_gc/`, `src/cli*.rs`, `tests/` | none | `kache cargo-gc --dry-run --json` on a target directory reports, per profile and for both Cargo layouts, its units and its allocated bytes split into blocks shared with other files (kache store clones and hardlinks) and blocks private to the target, with the private part broken down by unit kind, `incremental/`, `incremental.kache-auto` and stale codegen objects; an integration test checks the split against a target built through kache with a known restored and a known private unit |
| CGC-02 | Cargo build-directory GC | `src/target_gc/`, `src/cargo_proxy.rs` | CGC-01 | unit liveness from Cargo's fingerprint log through `kache cargo`, lockfile-outdated units and generations; removal under Cargo's build-directory lock, one rename per unit, fingerprint first; a removed unit restores as a kache hit on the next build |
| CGC-03 | Cargo build-directory GC | `src/target_gc/`, `src/incremental_policy.rs` | CGC-02 | `incremental.kache-auto` state of units no kept generation uses is removed |
| CGC-04 | Cargo build-directory GC | `campaigns/`, `docs/` | CGC-03 | replayed commit history with branch switches on APFS, reflink XFS or btrfs and ext4, both layouts, concurrent builds in two worktrees: identical compiled crate sets and test results, allocated-block reclamation and cumulative wall time against plain kache |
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

## Campaign: Cargo build-directory GC

Remove Cargo build-directory units that no build will use again, as an opt-in kache subsystem in an isolated `target_gc` module that Cargo's own artifact GC can later replace. Donor: [cargo-gc](https://github.com/leostera/cargo-gc) (MIT, created 2026-11-27): unit liveness from Cargo's `prepare_target` fingerprint log, lockfile-outdated units and their dependents, generations, superseded codegen objects, removal under Cargo's locks.

Why measure first: kache restores outputs into `target/` by clone or hardlink, so deleting a restored unit frees little until the store evicts its entry. What target GC can reclaim under kache is what kache does not share: incremental workspace crates, stale per-invocation codegen objects, `incremental/`, kache's own `incremental.kache-auto` (which neither kache nor cargo-gc prunes today) and passthrough units. CGC-01 reports that split on real trees before any deletion code exists; CGC-02 proceeds only if the private share is worth reclaiming.

## Campaign: Chromium build cache

Make kache fully cache the Manganese/Chromium build, Rust included, with a test suite that is reliable on the hosts that build it. The accepted Chromium measurement (99.73% warm hits) counts C/C++ only; every Rust target passes through (KACH-78). That figure is the non-passthrough rate, not a reconciled hit rate. An external review of `8dc2286` (2026-11-28) found two possible underkeying bugs that come first (CBC-00) and the publication-loss risk behind the 69 entries lost at -j32 (CBC-06). Items CBC-01 to CBC-03 and CBC-06 are independent; CBC-04 can run beside them; CBC-05 measures the integrated result and is the campaign's acceptance. Its consumer is Manganese, which pins the resulting release in `scripts/setup-dev` and `oracle/capture/kache.patch` and resumes its own roadmap afterwards. Full ccache parity, the rest of the CCP inventory and the review's input-discovery consolidation stay with KACH-26; consolidate only duplication these fixes touch.

## Campaign: C/C++ parity

### Goal and state

KACH-26: match the pinned ccache's safe local compiler-cache coverage and observable behavior on macOS and Linux. Ccache is the reuse reference; the raw compiler is the correctness oracle. Preserve Rust support, local storage, scheduling and cross-worktree reuse. Correct passthrough is not cached parity. Work the [ticket backlog](../TODO.md).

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
- Other open work: see [TODO.md](../TODO.md).
