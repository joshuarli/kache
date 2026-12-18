Prefix: KACH
Next: 105

### KACH-26 · P1 · Reach ccache-level local C/C++ compatibility

- **Area:** Compiler compatibility, correctness, tests
- **Where:** docs/roadmap.md (status), campaigns/cpp/cases.toml (inventory), campaigns/cpp/oracle/ (cases)
- **Problem:** Kache does not yet match pinned ccache's local C/C++ compatibility: inventory rows remain planned or open, and some lanes are unexecuted. Pinned ccache is the compatibility and reuse oracle and raw compilers are the correctness ground truth, across response files and flags, invalidation, equivalent-preprocessing reuse, complete output sets, conditional PCH/module support, host integration and local reliability. Remote storage stays on the later roadmap. Evidence: `kache 1.0.0` rejects `kache cargo-wrapper-cxx` with "unrecognized subcommand", while `~/.cargo/config.toml` sets `HOST_CXX = "cargo-wrapper-cxx"`. Building img 0.14.0 then fails inside cc-rs on macOS ARM64; `CXX=clang++ HOST_CXX=clang++` completes the build. Reproduced 2026-11-29. Chromium 156.0.8078.47 on macOS compiles 46,265 of its 46,511 C/C++/ObjC commands with explicit Clang modules (-fmodules -fmodule-file=...), and Kache passes every one through, as ccache does: on third_party/boringssl with the retained profile only the .S units are cached (measured 2026-12-14).
- **Recommendation:** Execute the campaign until every final acceptance criterion in the plan passes on one integrated revision; safe passthrough, missing tools and unexecuted lanes do not count as cached parity. KACH-22 (mutants in no gate) stays open alongside.
- **Fix with:** reference-parity
- **Effort:** L
- **Design:** [C/C++ parity](docs/roadmap.md#campaign-cc-parity)

### KACH-92 · P1 · Every -mcpu= compile passes through as an unsupported flag

- **Area:** C/C++ keying · flag classification
- **Where:** src/compiler/cc.rs (CC_FLAGS)
- **Problem:** kache 2.0.0-rc.2 refuses `-mcpu=` as an unsupported flag, so a build that passes it to every compile caches nothing. node-build's aarch64-apple-darwin recipe passes `-mcpu=apple-m1`: building node's libuv, openssl, cares, brotli and zlib through the shims reported 1,315 compiles and 1,315 passthroughs (`unsupported flag(s): -mcpu=apple-m1`), 0 hits.
- **Recommendation:** Classify `-mcpu=` as CapturedByProbe like `-march=`: `cc -###` resolves it into `-target-cpu` plus features on clang (Apple clang 21: apple-m1 → apple-a14, apple-m2 → apple-a15, native → the host core) and gcc's driver expands `native` into cc1's `-mcpu=`. Acceptance: `cc -c foo.c -o foo.o -mcpu=apple-m1` does not refuse; resolved tokens differ between no `-mcpu`, apple-m1 and apple-m2; a node-build dependency rebuild in a second worktree hits.
- **Fix with:** root-cause
- **Effort:** S

### KACH-96 · P1 · Beat mr-boxington 2.0 across compiler-cache workloads

- **Area:** Performance, incremental compilation, correctness, CI
- **Where:** docs/roadmap.md (MBX-00–05), campaigns/mbx/README.md, scripts/bench-mbx-ci.py, existing bench scripts
- **Problem:** Released mbx v2.0.0 (2026-12-04) restores compatible rustc incremental state for changed CI units and claims substantial fresh-runner wins over upstream kache 2.5.0. This heavily modified fork has not been measured against it. The release also identifies fresh registry mtimes/build-script misses and action target restores as confounders.
- **Recommendation:** Immediate priority: qualify pinned binaries and the smoke, then run the paired real-project/local/CI matrix, isolate causes and optimize measured gaps. No stale hits, hangs, missing arms or unreported storage/cold-cost regressions. See [campaign](campaigns/mbx/README.md) for explicit goals and acceptance; KACH-95 gates reliable loaded/macOS trials. Preserve existing C/C++ correctness.
- **Fix with:** reference-parity
- **Effort:** L
- **Design:** [MBX campaign](docs/roadmap.md#campaign-mr-boxington-20-shootout)

### KACH-85 · P2 · The cached cc driver probe ignores clang config file contents

- **Area:** C/C++ keying · driver probe
- **Where:** src/probe/cache.rs (probe cache key), src/probe/mod.rs (cached records returned before a fresh probe)
- **Problem:** The `-###` probe cache key covers arguments and environment but not the contents of `--config` files or clang's default config files. Changing a config from `-Xclang -fno-trigraphs` to `-Xclang -ftrigraphs` with unchanged arguments returns the stale frontend tokens. The compiler key hashes explicit driver files separately, but any decision made from the cached tokens can be stale.
- **Recommendation:** Fingerprint every config file the driver loads (explicit and default search locations) in the probe cache key. Regression: probe clang with `--config=flags.cfg -std=c++20 -c unit.cc`, rewrite flags.cfg from `-Xclang -fno-trigraphs` to `-Xclang -ftrigraphs`, probe again through the cache, and assert the resolved tokens equal a fresh uncached probe; this fails on `1998c34`.
- **Fix with:** root-cause
- **Effort:** M

### KACH-93 · P2 · A declared build-script input directory hashes every file in it

- **Area:** Keying · build-script inputs
- **Where:** src/build_script/inputs.rs (`hash_directory` → `FileHasher::hash`), src/cache_key.rs (`GUARD_CONTENT_MAX_BYTES`, the tree guard's cap)
- **Problem:** The workspace tree guard now keys a file past 64 MiB by its identity instead of reading it, but a `cargo:rerun-if-changed=<dir>` declaration is still digested file by file by content, so a package whose build script declares a directory holding a disk image or another huge generated file stalls every compile of that package the way the guard did before CTRS-14. Evidence: ../ctrs CTRS-14, 2026-11-30: with the guard capped, `cargo build -p ctrs-proto` takes 1.8 s and opens nothing under `guest/out`; before it read 1 TiB of `guest/out/data.img`.
- **Recommendation:** Give the declared-input walk the same size cap, or a byte budget per walk, and a regression test that a declared directory holding a large sparse file is not read while a write to it still moves the digest.
- **Fix with:** root-cause
- **Effort:** S

### KACH-94 · P2 · Repeated daemon identity mismatches bypass the compiler cache on Linux and macOS

- **Area:** Daemon startup and compiler handoff
- **Where:** crates/kache-daemon/src/client.rs and crates/kache-daemon/src/peer.rs; Threadripper x86-64 musl compiler wrappers; m1-max macOS arm64 compiler wrappers
- **Problem:** A single-job Stuff release-profile build with the November 9 Rust nightly logged at least 59 daemon handoff warnings and compiled locally. The control socket repeatedly reported peer PID 6541 while startup expected 12363 or 1856. Both 6541 and 12363 were live processes running the same installed kache-engine. The kache 2.0.0-rc.2 frontend SHA-256 was 2b4fe8aaf7f0a1428efdb39d49d8906e156f0eb634960613c000858624ebeb55 and the engine SHA-256 was dcb2a722aceaf5c3ab862a1a4cbf0aad2295b3b1dbe40b0b9ad66eaf5854211e. The cause of the disagreement is unknown. On 2026-12-05 the same mismatch appeared on macOS arm64 (m1-max) during an xsh `cargo dev test macos --ci` build with the same nightly: release 4fa9cb64a488 of kache 2.0.0-rc.2 (frontend SHA-256 abf9ab29d293dedba8d9bc7656713248bce2e25a159b0ba75f01a496ef6314fb, engine SHA-256 756b6312555aa2088b9446efc742917231c7cc29f976d37fc6f21fbbb8b7a636) logged 2,145 handoff warnings in the first ten minutes, 804 of them "daemon did not accept compiler execution after startup" and the rest "control peer refused: peer PID 71588 is not the expected PID 27972", and compiled locally. On 2026-12-12 Threadripper still had ten `kache-engine daemon run` processes on the default cache, started 7 to 12 days earlier from worktrees and scratch directories that no longer existed, all running the deleted engine binary. `daemon.state.json` named 12363 while 6541 held the socket. `kache daemon stop` and `kache init` both failed with the same refusal, so neither could recover. Terminating all ten let a fresh daemon start, after which `kache init` and `kache doctor` passed. Leaked daemons (KACH-83) are one way to reach this state. It recurred between 2026-12-15T22:53Z and 2026-12-17T22:53Z in Codex sessions: on Threadripper 95 handoff warnings in 8 sessions, all "control peer refused: peer PID 14345 is not the expected PID 10980"; on m1-max 13 warnings in 4 sessions, 5 with PID 71588 against 27972 and 8 "daemon did not accept compiler execution after startup". On 2026-12-18 Threadripper again had nine `kache-engine daemon run` processes, the oldest 14 days old and started from repository toolchain and scratch copies of the engine.
- **Recommendation:** Trace which process owns each runtime endpoint and publishes its state during concurrent normal starts in an isolated cache. Preserve peer identity validation. Verify successive ordinary compiler invocations use the same authenticated live daemon and return a cache hit on a repeated compile.
- **Fix with:** root-cause
- **Effort:** M

### KACH-104 · P2 · A stalled daemon delays every wrapper by 18 s before the local fallback

- **Area:** Daemon / wrapper handoff
- **Where:** crates/kache-client/src/frontend.rs, src/main.rs (run_wrapper_mode), crates/kache-ipc/src/execution.rs (PREPARE_TIMEOUT), src/daemon_lifecycle.rs (ensure_outcome)
- **Problem:** On macOS arm64 (m1-max, 2026-12-18) with the daemon stopped by SIGSTOP, `kache rustc -vV` took 18.1 s before compiling locally: the frontend waits 5 s for Ready, the engine repeats the handoff for another 5 s, and `daemon::start` waits about 8 s for the control socket. A build runs hundreds of such invocations, so a wedged daemon reads as a hung build (a 7-crate cargo build had compiled 2 crates after 90 s). Every wait before Commit is bounded and the compile does fall back; the cost is paid again by every invocation. Commit and Accepted have no read deadline.
- **Recommendation:** Pass the frontend's timed-out handoff to the engine so it skips its retry and start wait, and remember an unresponsive daemon for a short window (a marker beside the socket) so later wrappers compile locally at once. Regression: a listener that accepts and never replies; a compile through `kache rustc` finishes within a bound well under the current 18 s.
- **Fix with:** root-cause
- **Effort:** M

### KACH-103 · P2 · Fix the flaky cc cache-outcome integration tests on Linux musl CI

- **Area:** Compiler-cache integration tests
- **Where:** tests/integration_test.rs: test_cc_concurrent_compiles_each_get_the_compilers_object (assertion at line 4290) and test_cc_cache_hit_replays_warning_locations_in_the_receiving_checkout (line 502); test (Linux ARM64 musl) and test (Linux x86_64 musl) CI jobs
- **Problem:** On 2026-12-18 three Linux musl CI runs failed on cache-outcome assertions with no related code change. Main CI run 50223860079 after docs-only PR #300 failed test_cc_cache_hit_replays_warning_locations_in_the_receiving_checkout on x86_64 (expected one cache hit, got zero). Docs-only PR #302 failed test_cc_concurrent_compiles_each_get_the_compilers_object on ARM64 in both attempts of run 50224002093: the outcome list held 7 entries where the test expects 8 (miss, local_hit, local_hit, miss, local_hit, local_hit, local_hit). With main red and a docs-only pull request failing twice, these jobs no longer say whether a change is safe.
- **Recommendation:** Loop each test alone and under CPU load in the pinned Linux musl image until it fails. Record the daemon and wrapper event order for the failing run, and find which compile's outcome is dropped or arrives as a miss. Fix the race in the product or the test's synchronization, not by widening the assertion. Prove it with the loop passing and a forced-delay negative control failing.
- **Fix with:** root-cause
- **Effort:** M

### KACH-22 · P3 · Changed-line mutation testing runs in no gate

- **Area:** Tests
- **Where:** `Makefile:pr`, `Makefile:mutants-diff`, `.github/workflows/ci.yml`
- **Problem:** `make mutants-diff` exists and AGENTS.md relies on it, but no workflow runs it, so surviving mutants in key derivation, publication and restore branches are found only when a developer runs `make pr` with cargo-mutants installed.
- **Recommendation:** Run `make mutants-diff` against the merge base on pull requests that touch Rust, with the pinned cargo-mutants version.
- **Fix with:** none
- **Effort:** S

### KACH-37 · P3 · ExtraInputsSnapshot optional fields are re-asserted Some by eight production expects (was DSLP-91)

- **Area:** Types · extra inputs
- **Where:** src/extra_inputs.rs
- **Problem:** ExtraInputsSnapshot::digest and provider.package.crate_name are Option, while 8 production expect calls re-assert they are Some; the declaration-path list is also duplicated.
- **Recommendation:** Split the type into resolved and unresolved forms so the invariant is carried by the type, and keep one declaration-path list.
- **Fix with:** make-invalid-states-unrepresentable
- **Effort:** M

### KACH-38 · P3 · EventTailer is test-only yet the sole reader of the event-log rotation marker (was DSLP-92)

- **Area:** Dead code · events
- **Where:** src/events.rs:607
- **Problem:** EventTailer exists only for tests but is the only code that reads the rotation marker, so the marker format is specified only by test code inside the production module.
- **Recommendation:** Move EventTailer and its tests to tests/ with the rotation format documented, or remove both if the marker has no consumer.
- **Fix with:** dead-code-archaeology
- **Effort:** S

### KACH-39 · P3 · Launcher build and install paths lack a decisive test (was DSLP-98)

- **Area:** Tests · build
- **Where:** build.rs (link_flags), tests/build_script_launcher_test.rs
- **Problem:** link_flags is untested because build scripts are not test targets, and build_script_launcher_test still passes with a 0-byte embedded launcher.
- **Recommendation:** Move link_flags into launcher/compile.rs with unit tests, and assert the installed launcher bytes equal the embedded ones.
- **Fix with:** test-audit
- **Effort:** S

### KACH-40 · P3 · kache-e2e fixture results treat status and phase names as unchecked strings (was DSLP-104)

- **Area:** Types · kache-e2e results
- **Where:** crates/kache-e2e/src/fixture.rs (FixtureResult.status), crates/kache-e2e/src/result.rs (PhaseResult.status, PhaseResult.phase), compared as literals at about 36 sites in runner.rs, fixture_runner.rs, result.rs, tests/strict_gate.rs and fixture.rs
- **Problem:** status holds a closed set (pass, fail, skip) and PhaseResult.phase holds a name Phase::name() already produces, but both are String compared as literals at about 36 sites, so a misspelled status compiles and matches nothing.
- **Recommendation:** Replace both with a #[non_exhaustive] enum carrying the same wire strings, behind a results.json compatibility decision.
- **Fix with:** make-invalid-states-unrepresentable
- **Effort:** S

### KACH-41 · P3 · The kache-e2e negative-control verdict has no test because it sits beside process::exit (was DSLP-105)

- **Area:** Tests · kache-e2e
- **Where:** crates/kache-e2e/src/fixture_runner.rs (run: the want-pass, passed, verdict and exit-code decision)
- **Problem:** The negative-control verdict (VACUOUS, falsifiable, exit 1) is decided inside fixture_runner::run next to process::exit, so no test reaches it; the assertion surface has no guard.
- **Recommendation:** Extract the decision into a pure function over (want-pass, passed, verdict) and test its truth table, leaving run to map the result to an exit code.
- **Fix with:** test-audit
- **Effort:** S

### KACH-42 · P3 · build_script's second-run settle path has no test (was DSLP-107)

- **Area:** Tests · build script
- **Where:** src/build_script.rs:598-621 (run_cached, InputsChanged branch with reruns_settle)
- **Problem:** reruns_settle and mark_unsettled are unit-tested alone, but the branch that replays after a script rewrote a file it declared is reached by no lib test, because run_cached loads Config, opens the real store and spawns the preserved script.
- **Recommendation:** Add an integration test where a script rewrites a declared file, asserting one rerun and an unsettled: marker on the second failure.
- **Fix with:** test-audit
- **Effort:** M

### KACH-46 · P3 · scheduler pressure ENABLED and set_enabled are test-only and the doc names a removed knob (was DSLP-117)

- **Area:** Dead code · scheduler
- **Where:** src/scheduler/pressure.rs:36 (ENABLED, set_enabled), src/main.rs:1233 (InvocationPressureScope::enter(true)), src/scheduler.rs
- **Problem:** pressure::ENABLED and pressure::set_enabled are only written by tests; production enters pressure through InvocationPressureScope::enter(true). The doc comment still names [cache] scheduler_memory_pressure, a knob removed in c2eca807. Cleaning it up spans main.rs and scheduler.rs, outside the component that found it.
- **Recommendation:** Remove ENABLED and set_enabled in favour of the invocation scope the production path already uses, and drop the stale knob from the doc comment.
- **Fix with:** dead-code-archaeology
- **Effort:** S

### KACH-52 · P3 · 28 test early returns skip silently when a prerequisite is missing (was DSLP-96)

- **Area:** Tests
- **Where:** tests/ (e.g. missing cc, running as root)
- **Problem:** Tests print 'skipping' and return, so a CI host missing cc or running as root passes them without exercising anything.
- **Recommendation:** Route them through a common::skip_unless helper that panics when KACHE_TEST_DENY_SKIPS is set, and set it in CI.
- **Fix with:** test-audit
- **Effort:** S

### KACH-58 · P3 · CLI reference and mutants config drift from the binary (was DSLP-99)

- **Area:** Docs · tests
- **Where:** docs/commands/reference.mdx, .cargo/mutants.toml lines 1-250
- **Problem:** No test compares kache --help with the command reference (it documented a removed completions command), and the mutants.toml header still describes removed TUI exclusions.
- **Recommendation:** Add a test that diffs --help output against the reference, and rewrite the mutants.toml header.
- **Fix with:** single-source-of-truth
- **Effort:** S

### KACH-59 · P3 · CI omits client graph, resource guard and documentation checks (was DSLP-100)

- **Area:** Needs owner · CI
- **Where:** .github/workflows/, Makefile (client-crates-check, test-resource-guard-check), scripts/check-docs.sh
- **Problem:** No workflow runs the client-crates graph, resource-guard self-check, or documentation checks, so regressions detected by those local gates can reach main.
- **Recommendation:** Decide whether to run these checks in the CI workflow.
- **Fix with:** none
- **Effort:** S

### KACH-61 · P3 · Nine scripts/ entry points have no caller in the repository (was DSLP-108)

- **Area:** Needs owner · scripts
- **Where:** scripts/ci-changes.py, scripts/test-ci-changes.py, scripts/ci/resolve-version.sh, scripts/require-ci-green.sh, scripts/ci-monitor.sh, scripts/workspace-members.sh, scripts/check-coverage-scope.sh, scripts/volume-shards-check.py, scripts/test-unavailable-proc-labels.sh
- **Problem:** No workflow, Makefile target, doc or other script names these nine files, so nothing runs them. ci-changes.py and ci/resolve-version.sh decide CI groups (nix, helm, perf-gate) the workflows no longer have and only test-ci-changes.py references them; require-ci-green.sh claims to gate irreversible publishes on CI but nothing calls it; workspace-members.sh is called by no recipe and check-coverage-scope.sh only by it; volume-shards-check.py has no caller; test-unavailable-proc-labels.sh selects a live Rust test but has no target. Most implement release or CI policy, so removal is an owner decision.
- **Recommendation:** Owner decision per script: retire the ones whose policy is gone, and wire the ones still meant to run (volume-shards-check.py, test-unavailable-proc-labels.sh) into a Makefile target or workflow.
- **Fix with:** dead-code-archaeology
- **Effort:** M

### KACH-62 · P3 · init printing 'Login service: configured (<path>)' has no test (was DSLP-113)

- **Area:** Tests · CLI init
- **Where:** src/cli.rs (init login-service line, src/cli.rs:6212); tests/cli_commands_test.rs:2299 onward (Linux-only fake-systemd runs assert the install, skip and update lines only)
- **Problem:** The installed-and-current service branch that prints 'Login service: configured (<path>)' is unasserted: the existing service tests are Linux-only fake-systemd runs that check the install, skip and update lines, so this line is provable on neither macOS nor the existing Linux fake.
- **Recommendation:** Extend the fake-systemd service fixture to an already-configured, current service and assert the configured line.
- **Fix with:** test-audit
- **Effort:** S

### KACH-63 · P3 · Linux CRT driver probes carry 144 uncovered lines that macOS cannot exercise (was DSLP-121)

- **Area:** Tests · cache key
- **Where:** src/cache_key.rs (record_crt_placement_memo, crt_placement_memo_for, probe_files_with_hash, print_file_name_for, probe_linux_crt_objects_memoized_for, place_linux_crt_objects, driver_search_dirs_for, driver_library_search_dirs_for)
- **Problem:** 144 production lines of the Linux host CRT/libc identity probes are unreachable on the macOS host that measured coverage, and the record could not confirm that a Linux CI cell covers them rather than assuming it does.
- **Recommendation:** Run the instrumented suite in a Linux cell and record the probe coverage; add a focused test for any probe still uncovered there.
- **Fix with:** test-audit
- **Effort:** S

### KACH-64 · P3 · Four Python test suites under scripts/ run in no CI job or make target (was DSLP-122)

- **Area:** Needs owner · CI
- **Where:** scripts/test-ci-changes.py, scripts/test-crates-io.py, scripts/test-mutation-diff.py, scripts/test-version-consistency.py
- **Problem:** No .github/workflows job and no Makefile target runs these four suites, so a regression in ci-changes.py, crates-io.py publish ordering, mutation-diff.py or check-version-consistency.sh reaches main untested. Their local cost is under 3 s each except test-mutation-diff.py at 34 to 78 s.
- **Recommendation:** Owner decision on CI: add a workflow job (or a make target wired into one) that runs the four suites.
- **Fix with:** none
- **Effort:** S

### KACH-66 · P3 · Verify ownership of a pre-existing fallback cache directory

- **Area:** Cache directory security
- **Where:** crates/kache-config/src/config.rs:1349, crates/kache-fs/src/home.rs:32
- **Problem:** If neither an environment nor passwd home is available, the default cache falls back to /tmp/kache. The behavior when that directory already belongs to a different user was not verified; a shared or attacker-controlled cache could affect stored artifacts.
- **Recommendation:** Exercise the fallback with a pre-existing directory owned by another account and require safe ownership and symlink handling or a private per-user fallback.
- **Fix with:** security
- **Effort:** M

### KACH-75 · P3 · Consolidate unsafe process-liveness probes in integration tests

- **Area:** Tests and process handling
- **Where:** tests/unknown_compiler_probe_test.rs:20, tests/engine_bootstrap_test.rs:416
- **Problem:** Two test files independently call libc::kill with signal zero to check process liveness, and the unsafe blocks lack a safety explanation.
- **Recommendation:** Share a process-liveness helper with a documented safety invariant and preserve both test cases.
- **Fix with:** lifecycle-concurrency
- **Effort:** S

### KACH-76 · P3 · Remove fallible unwraps from end-to-end harness code

- **Area:** End-to-end harness
- **Where:** crates/kache-e2e/src/cc_bench/mod.rs, crates/kache-e2e/src/cc_oracle/gcov.rs, crates/kache-e2e/src/bench_profile.rs, crates/kache-e2e/src/bench_runner.rs
- **Problem:** Production unwrap and expect calls in benchmark and oracle paths can abort the harness rather than report an error, and block crate-wide checks for these operations.
- **Recommendation:** Check each call's invariant, propagate recoverable failures, and adopt the applicable lint when the paths are covered.
- **Fix with:** error-model
- **Effort:** M

### KACH-83 · P3 · A workspace test leaks the installed kache-engine daemon with the test's cache dir

- **Area:** Tests · daemon lifecycle
- **Where:** a test that self-spawns `kache-engine daemon run` (`KACHE_SELF_SPAWN=daemon`); src/platform.rs resolves the engine
- **Problem:** After `TMPDIR=$PWD/.work/tmp KACHE_CACHE_DIR=$PWD/.work/tmp/ambient-cache make check` on 2026-11-28, `~/.cargo/bin/kache-engine daemon run` (the installed engine, not the build under test) survived the run, reparented to init, with the test's KACHE_CACHE_DIR and TMPDIR, and kept recreating `daemon.state.json` and `index.db` in the deleted checkout. Tests can exercise the installed binary instead of the one being tested, and leaked daemons hold test state.
- **Recommendation:** Find the spawning test; make it resolve the engine under test and reap the daemon on every exit path. Assert that no daemon whose environment carries the test cache dir survives the suite.
- **Fix with:** root-cause
- **Effort:** S

### KACH-86 · P3 · Rust dylib and proc-macro links do not key the linker

- **Area:** Rust keying · native links
- **Where:** src/cache_key.rs `fold_generic_linker_identity` (gated on `is_executable_output`)
- **Problem:** Linker identity, and since CBC-08 the bytes of a shebang wrapper linker, are folded only for executable outputs. A proc-macro or dylib link runs the same linker, so a linker change does not change its key.
- **Recommendation:** Gate linker identity on whether the unit invokes the linker (`invokes_linker`), with a test that a linker change misses for a proc-macro.
- **Fix with:** none
- **Effort:** S

### KACH-87 · P3 · make build in the CI builder image fails: musl-cargo rejects MUSL_BUILD_MODE=dev

- **Area:** build
- **Where:** Makefile build target; CI builder image musl-cargo
- **Problem:** Found by the ctrs owner-project trial (ctrs tests/client/trial, run 5d65999), identically on Docker Engine 29.5.2 and ctrs: inside the CI builder image, make build passes MUSL_BUILD_MODE=dev, which the image musl-cargo rejects, so make exits 2. The direct musl-cargo build in the same image succeeds.
- **Recommendation:** Use a build mode the image musl-cargo accepts, or teach musl-cargo dev mode; add the make build step to the image smoke test.
- **Fix with:** root-cause
- **Effort:** S

### KACH-88 · P3 · Terminal version output omits the owned maintainer footer

- **Area:** Owned-tool CLI
- **Where:** `src/cli_args.rs`; `tests/owned_help_test.rs`; `3e9bb2bbbf2f`; https://github.com/joshuarli/usr/blob/d90ae42ca55055ff4a665b861168ac77ee87feb9/dotfiles/base/.agents/standards/design-cli.md#owned-tools
- **Problem:** The provenance-verified macOS installation returned success for `kache --version`, `kache-engine --version` with stdout on a pseudoterminal. Its version response lacked the exact owned maintainer line. The redirected response also had no footer. Terminal version output is a support discovery path.
- **Recommendation:** Implement both `--version` and the `version` subcommand. Show the same maintainer footer once in both terminal responses. Preserve the existing redirected and structured version formats. Keep `-v` as an alias only where it already means version, and preserve verbose or other meanings elsewhere. Test both required forms on a PTY and under capture.
- **Fix with:** none
- **Effort:** S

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

### KACH-98 · P3 · A build-directory hold test fails intermittently under the full library suite

- **Area:** Tests · target GC
- **Where:** src/target_gc/state.rs:520 (a_command_that_holds_its_build_directory_keeps_collectors_out_of_every_profile_in_it)
- **Problem:** One of seven full library-suite runs on macOS arm64 (RUST_TEST_THREADS=6, busy host, 2026-12-14) failed `hold_in_use(&build_dir, Duration::ZERO, || false).unwrap().is_some()`. Six further full runs, three on origin/main 2a10d88, and three filtered runs passed. The cause is not established; a lock descriptor inherited by a concurrently forked test child is a candidate.
- **Recommendation:** Reproduce by running the library suite in a loop, find what still holds the lock at the failing acquisition, and fix the ownership rather than lengthening the wait. Acceptance: 100 consecutive filtered-under-load runs pass.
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

### KACH-102 · P3 · Fix the flaky scheduler::tests::dropping_a_permit_wakes_the_waiter

- **Area:** Scheduler tests
- **Where:** scheduler::tests::dropping_a_permit_wakes_the_waiter (test (Linux x86_64 musl) CI job)
- **Problem:** The test failed on CI run 50206451332 for docs-only PR #300 (2026-12-18) and passed on the rerun with no code change, so a pull request touching only TODO.md cost a full Linux test rerun.
- **Recommendation:** Reproduce by looping the single test under load on Linux musl (for example `cargo test --lib scheduler::tests::dropping_a_permit_wakes_the_waiter` repeated 500 times beside a CPU hog), find the timing assumption in the wake path or the test's wait, and replace any fixed sleep or deadline with an explicit wake signal. Prove it with the loop passing and a forced-delay negative control failing.
- **Fix with:** root-cause
- **Effort:** S

### KACH-35 · P4 · No read-only store mode for shared or CI caches

- **Area:** Store
- **Where:** crates/kache-config/src/config.rs (no read-only setting); store writes in src/wrapper.rs (cc publish and daemon handoff), src/daemon_publish.rs, the rustc store path, preprocess memo and probe-record writes, and access-time updates on hits; inventory row cc-rel-readonly-disabled
- **Problem:** Kache can be disabled (KACHE_DISABLED) but cannot use a store read-only: a CI job or a shared cache that should restore but never write has no supported mode, and the inventory row for read-only behaviour has nothing to exercise.
- **Recommendation:** Add a read-only setting that restores hits, skips publication and leaves the store untouched, and cover it with an oracle case that asserts misses compile and nothing is stored.
- **Fix with:** none
- **Effort:** M

### KACH-36 · P4 · Reject symlinked artifacts when importing downloaded entries (was DSLP-90)

- **Area:** Store imports
- **Where:** crates/kache-store/src/store.rs:3252, crates/kache-store/src/store.rs:3457
- **Problem:** Downloaded entry validation follows symlinks while checking and hashing artifacts, then can move the link into the blob store and change permissions on its target. The path currently has no production caller but is exposed by the published store library.
- **Recommendation:** Decide whether to remove the unused import path or harden it against symlinks and replacement races before using it with remote data; cover the outside-file permission and mutable-blob cases.
- **Fix with:** os-boundaries
- **Effort:** S

### KACH-43 · P4 · bench/short.py samples.json timestamps have no in-repo reader (was DSLP-109)

- **Area:** Dead code · bench
- **Where:** scripts/bench/short.py and scripts/bench-contention.py:1198 (SampleRecord started_monotonic_s, ended_monotonic_s)
- **Problem:** started_monotonic_s and ended_monotonic_s are written into samples.json but no reader in the repository consumes them, so whether they are an external contract or dead weight is unknown.
- **Recommendation:** Confirm whether the persisted samples are read outside the repository; if not, drop the two fields from SampleRecord.
- **Fix with:** dead-code-archaeology
- **Effort:** S

### KACH-44 · P4 · Published kache-store methods and link helpers have no production caller (was DSLP-110)

- **Area:** Needs owner · kache-store
- **Where:** crates/kache-store/src/store.rs (blobs_at_least, keys_for_crates, wait_for_committed_with_timeout, reconcile_blob_index, import_verified_restored_entries), crates/kache-store/src/link.rs:1387 (rebase_depinfo_content), crates/kache-store/src/link.rs:104 (set_shared_hardlink_restores),
- **Problem:** Five Store methods and two link.rs functions are called only from the crate's own tests; no production code, doc or other crate references them. kache-store is published, so none was removed. import_verified_restored_entries is the remote-storage import AGENTS.md defers, and [cache] shared_hardlink_restores is applied through the invocation scope rather than by calling set_shared_hardlink_restores.
- **Recommendation:** Confirm whether an out-of-tree consumer uses any of the seven; if not, delete them with their tests, keeping import_verified_restored_entries until remote storage returns.
- **Fix with:** dead-code-archaeology
- **Effort:** S

### KACH-45 · P4 · cache_key test module serializes on one lock and 27 tests can pass without asserting (was DSLP-114)

- **Area:** Tests · cache key
- **Where:** src/cache_key/tests.rs (25 tests return when rustc is missing, 2 when the cache directory is unwritable; 126 tests share key_test_lock)
- **Problem:** 126 tests take the process-wide key_test_lock to mutate environment variables, making the module effectively serial (47 to 56 s of test time). Separately, 25 tests start with 'if !rustc_available() { return; }' and 2 return after 'skipping: <dir> is not writable', so they pass without asserting in an environment that lacks the prerequisite.
- **Recommendation:** Inject the environment through KeyEnv and InvocationEnv (already used by the newer tests) so the module can run in parallel, and turn the rustc-missing returns into assertions since cargo test guarantees rustc on PATH.
- **Fix with:** test-audit
- **Effort:** M

### KACH-47 · P4 · The input-race suppression truth table restates the production expression (was DSLP-118)

- **Area:** Tests · wrapper
- **Where:** src/wrapper.rs (should_skip_cache_store_for_input_race), src/wrapper/tests.rs (input_race_store_suppression_truth_table)
- **Problem:** The truth table copies the production expression instead of listing expected results for the sixteen combinations, so it can catch operator faults but not a wrong specification.
- **Recommendation:** Replace the expression-shaped assertion with explicit expected results for all sixteen combinations.
- **Fix with:** test-audit
- **Effort:** S

### KACH-48 · P4 · default_cache_executables is pinned only by scripts/check-docs.sh text, and its unit test compares against cfg! (was DSLP-123)

- **Area:** Tests · kache-config
- **Where:** crates/kache-config/src/config/tests.rs:95 (default_cache_executables compares against cfg!), crates/kache-config/src/config.rs:1315, scripts/check-docs.sh:88 (pins the literal body)
- **Problem:** The unit test asserts default_cache_executables() equals a cfg! expression that restates the same condition, so it cannot catch a flipped body. The only real pin is check-docs.sh's literal-body text match, which nothing in CI runs.
- **Recommendation:** Assert the literal expected value in the unit test instead of a cfg! expression, so the body is pinned where the test actually runs.
- **Fix with:** test-audit
- **Effort:** S

### KACH-49 · P4 · Surface failed toolchain and Cargo config copies in fixture worktrees (was DSLP-103)

- **Area:** End-to-end fixtures
- **Where:** crates/kache-e2e/src/source.rs:41
- **Problem:** Fixture relocation ignores errors copying the toolchain pin and the nearest Cargo configuration, so a failed copy can run a build without the intended toolchain or registry configuration.
- **Recommendation:** Propagate copy and directory creation errors when a pin or configuration exists, and test the failed-copy behavior.
- **Fix with:** error-model
- **Effort:** S

### KACH-54 · P4 · Support-crate public items have no reference outside the repository (was DSLP-112)

- **Area:** Needs owner · support crates
- **Where:** crates/kache-protocol/src/fallback.rs:24 (Attempt::terminal_code), crates/kache-protocol/src/prediction.rs:22 (SharedPrediction, PlainRow), crates/kache-core/src/time.rs:506 (Parts::month_day_clock), crates/kache-core/src/time.rs:245 (UtcTime::format_sqlite), crates/kache-protocol/src/execution/process.rs:32 (Stdio::QUIET)
- **Problem:** Each of these five public items has no reference anywhere in the tree beyond its definition (format_sqlite only from a cli test, Stdio::QUIET only from a kache-ipc test). Every crate here is published, and SharedPrediction sits in a wire type module where removal could break a remote reader, so none was deleted.
- **Recommendation:** Confirm whether an out-of-tree consumer uses any of them; if not, delete the unused ones and keep SharedPrediction only if a remote reader needs it.
- **Fix with:** dead-code-archaeology
- **Effort:** S

### KACH-55 · P4 · kache-protocol's Request::PublishCc has no unit test (was DSLP-116)

- **Area:** Tests · protocol
- **Where:** crates/kache-protocol (Request::PublishCc, the one Request variant not constructed in only_build_requests_keep_the_machine_busy_and_only_some_declare_a_release)
- **Problem:** The per-variant busy-ness and client-release table test covers every Request variant except PublishCc, which needs a BuildEvent to construct, so it stays covered only through the daemon.
- **Recommendation:** Construct a BuildEvent fixture and add PublishCc to the table test.
- **Fix with:** test-audit
- **Effort:** S

### KACH-56 · P4 · kache-ipc defines invalid and unknown identically in two modules (was DSLP-120)

- **Area:** Dead code · kache-ipc
- **Where:** crates/kache-ipc/src/execution/unix_client.rs and crates/kache-ipc/src/execution/workspace.rs (invalid, unknown)
- **Problem:** The two helper functions are defined identically in both modules; the duplication was noted for the parent and not changed.
- **Recommendation:** Hoist the two helpers into one shared module and import them in both files.
- **Fix with:** dead-code-archaeology
- **Effort:** S

### KACH-65 · P4 · The elapsed-millis cast idiom repeats 42 times across the wrapper and neighbours (was DSLP-119)

- **Area:** Types · duration casts
- **Where:** src/wrapper.rs (42 elapsed().as_millis() as u64 and Duration conversions), src/cli.rs, src/daemon.rs, src/build_script.rs, src/wrapper/hit.rs:28 and rustc_hit.rs:49
- **Problem:** The wrapper and neighboring modules repeatedly narrow elapsed milliseconds to u64 for telemetry. A shared conversion could express the intended range policy consistently.
- **Recommendation:** Add one Duration-to-milliseconds helper in a shared module and route the 42 sites through it, so the lint can be adopted once.
- **Fix with:** make-invalid-states-unrepresentable
- **Effort:** S

### KACH-67 · P4 · kache-config's file-write feature, EnvOverrides and FileConfig writers have no consumer in the tree (was DSLP-102)

- **Area:** Needs owner · kache-config
- **Where:** crates/kache-config/src/config.rs (update_file_config_at, save_file_config_to, EnvOverrides, load_raw_file_config_from, user_bypass_reason, cache_dir_for_path, user_config_path, host_config_path_for, config_file_fingerprint, volume_store_for, DEFAULT_* constants)
- **Problem:** kache-config is publishable and no workspace caller uses the file-write surface (Config::update_file_config_at, Config::save_file_config_to) or EnvOverrides; several public items have no reference anywhere in the tree (Config::cache_dir_for_path, DEFAULT_DAEMON_IDLE_TIMEOUT_SECS, DEFAULT_GC_MAX_AGE_HOURS, DEFAULT_MIN_STORE_COMPILE_MS), and the unused set looks like the remains of a config editor. Deleting them is a decision about supported API, not a dead-code cut.
- **Recommendation:** Decide whether file-write, EnvOverrides and the FileConfig writers are supported API; if they are not, delete them with their tests in one commit.
- **Fix with:** dead-code-archaeology
- **Effort:** M

### KACH-68 · P4 · store.rs sign and truncation casts are mostly behind .max(0) but not fully audited (was DSLP-111)

- **Area:** Types · kache-store
- **Where:** crates/kache-store/src/store.rs (cast_sign_loss 20 hits, cast_possible_truncation 8 hits; guarded at 5266, 5752, 5842, 5875-5878, 6336, 6338)
- **Problem:** Most of the 28 casts are i64-to-u64 behind .max(0), but the remaining unguarded ones were filed rather than changed because no witness shows a defect.
- **Recommendation:** Audit each unguarded cast in store.rs against its invariant and either add the missing guard or record why it cannot underflow.
- **Fix with:** make-invalid-states-unrepresentable
- **Effort:** S

### KACH-69 · P4 · Redundant clones in the cache-key and build-script hot paths (was DSLP-115)

- **Area:** Dead code · clones
- **Where:** src/cache_key.rs (path.clone() in workspace_tree_digest, resolved.clone() in the cc input lookup), src/build_script.rs:536 (options.clone() before Store::open_with_options)
- **Problem:** Three clones are the last use of their value, so clippy::redundant_clone fires and each is a needless allocation on a key or build-script path. They were left because dropping a clone is not a type, defect or dead-code change.
- **Recommendation:** Drop the three clones and keep clippy::redundant_clone at warn over the crate.
- **Fix with:** dead-code-archaeology
- **Effort:** S

### KACH-70 · P4 · Narrow leftover visibility and remove redundant helpers (was DSLP-94)

- **Area:** Types · dead code
- **Where:** src/extra_inputs.rs, src/daemon_execution.rs, src/daemon.rs, src/incremental_policy.rs, src/main.rs, src/config.rs
- **Problem:** Several src modules expose items beyond their callers, six test-only helpers live outside the tests module, a pure truth-table test is Linux-gated, three clones appear redundant, and config_path_lock is exported at two paths.
- **Recommendation:** Verify callers, narrow visibility, move test-only helpers, run the pure test on all supported hosts, remove redundant clones, and choose one config_path_lock export.
- **Fix with:** none
- **Effort:** S

### KACH-71 · P4 · Resolve config, fixture and filesystem typing and test gaps (was DSLP-103)

- **Area:** Types · dead code
- **Where:** crates/kache-config/src/config.rs, crates/kache-config/src/invocation.rs, crates/kache-e2e/src/lib.rs, crates/kache-e2e/src/result.rs, crates/kache-e2e/src/cc_oracle/, crates/kache-e2e/src/bin/, crates/kache-fs/src/
- **Problem:** Config helpers accept Result<FileConfig> but discard errors reported separately, two doc comments appear misplaced, and an absolute-cwd check is redundant. The end-to-end harness has identity and unused helpers, wildcard oracle matches, string errors, and untested wrapper binaries. Filesystem code retains an identity path helper, an unexported returned type, unnamed extent flags, a type named Clone, unsafe operations without safety explanations, untested passwd and XDG fallbacks, and six public methods without known consumers: DirSizing::is_partial, DirSizing::shared_ratio, FileSizing::frees_nothing, VolumeUsage::used_ratio, CloneSketch::shares_with and InodeLedger::distinct_inodes. A directory sorting mutation is observable on ext4 but not APFS.
- **Recommendation:** Check callers and invariants before narrowing config types or deleting identity helpers; make oracle matches exhaustive, review error types and binary coverage, clarify filesystem names and safety invariants, test home resolution, and determine whether the public methods have external consumers.
- **Fix with:** make-invalid-states-unrepresentable
- **Effort:** L

### KACH-72 · P4 · Narrow visibility and cover compiler-probe skips (was DSLP-124)

- **Area:** Types · dead code
- **Where:** src/cache_key.rs and src/compiler/* (unreachable_pub: 25 in cache_key.rs, 81 in the compiler files, 24 in cli.rs), src/compiler/cc/tests.rs:830 (recognizes_unknown_wrapper_via_probe returns when no C compiler is installed), src/cli.rs:603 (machine.clone() at its last use), src/cli.rs:684 (render_stats is a #[cfg(test)] helper with three consumers)
- **Problem:** Several cache-key, compiler and CLI items are public within private modules. recognizes_unknown_wrapper_via_probe silently returns when no C compiler is installed, and a CLI value appears to be cloned at its last use.
- **Recommendation:** Adopt unreachable_pub once across src/ and narrow the flagged items to pub(crate); route the no-compiler skip through the common::skip_unless helper or assert the expected refusal; drop the last-use clone in cli.rs.
- **Fix with:** test-audit
- **Effort:** S

### KACH-73 · P4 · Resolve unused cross configuration and empty default feature (was DSLP-101)

- **Area:** Build configuration
- **Where:** Cross.toml, Cargo.toml [features]
- **Problem:** The cross configuration has no repository caller and the root package declares an empty default feature. External consumers of the configuration and published feature contract are unknown.
- **Recommendation:** Confirm external consumers before removing either unused configuration.
- **Fix with:** dead-code-archaeology
- **Effort:** S

### KACH-90 · P4 · A hit served by killing rustc can leave its temp directories in a legacy-layout deps/

- **Area:** compile · Cargo build-directory GC
- **Where:** `UnitTempDirs` in `src/compile.rs` (removes them only in a per-unit out dir); `src/target_gc/collect.rs` (no sweep)
- **Problem:** When kache stops rustc on a hit, rustc may already have made `rmeta??????/`, `rustc??????/` or `.tmp??????.temp-archive/` beside its outputs. Kache removes those only in Cargo's per-unit out dir (Cargo 1.100 and later), where no other rustc runs while the unit does. In the legacy layout units share `<profile>/deps`, nothing on disk ties a temp directory to the rustc that made it, and one made during the stopped compile can belong to another unit's live rustc, which fails if it is removed while it writes metadata. So kache leaves them, as stray disk use until `cargo clean`.
- **Recommendation:** Remove rustc temp directories from legacy `deps/` only where no rustc can be live, such as the cargo shim's collection after the build under Cargo's build-directory lock. Regression: stop a fake rustc that made `rmetaXXXXXX/` in a legacy `deps/`, run the collection that follows the build, and assert the directory is gone.
- **Fix with:** architect
- **Effort:** S

### KACH-100 · P4 · KACHE_CC_PATH_NORMALIZE=0 stops reuse across build directories even for relative paths

- **Area:** C/C++ keying, path normalization
- **Where:** src/compiler/cc.rs (cc_direct_inputs_digest, parse_preprocess_dependencies)
- **Problem:** With KACHE_CC_PATH_NORMALIZE=0 the read-set digest names each input by the dependency path joined to the working directory, so a compile with only relative paths gets a new key in every output directory: 2,032 of 2,032 Chromium units recompiled where the default hit all of them. The documented cost of the setting is no sharing across machines. assumed priority.
- **Recommendation:** Name read-set inputs by the spelling the compiler reported when no prefix map applies and the compile embeds no working directory, or document that the setting disables reuse between build directories.
- **Fix with:** none
- **Effort:** S

