Prefix: KACH
Next: 145

### KACH-26 · P1 · Reach ccache-level local C/C++ compatibility

- **Area:** Compiler compatibility, correctness, tests
- **Where:** docs/roadmap.md (status), campaigns/cpp/cases.toml (inventory), campaigns/cpp/oracle/ (cases)
- **Problem:** Kache does not yet match pinned ccache's local C/C++ compatibility: inventory rows remain planned or open, and some lanes are unexecuted. Pinned ccache is the compatibility and reuse oracle and raw compilers are the correctness ground truth, across response files and flags, invalidation, equivalent-preprocessing reuse, complete output sets, conditional PCH/module support, host integration and local reliability. Remote storage stays on the later roadmap. Evidence: `kache 1.0.0` rejects `kache cargo-wrapper-cxx` with "unrecognized subcommand", while `~/.cargo/config.toml` sets `HOST_CXX = "cargo-wrapper-cxx"`. Building img 0.14.0 then fails inside cc-rs on macOS ARM64; `CXX=clang++ HOST_CXX=clang++` completes the build. Reproduced 2026-11-29. Chromium 156.0.8078.47 on macOS compiles 46,265 of its 46,511 C/C++/ObjC commands with explicit Clang modules (-fmodules -fmodule-file=...), and Kache passes every one through, as ccache does: on third_party/boringssl with the retained profile only the .S units are cached (measured 2026-12-14).
- **Recommendation:** Execute the campaign until every final acceptance criterion in the plan passes on one integrated revision; safe passthrough, missing tools and unexecuted lanes do not count as cached parity. KACH-22 (mutants in no gate) stays open alongside.
- **Fix with:** reference-parity
- **Effort:** L
- **Design:** [C/C++ parity](docs/roadmap.md#campaign-cc-parity)

### KACH-96 · P1 · Beat mr-boxington 2.0 across compiler-cache workloads

- **Area:** Performance, incremental compilation, correctness, CI
- **Where:** docs/roadmap.md (MBX-00–05), campaigns/mbx/README.md, scripts/bench-mbx-ci.py, existing bench scripts
- **Problem:** Released mbx v2.0.0 (2026-12-04) restores compatible rustc incremental state for changed CI units and claims substantial fresh-runner wins over upstream kache 2.5.0. This heavily modified fork has not been measured against it. The release also identifies fresh registry mtimes/build-script misses and action target restores as confounders.
- **Recommendation:** Immediate priority: qualify pinned binaries and the smoke, then run the paired real-project/local/CI matrix, isolate causes and optimize measured gaps. No stale hits, hangs, missing arms or unreported storage/cold-cost regressions. See [campaign](campaigns/mbx/README.md) for explicit goals and acceptance; KACH-95 gates reliable loaded/macOS trials. Preserve existing C/C++ correctness.
- **Fix with:** reference-parity
- **Effort:** L
- **Design:** [MBX campaign](docs/roadmap.md#campaign-mr-boxington-20-shootout)

### KACH-126 · P1 · No test varies compiler flags and files together against the compiler

- **Area:** Tests, C/C++ correctness
- **Where:** tests, campaigns/cpp/oracle
- **Problem:** Four classes of wrong hit were found by hand in two days: directories that share a mapped name, hidden headers, paths blanked from flags, and variables nothing named. The oracle's cases are fixed scenarios, so none of them failed.
- **Recommendation:** Add a seeded fuzz that builds small trees with every include route, order swaps, -D paths, two checkouts and an older store, and compares each object with the compiler's. Give each file its own time.
- **Acceptance:** A fixed seed set runs in CI, unchanged recompiles hit, and a build with a known fault fails it. No new dependency.
- **Fix with:** reference-parity
- **Effort:** L

### KACH-140 · P1 · Search variables of another language count in the include search

- **Area:** C/C++ keying, correctness
- **Where:** src/compiler/cc/includes.rs (CC_LANGUAGE_INCLUDE_VARIABLES)
- **Problem:** All of C_INCLUDE_PATH, CPLUS_INCLUDE_PATH and the Objective-C ones are searched for every unit. With C_INCLUDE_PATH=b CPLUS_INCLUDE_PATH=m:b, g++ and clang++ take h.h from b, the search ends at the first b, and a new m/h.h restores the old object. Reproduced by the reviewer of #359 with GCC 13 and Clang 18.
- **Recommendation:** Use the variables of the unit's language, or let a directory that is named again further back not end the search.
- **Acceptance:** The new header misses with g++ and clang++.
- **Fix with:** root-cause
- **Effort:** S

### KACH-129 · P2 · A draining daemon breaks off compiles longer than 30 seconds

- **Area:** Daemon lifecycle
- **Where:** src/daemon.rs (CONNECTION_HANDLER_DRAIN_TIMEOUT, accept_loop, kache-config-watch)
- **Problem:** With a compiler that takes 60 seconds, `kache daemon restart` after 4 seconds ends the build with "daemon compilation did not complete; the compiler will not be run again locally". An edit of the config file drains the daemon the same way within 15 seconds (from the code, not reproduced). The limit exists for clients that connect and stay silent, but it also ends handlers whose compiler still runs.
- **Recommendation:** Wait without a limit for handlers that have accepted a compile, as the client does, and keep the limit for the others. Give up the socket and the run lock first, so that a new daemon can start meanwhile.
- **Acceptance:** A test restarts the daemon, and another edits its config file, while a compile runs for longer than the limit; the compile succeeds and a new daemon serves the next one.
- **Fix with:** daemon-lifecycle
- **Effort:** M

### KACH-135 · P2 · Clang searches the directories of a configuration file first, and Kache last

- **Area:** C/C++ keying, correctness
- **Where:** src/compiler/cc/includes.rs (CcSearchPath::of), src/probe/include_dirs.rs
- **Problem:** With -isystem a in a --config= file and -isystem b on the command line, a new header in a restores the old object. Reproduced by the reviewer of #358 with Clang 18.
- **Recommendation:** Put the flags of the configuration file before those of the command line, as Clang does, or take the whole list from the compiler.
- **Acceptance:** The new header misses, for -I, -isystem and -iquote in the file.
- **Fix with:** root-cause
- **Effort:** S

### KACH-141 · P2 · Two #pragma once copies that get the same time restore an object built from both

- **Area:** C/C++ keying, correctness
- **Where:** src/compiler/cc/includes.rs (CcUnitIncludes::twin)
- **Problem:** GCC reads two copies with different times both, and only the first once their times are the same, as after a fresh clone. The read set still holds, and the old object is restored. Reproduced by the reviewer of #359 with GCC 13. It matters where the header does something else the second time.
- **Recommendation:** Record which files of the read set GCC would take for one another.
- **Acceptance:** Making the times equal misses with GCC.
- **Fix with:** root-cause
- **Effort:** S

### KACH-22 · P3 · Changed-line mutation testing runs in no gate

- **Area:** Tests
- **Where:** `Makefile:pr`, `Makefile:mutants-diff`, `.github/workflows/ci.yml`
- **Problem:** `make mutants-diff` exists and AGENTS.md relies on it, but no workflow runs it, so surviving mutants in key derivation, publication and restore branches are found only when a developer runs `make pr` with cargo-mutants installed. Evidence from the KACH-58 lane (2026-12-18): `cargo mutants --list` over the workspace lists 21,782 mutants after the config cleanup. The blanket `replace && with || in run_parsed_rustc` exclusion had lost its justification (the `clean_incremental` line it named is gone) and hid 15 mutants in src/wrapper.rs; they are now in scope and have never been mutation-run, so the first lane run may report survivors there. Ten more exclude_re entries match no mutant in `cargo mutants --list --no-config` and can be pruned once the lane runs: src/notice.rs `replace terminal ->`, `kani_proofs::`, `replace default_cache_executables -> bool with true`, `delete ! in install_shims`, `replace try_collect_slots .* with Ok(None)`, `src/cache_fs.rs:.*replace statfs_total_bytes_macos`, the `pin_kache` guard, `replace > with >= in tree_stamp`, `replace += with *= in Scheduler::wait_for_permit`, and `replace > with >= in FileHashCache<'_>::get_cc_preprocess_memo`.
- **Recommendation:** Run `make mutants-diff` against the merge base on pull requests that touch Rust, with the pinned cargo-mutants version.
- **Fix with:** none
- **Effort:** S

### KACH-63 · P3 · Linux CRT driver probes carry 144 uncovered lines that macOS cannot exercise (was DSLP-121)

- **Area:** Tests · cache key
- **Where:** src/cache_key.rs (record_crt_placement_memo, crt_placement_memo_for, probe_files_with_hash, print_file_name_for, probe_linux_crt_objects_memoized_for, place_linux_crt_objects, driver_search_dirs_for, driver_library_search_dirs_for)
- **Problem:** 144 production lines of the Linux host CRT/libc identity probes are unreachable on the macOS host that measured coverage, and the record could not confirm that a Linux CI cell covers them rather than assuming it does.
- **Recommendation:** Run the instrumented suite in a Linux cell and record the probe coverage; add a focused test for any probe still uncovered there.
- **Fix with:** test-audit
- **Effort:** S

### KACH-66 · P3 · Verify ownership of a pre-existing fallback cache directory

- **Area:** Cache directory security
- **Where:** crates/kache-config/src/config.rs:1349, crates/kache-fs/src/home.rs:32
- **Problem:** If neither an environment nor passwd home is available, the default cache falls back to /tmp/kache. The behavior when that directory already belongs to a different user was not verified; a shared or attacker-controlled cache could affect stored artifacts. Evidence 2026-12-18: Still open. `default_cache_dir_for` (crates/kache-config/src/config.rs) returns the fixed shared `/tmp/kache` when no home resolves, and `Store::open` (crates/kache-store/src/store.rs) runs a bare `create_dir_all` with no owner, mode or symlink check; no code verifies ownership of the cache directory anywhere. A fix changes the default location (a per-uid directory), decides whether an unsafe pre-existing directory is a hard error (the function is infallible and main.rs depends on that), and checks every creator of the directory. That is a contract decision, and the cross-account experiment needs a second account this lane does not have.
- **Recommendation:** Exercise the fallback with a pre-existing directory owned by another account and require safe ownership and symlink handling or a private per-user fallback.
- **Fix with:** security
- **Effort:** M

### KACH-91 · P3 · Share a remote store across fleet repositories through stuff

- **Area:** Remote storage, fleet CI
- **Where:** docs/roadmap.md ("Remote storage" follow-on); laputa-systems/stuff `docs/roadmap.md` CI6 (fleet kache setup action)
- **Problem:** Each repository's CI can at best reuse its own earlier runs through a per-repository Actions cache, while the fleet compiles the same crates (smolith, rustls, graviola, h12tiny and their dependencies) in dozens of repositories. 62 Rust repositories have CI workflows; 38 persisted no compile cache on 2026-11-30, and only 3 mentioned kache.
- **Recommendation:** After local C/C++ parity (KACH-26), decide the remote-storage design the roadmap defers (versioned artifacts, verified transfers, authentication, retention) with a stuff-hosted backend as the first target, so a crate compiled in one fleet repository hits in another. Requested by the owner on 2026-11-30 as the follow-on to the fleet kache setup action.
- **Fix with:** architect
- **Effort:** L

### KACH-97 · P3 · make check fails on macOS with Homebrew cargo 1.100.1: the Legacy-layout GC test

- **Area:** Tests · target GC
- **Where:** tests/target_gc_kache_auto_test.rs (the_old_units_state_goes_and_the_current_units_stays_and_is_reused_legacy_layout)
- **Problem:** On origin/main 2a10d88 with Homebrew cargo 1.100.1 and rustc 1.100.1 on aarch64-apple-darwin, `cargo test --locked -p kache --test target_gc_kache_auto_test` fails at line 191 with `Cargo did not use the Legacy layout` (3 passed, 1 failed), so `make check` cannot pass on that toolchain.
- **Recommendation:** Select the legacy layout in a way the running Cargo honors, or detect the layout Cargo produced and report the case as unsupported. Acceptance: the test binary passes with that toolchain and still covers the legacy layout where Cargo offers it.
- **Fix with:** root-cause
- **Effort:** S

### KACH-99 · P3 · Every C/C++ hit in a new build directory runs the preprocessor

- **Area:** Performance, C/C++ keying
- **Where:** src/compiler/cc.rs (cc_preprocess_memo_key_for_driver, preprocess_hash)
- **Problem:** A warm build of Chromium's base and third_party/boringssl into a fresh output directory (2,032 units, ninja -j6, M1 Max, shared host) hit 2,032 times and ran the preprocessor 2,032 times: median key_ms 163 of median elapsed_ms 170, restore 1 ms. Wall time was 87 s against 36 s for ccache 4.14.3 direct mode on the same targets (one sample each, preliminary). The preprocessor memo recorded by the first directory is not reused by the second. assumed priority.
- **Recommendation:** Find which memo key field differs between two output directories whose command lines are identical, and prove a fresh-directory hit with preprocessor_runs=0.
- **Fix with:** make-it-fast
- **Effort:** M

### KACH-101 · P3 · C/C++ compiles that build or use explicit Clang modules are never cached

- **Area:** Compiler compatibility, C/C++ modules
- **Where:** src/compiler/cc.rs:1111 (the -fmodules refusal), :3675 (-fmodule-file= is already parser-handled)
- **Problem:** Every compile with -fmodules passes through, including explicit modules (-fno-implicit-module-maps -fmodule-map-file= -fmodule-file=, and the -emit-module compiles that build each .pcm). Chromium 156.0.8078.47 on macOS builds 46,265 of its 46,511 C/C++/ObjC commands this way, so with its retained profile no cache handles its C++: on third_party/boringssl only the .S units are cached (laputa-systems/chromium-build docs/qualification/2026-12-14-kache-macos, measured 2026-12-14). ccache 4.14.3 reports could_not_use_modules for the same compiles.
- **Recommendation:** Add explicit-module support: key the module map, every consumed module file and the module build inputs, cache the .pcm as an output, and keep implicit modules refused. Acceptance: a module-emitting compile and its consumers miss then hit with objects and .pcm files identical to an uncached build, and miss after a header inside a module changes, including from a relocated checkout.
- **Fix with:** reference-parity
- **Effort:** L

### KACH-105 · P3 · Owned Python remains in scripts/ and the documentation check

- **Area:** scripts · Python deprecation
- **Where:** scripts/crates-io.py, scripts/mutation-diff.py, scripts/test-crates-io.py, scripts/test-mutation-diff.py, scripts/test-version-consistency.py, scripts/test-bench-contention.py, scripts/bench/ (package and tests), scripts/bench-*.py, scripts/cc-project-{autotools,cc-crate,meson}.py, scripts/perf-gate-{local,report}.py, scripts/trace-phases.py, scripts/volume-shards-check.py, the heredoc in scripts/check-docs.sh
- **Problem:** KACH-61 and KACH-64 kept every Python script that has a caller and wired its tests into `make test-scripts` (run by lint.yml), but did not port any to XSH. The callers are Makefile targets (crates-status, crates-bootstrap, pr, bench-*, perf-gate-local, trace-phases, cc-project-*, volume-shards-run) and scripts/check-docs.sh embeds a Python program. Python is deprecated for owned automation, so each remains a migration debt and every Python test suite keeps CI on a Python runtime.
- **Recommendation:** Migrate one callable slice at a time to XSH (inventory callers, prove behavior on the pinned runtime, then promote), starting with scripts/check-docs.sh and the three suites in `make test-scripts`; remove each Python entry point, its dispatch and its tests when its replacement is accepted.
- **Fix with:** none
- **Effort:** L

### KACH-111 · P3 · A daemon started by a build stays in the build's cgroup

- **Area:** Daemon lifecycle, Linux
- **Where:** the automatic start in src/daemon.rs; usr docs/host-admission.md records the effect
- **Problem:** The daemon that a build starts outlives it and keeps the build's cgroup alive. On a host where each job has a memory reservation, that reservation stays taken: 4 GiB for 43 minutes and 1 GiB for 26 hours on Threadripper on 2026-12-23, 10 GiB for seven minutes the day before.
- **Recommendation:** Check first whether `kache daemon install` or a service on such hosts is enough, because a build then finds a running daemon. If builds must still be able to start one, add a setting that turns the automatic start off, and use it inside budgeted jobs; local hits and stores work without a daemon. Do not move processes between cgroups from kache.
- **Fix with:** lifecycle-concurrency
- **Effort:** S

### KACH-128 · P3 · The include-search tests miss some faults

- **Area:** Tests, C/C++ correctness
- **Where:** tests/integration_test.rs, src/compiler/cc/tests.rs
- **Problem:** An expert review of KACH-112 and KACH-114 changed the code and no test failed when the C++ and Objective-C variables, the SDK directories or the source's own directory were dropped from the search, or when the memo schema and the __TIMESTAMP__ names stayed as before. It also found that a directory that can be entered but not listed (mode 0711) under -isystem stops caching, which is safe. Reported by the reviewer, not repeated here.
- **Recommendation:** Add a case for each: C++ with CPLUS_INCLUDE_PATH, -isysroot, a file in a subdirectory beside the source, and the two schemas.
- **Acceptance:** Each change named here fails a test.
- **Fix with:** root-cause
- **Effort:** S

### KACH-130 · P3 · A toolchain part beyond the driver can change and restore an old object

- **Area:** C/C++ keying, correctness
- **Where:** src/probe/cache.rs, src/compiler/cc.rs
- **Problem:** From a review of KACH-114 and its fix, not repeated here: the key does not notice an assembler that appears later in a COMPILER_PATH directory, cc1 replaced in place, an as script that calls another program, objcopy with -gsplit-dwarf, or an edited specs file that GCC reads without being told.
- **Recommendation:** Ask the driver which programs it runs (-###) and key each by its bytes, as is done for the assembler. Look up the implicit specs file with -print-file-name=specs.
- **Acceptance:** Each of the five changes misses with GCC, and an unchanged compile still hits without another process.
- **Fix with:** native-inputs
- **Effort:** M

### KACH-136 · P3 · Search directories in CCC_OVERRIDE_OPTIONS have the wrong place in the include search

- **Area:** C/C++ keying, correctness
- **Where:** src/compiler/cc/includes.rs (CcSearchPath::of), src/compiler/cc/hidden_flags.rs
- **Problem:** Clang adds the flags at the start (^) or the end (+) of the command line, and Kache searches their directories last. Reported by the reviewer of #358, not repeated here.
- **Recommendation:** Place them where Clang does, or pass through when the variable names a directory.
- **Acceptance:** A new header in such a directory misses.
- **Fix with:** root-cause
- **Effort:** S

### KACH-137 · P3 · GCC with COMPILER_PATH searches its include directory before -isystem

- **Area:** C/C++ keying, correctness
- **Where:** src/compiler/cc/includes.rs (CcSearchPath::of), src/probe/include_dirs.rs
- **Problem:** With COMPILER_PATH=T and -isystem b, GCC looks in T/include before b, and Kache after it. A new header in T/include restores the old object. Reproduced by the reviewer of #358 with GCC 13.
- **Recommendation:** Take the place of such directories from the list that the compiler prints for the whole command line.
- **Acceptance:** The new header misses.
- **Fix with:** root-cause
- **Effort:** S

### KACH-138 · P3 · A newer GCC that Clang picks up for C++ headers leaves the old directory list in use

- **Area:** C/C++ keying, correctness
- **Where:** src/probe/include_dirs.rs
- **Problem:** Clang takes the C++ headers of the newest GCC it finds. When one is installed beside the old one, the list that Kache keeps stays the old one. Reported by the reviewer of #358 with --sysroot, not repeated here.
- **Recommendation:** Watch the directory that holds the versions beside the directories listed.
- **Acceptance:** Adding a newer version directory misses.
- **Fix with:** native-inputs
- **Effort:** S

### KACH-142 · P3 · Smaller faults of the include search from the review of #359

- **Area:** C/C++ keying, correctness
- **Where:** src/compiler/cc/includes.rs, src/compiler/cc.rs (cc_scan_header_probe_line)
- **Problem:** Reported by an expert, not repeated here: Clang with -Il -isystem b where l is a link to b that is then pointed elsewhere; and with GCC, _Pragma("once") that a -D macro gives, __has_include("a/h.h") followed by #import "b/h.h", and once-only copies that differ by a UTF-8 byte order mark alone.
- **Recommendation:** Reproduce each first, then record what the compiler looked at.
- **Acceptance:** Each case misses, or is shown not to happen.
- **Fix with:** root-cause
- **Effort:** S

### KACH-144 · P3 · No test covers the directories built into the compiler on macOS

- **Area:** Tests, C/C++ keying
- **Where:** tests/integration_test.rs (test_cc_hit_follows_every_directory_the_compiler_searches)
- **Problem:** On Linux the test makes built-in directories with --sysroot. Apple's Clang takes the SDK instead, so on macOS the test names the directories with -isystem, and a header that appears in the SDK or in /usr/local/include is not tried.
- **Recommendation:** Try -isysroot with a made-up SDK directory on a Mac, and use it there if the compiler searches usr/local/include and usr/include below it.
- **Acceptance:** The test makes a built-in directory on macOS too.
- **Fix with:** none
- **Effort:** S

### KACH-35 · P4 · No read-only store mode for shared or CI caches

- **Area:** Store
- **Where:** crates/kache-config/src/config.rs (no read-only setting); store writes in src/wrapper.rs (cc publish and daemon handoff), src/daemon_publish.rs, the rustc store path, preprocess memo and probe-record writes, and access-time updates on hits; inventory row cc-rel-readonly-disabled
- **Problem:** Kache can be disabled (KACHE_DISABLED) but cannot use a store read-only: a CI job or a shared cache that should restore but never write has no supported mode, and the inventory row for read-only behaviour has nothing to exercise.
- **Recommendation:** Add a read-only setting that restores hits, skips publication and leaves the store untouched, and cover it with an oracle case that asserts misses compile and nothing is stored.
- **Fix with:** none
- **Effort:** M

### KACH-44 · P4 · Published kache-store methods and link helpers have no production caller (was DSLP-110)

- **Area:** Needs owner · kache-store
- **Where:** crates/kache-store/src/store.rs (reconcile_blob_index, import_verified_restored_entries), crates/kache-store/src/link.rs (set_shared_hardlink_restores, SHARED_HARDLINK_RESTORES)
- **Problem:** Three published items remain after blobs_at_least, keys_for_crates (with CrateHistoryEntry), wait_for_committed_with_timeout and rebase_depinfo_content were deleted. crates.io lists no dependent of kache-store outside the kache workspace (reverse dependencies: kache only, checked 2026-12-18). Remaining: import_verified_restored_entries is the remote-storage import the roadmap defers and is kept. reconcile_blob_index is the strict, non-dropping variant; its six tests are the only specification of the strict refusal that reconcile_blob_index_dropping_unverifiable relaxes, so removing it means collapsing the drop_unverifiable flag too. set_shared_hardlink_restores is called only from link.rs tests: commit e5d57abd removed the [cache] shared_hardlink_restores knob, so production can never enable shared restores, yet docs/deduplication.mdx still documents the knob and scripts/bench-contention.py still writes it into the benchmark config.
- **Recommendation:** Delete the shared-restore mode (policy cell, static, setter, the `shared` branches in hardlink_or_copy, SHARED_TEST_LOCK and its nine test sites, the shared-policy arm of concurrent_invocations_keep_opposite_link_policies_separate) with the stale doc sentence and bench config line; decide whether the strict reconcile mode stays.
- **Fix with:** dead-code-archaeology
- **Effort:** M

### KACH-45 · P4 · cache_key test module serializes on one lock (was DSLP-114)

- **Area:** Tests · cache key
- **Where:** src/cache_key/tests.rs (126 tests share key_test_lock)
- **Problem:** 126 tests take the process-wide key_test_lock to mutate environment variables, making the module effectively serial (47 to 56 s of test time). The tests that returned silently when rustc was missing or the cache directory was unwritable now assert instead.
- **Recommendation:** Inject the environment through KeyEnv and InvocationEnv (already used by the newer tests) so the module can run in parallel.
- **Fix with:** test-audit
- **Effort:** M

### KACH-71 · P4 · Resolve config, fixture and filesystem typing and test gaps (was DSLP-103)

- **Area:** Types · dead code
- **Where:** crates/kache-config/src/config.rs, crates/kache-config/src/invocation.rs, crates/kache-e2e/src/lib.rs, crates/kache-e2e/src/result.rs, crates/kache-e2e/src/cc_oracle/, crates/kache-e2e/src/bin/, crates/kache-fs/src/
- **Problem:** Config helpers accept Result<FileConfig> but discard errors reported separately, two doc comments appear misplaced, and an absolute-cwd check is redundant. The end-to-end harness has identity and unused helpers, wildcard oracle matches, string errors, and untested wrapper binaries. Filesystem code retains an identity path helper, an unexported returned type, unnamed extent flags, a type named Clone, unsafe operations without safety explanations, untested passwd and XDG fallbacks, and six public methods without known consumers: DirSizing::is_partial, DirSizing::shared_ratio, FileSizing::frees_nothing, VolumeUsage::used_ratio, CloneSketch::shares_with and InodeLedger::distinct_inodes. A directory sorting mutation is observable on ext4 but not APFS. P4 cleanup review: Reviewed and left open: it spans three crates and needs per-item caller checks and design choices (config error typing, oracle match exhaustiveness, new tests for untested bins and passwd/XDG fallbacks), beyond a P4 cleanup slice. The six public fs methods have no consumer outside kache-fs's own tests in this workspace.
- **Recommendation:** Check callers and invariants before narrowing config types or deleting identity helpers; make oracle matches exhaustive, review error types and binary coverage, clarify filesystem names and safety invariants, test home resolution, and determine whether the public methods have external consumers.
- **Fix with:** make-invalid-states-unrepresentable
- **Effort:** L

### KACH-131 · P4 · Small C/C++ wrong hits that a review left

- **Area:** C/C++ keying, correctness
- **Where:** src/compiler/cc.rs
- **Problem:** From a review, not repeated here: .file or .loc in a .S file without -g records the working directory; a clang.cfg with a comment that is not UTF-8 hides edits of its @inc.cfg; TZ=:/path edited, or TZDIR changed, with __TIMESTAMP__; -DP=<checkout>/x against -DP=/kache/cc-root/x.
- **Recommendation:** Reproduce each first, then key what the compiler read.
- **Acceptance:** Each case misses, or is shown not to happen.
- **Fix with:** native-inputs
- **Effort:** S

### KACH-132 · P4 · GCC's shortened name of a linked system header hides the link when a macro pastes the name

- **Area:** C/C++ keying, correctness
- **Where:** src/compiler/cc/includes.rs
- **Problem:** GCC prints the canonical path of a system header when that is shorter. The include search finds the link again by the name in the source. When the name is put together by a macro (#include STR(sys/v.h)) nothing says that a link was read, and pointing it elsewhere restores the old object.
- **Recommendation:** Take the name of a computed include from the preprocessor's own output, or leave the unit out of the memo when GCC printed a canonical name and an include was computed.
- **Acceptance:** Repointing the link misses with GCC.
- **Fix with:** native-inputs
- **Effort:** S

### KACH-139 · P4 · A file that two builds name differently is not stored while it is new

- **Area:** C/C++ keying, performance
- **Where:** src/cache_key.rs (inputs_changed_since_keyed)
- **Problem:** GCC names a header read/./part/v.h when the include says ./part/v.h, and read/part/v.h otherwise. When a compile takes the one after the record had the other, the two fingerprints of the file differ in their path alone. Within two seconds of a write the unit then counts as changed during the build and is not stored. The object is right.
- **Recommendation:** Compare the stamps of the two fingerprints without the paths, which are equal as paths there.
- **Acceptance:** Such a unit is stored at once.
- **Fix with:** root-cause
- **Effort:** S

### KACH-143 · P4 · Many #pragma once headers of one size and second make a hit slow

- **Area:** C/C++ keying, performance
- **Where:** src/compiler/cc/includes.rs (CcUnitIncludes::twin)
- **Problem:** Each unread candidate is held against every read file of the same size and second. An expert measured a warm hit at 90 ms instead of 42 with 2,000 such headers, and 650 instead of 110 with 6,000. Generated headers in a fresh clone look like that.
- **Recommendation:** Look the file up by size, second and content.
- **Acceptance:** 2,000 such headers cost no more than headers of different sizes.
- **Fix with:** root-cause
- **Effort:** S

