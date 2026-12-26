Prefix: KACH
Next: 130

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

### KACH-118 · P1 · A header that appears beside a header with a quoted include can restore a stale object

- **Area:** C/C++ keying, correctness
- **Where:** src/compiler/cc.rs (cc_shadowing_names, cc_include_search_dirs)
- **Problem:** The source has <sub/x.h>, -Ia finds a/sub/x.h, and that header has a quoted v.h, found at a/v.h. Creating a/sub/v.h hides it, but the old object is restored: the search covers the source's own directory and the include directories, not the directory of the including header. Reproduced with GCC 13 and Clang 18 on Linux x86-64, on 2be43e3 and with KACH-112.
- **Recommendation:** Resolve each include from the directory of the file that holds it (KACH-127).
- **Acceptance:** Creating a/sub/v.h misses with both compilers, and unchanged trees hit.
- **Fix with:** root-cause
- **Effort:** M

### KACH-125 · P1 · A header below a mapped root is checked under the wrong name

- **Area:** C/C++ keying, correctness
- **Where:** src/compiler/cc.rs (cc_shadowing_names)
- **Problem:** In src/, #include <src/foo.h> with -I<tree>/include -I<tree> reads <tree>/src/foo.h. The shadowing check strips the mapped root and looks for foo.h, so a new include/src/foo.h goes unseen and the old object is restored. Reproduced with GCC 13 and Clang 18 on Linux x86-64, on 2be43e3 and with KACH-112.
- **Recommendation:** Compare real paths when looking for the directory that provided a header. Correct the sentence in docs/getting-started/c-cpp.mdx that says every earlier directory is checked.
- **Acceptance:** The new header misses with both compilers.
- **Fix with:** root-cause
- **Effort:** S

### KACH-126 · P1 · No test varies compiler flags and files together against the compiler

- **Area:** Tests, C/C++ correctness
- **Where:** tests, campaigns/cpp/oracle
- **Problem:** Four classes of wrong hit were found by hand in two days: directories that share a mapped name, hidden headers, paths blanked from flags, and variables nothing named. The oracle's cases are fixed scenarios, so none of them failed.
- **Recommendation:** Add a seeded fuzz that builds small trees with every include route, order swaps, -D paths, two checkouts and an older store, and compares each object with the compiler's. Give each file its own time.
- **Acceptance:** A fixed seed set runs in CI, unchanged recompiles hit, and a build with a known fault fails it. No new dependency.
- **Fix with:** reference-parity
- **Effort:** L

### KACH-127 · P1 · The key records which headers were read, not how each was found

- **Area:** C/C++ keying, correctness
- **Where:** src/compiler/cc.rs (cc_shadowing_names, digest_cc_shadowing_names_stamped)
- **Problem:** Every hidden-header fault so far is a search route the check does not model (KACH-113, KACH-116, KACH-118 to KACH-123, KACH-125). A list of routes cannot be shown complete.
- **Recommendation:** For each include in a file that was read, record the name, its form, the including directory, and the directory and content that provided it, with candidates from the compiler's own search list. Resolve all of them again on a hit. Preprocess or pass through a unit with a dependency that no resolved include explains.
- **Acceptance:** The cases of the tickets above miss, the flag fuzz (KACH-126) finds no wrong object, and warm builds are measured against main.
- **Fix with:** root-cause
- **Effort:** L

### KACH-115 · P2 · GCC's shortened system header names can restore an object built for another directory

- **Area:** C/C++ keying, correctness
- **Where:** src/compiler/cc.rs (cc_preprocess_memo_key_for_driver, parse_preprocess_dependencies)
- **Problem:** GCC replaces a system header's name with its canonical path when that is shorter. A unit compiled in <tree>/out/cold with -isystem <tree>/out/cold/../sys therefore records <tree>/out/sys/v.h. The same command in <tree>/obj/cold has the same memo identity, resolves the recorded name to <tree>/out/sys/v.h, finds it unchanged and restores that object, although this build reads <tree>/obj/sys/v.h. Reproduced on deca3b7 and after KACH-114 with GCC 13 on Linux x86-64; Clang keeps the name as spelled and misses. By reading, not reproduced: a system directory that is a symlink, or one above the checkout, has the same gap.
- **Recommendation:** Fold the canonical, mapped path of each named system directory into the memo identity. Measure the warm cost with 30 or more -isystem directories.
- **Acceptance:** The second directory misses with GCC, and a fresh build directory beside the first still shares its memo.
- **Fix with:** root-cause
- **Effort:** S

### KACH-116 · P2 · A system header that is itself a link can restore a stale object with GCC

- **Area:** C/C++ keying, correctness
- **Where:** src/compiler/cc.rs (parse_preprocess_dependencies)
- **Problem:** GCC replaces a system header's name with its canonical path when that is shorter. With sys/v.h a link to r1.h, the read set names r1.h; pointing the link at r2.h leaves r1.h unchanged and restores the old object. Reproduced on 2be43e3 with GCC 13 on Linux x86-64. Clang keeps the name as spelled and misses.
- **Recommendation:** Record the name each include was found under beside the file read, and resolve it again on a hit (KACH-127).
- **Acceptance:** Repointing the link misses with GCC, and an unchanged tree still hits without the preprocessor.
- **Fix with:** root-cause
- **Effort:** S

### KACH-119 · P2 · GCC's shortened system header names hide a header from the shadowing check

- **Area:** C/C++ keying, correctness
- **Where:** src/compiler/cc.rs (cc_shadowing_names)
- **Problem:** With -isystem $PWD/build/../inc/first -isystem $PWD/build/../inc/read, GCC names the header inc/read/v.h. That is not below the directory as spelled, so a new inc/first/v.h goes unseen and the old object is restored. Reproduced with GCC 13 on Linux x86-64, on 2be43e3 and with KACH-112; Clang misses with KACH-112.
- **Recommendation:** Compare canonical paths, or resolve the include by its written name (KACH-127).
- **Acceptance:** The new header misses with GCC, with links and with .. in the directory.
- **Fix with:** root-cause
- **Effort:** S

### KACH-120 · P2 · A new file in the working directory does not replace a forced include

- **Area:** C/C++ keying, correctness
- **Where:** src/compiler/cc.rs (cc_shadowing_names)
- **Problem:** -include v.h and -imacros v.h look in the working directory before the include directories. With the source in src/, -Iread and read/v.h read, creating ./v.h restores the old object. Reproduced with GCC 13 and Clang 18 on Linux x86-64, on 2be43e3 and with KACH-112.
- **Recommendation:** Treat a forced include as a quoted include of a file in the working directory (KACH-127).
- **Acceptance:** Creating ./v.h misses for -include, --include= and -imacros.
- **Fix with:** root-cause
- **Effort:** S

### KACH-121 · P2 · Headers below a sysroot are not checked for new files that hide them

- **Area:** C/C++ keying, correctness
- **Where:** src/compiler/cc.rs (cc_include_search_dirs)
- **Problem:** A new header in S/usr/local/include does not hide the one read from S/usr/include with --sysroot=S, and -I=/one is read as a directory of that literal name, so a new S/one/v.h goes unseen before S/two/v.h. Both restore the old object. Reproduced with GCC 13 and Clang 18 on Linux x86-64, on 2be43e3 and with KACH-112. -isystem=/dir already passes through.
- **Recommendation:** Take the search list from the compiler (KACH-127). Until then refuse -I=, -iquote= and -idirafter= forms and $SYSROOT values.
- **Acceptance:** Both new headers miss, and a cross build with an unchanged sysroot hits.
- **Fix with:** root-cause
- **Effort:** M

### KACH-129 · P2 · A draining daemon breaks off compiles longer than 30 seconds

- **Area:** Daemon lifecycle
- **Where:** src/daemon.rs (CONNECTION_HANDLER_DRAIN_TIMEOUT, accept_loop, kache-config-watch)
- **Problem:** With a compiler that takes 60 seconds, `kache daemon restart` after 4 seconds ends the build with "daemon compilation did not complete; the compiler will not be run again locally". An edit of the config file drains the daemon the same way within 15 seconds (from the code, not reproduced). The limit exists for clients that connect and stay silent, but it also ends handlers whose compiler still runs.
- **Recommendation:** Wait without a limit for handlers that have accepted a compile, as the client does, and keep the limit for the others. Give up the socket and the run lock first, so that a new daemon can start meanwhile.
- **Acceptance:** A test restarts the daemon, and another edits its config file, while a compile runs for longer than the limit; the compile succeeds and a new daemon serves the next one.
- **Fix with:** daemon-lifecycle
- **Effort:** M

### KACH-22 · P3 · Changed-line mutation testing runs in no gate

- **Area:** Tests
- **Where:** `Makefile:pr`, `Makefile:mutants-diff`, `.github/workflows/ci.yml`
- **Problem:** `make mutants-diff` exists and AGENTS.md relies on it, but no workflow runs it, so surviving mutants in key derivation, publication and restore branches are found only when a developer runs `make pr` with cargo-mutants installed. Evidence from the KACH-58 lane (2026-12-18): `cargo mutants --list` over the workspace lists 21,782 mutants after the config cleanup. The blanket `replace && with || in run_parsed_rustc` exclusion had lost its justification (the `clean_incremental` line it named is gone) and hid 15 mutants in src/wrapper.rs; they are now in scope and have never been mutation-run, so the first lane run may report survivors there. Eleven more exclude_re entries match no mutant in `cargo mutants --list --no-config` and can be pruned once the lane runs: src/notice.rs `replace terminal ->`, `kani_proofs::`, `replace default_cache_executables -> bool with true`, `delete ! in install_shims`, `replace try_collect_slots .* with Ok(None)`, `src/cache_fs.rs:.*replace statfs_total_bytes_macos`, the `pin_kache` guard, `replace > with >= in tree_stamp`, `replace += with *= in Scheduler::wait_for_permit`, the `cc_first_include_dir_providing_cached` guard and `replace > with >= in FileHashCache<'_>::get_cc_preprocess_memo`.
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

### KACH-122 · P3 · A dangling link or a directory that becomes a header is not seen

- **Area:** C/C++ keying, correctness
- **Where:** src/compiler/cc.rs (digest_cc_shadowing_names_stamped)
- **Problem:** first/v.h is a dangling link, or a directory, and read/v.h is read. When first/v.h becomes a file the old object is restored: the listing holds the name in both states. Reproduced with GCC 13 and Clang 18 on Linux x86-64, on 2be43e3 and with KACH-112.
- **Recommendation:** Count a name only when it resolves to a file, and record what a link leads to (KACH-127).
- **Acceptance:** Both changes miss.
- **Fix with:** root-cause
- **Effort:** S

### KACH-123 · P3 · A new GCC precompiled header is not seen in every include directory

- **Area:** C/C++ keying, correctness
- **Where:** src/compiler/cc.rs (cc_implicit_pch_key)
- **Problem:** GCC reads v.h.gch instead of v.h when it is beside it. One created in a CPATH or -idirafter directory after the first build goes unseen and the old object is restored. Reproduced with GCC 13 on Linux x86-64, on 2be43e3 and with KACH-112.
- **Recommendation:** Look for NAME.gch beside every candidate of an include (KACH-127).
- **Acceptance:** A .gch created in a CPATH, C_INCLUDE_PATH or -idirafter directory misses.
- **Fix with:** root-cause
- **Effort:** S

### KACH-128 · P3 · The include-search tests miss some faults

- **Area:** Tests, C/C++ correctness
- **Where:** tests/integration_test.rs, src/compiler/cc/tests.rs
- **Problem:** An expert review of KACH-112 and KACH-114 changed the code and no test failed when the C++ and Objective-C variables, the SDK directories or the source's own directory were dropped from the search, or when the memo schema and the __TIMESTAMP__ names stayed as before. It also found that a directory that can be entered but not listed (mode 0711) under -isystem stops caching, which is safe. Reported by the reviewer, not repeated here.
- **Recommendation:** Add a case for each: C++ with CPLUS_INCLUDE_PATH, -isysroot, a file in a subdirectory beside the source, and the two schemas.
- **Acceptance:** Each change named here fails a test.
- **Fix with:** root-cause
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

