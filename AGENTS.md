# Agent notes

Read the [Kache Charter](docs/charter.md) before design or priority decisions.

`make check` is the pre-PR verification gate.

User docs are the `docs/*.mdx` pages that README.md indexes; `scripts/check-docs.sh` validates them.

## Releasing

Every main commit whose `ci` and `lint` runs both passed is released automatically as `release-<sha>`
by `.github/workflows/release.yml`, unless its tree differs from the newest published release only in
paths that `scripts/ci/changed-paths.txt` marks `-` (no job builds them), with that exact commit as the release commit even after main has
moved on. The workflow has no manual step: Buildlib's `release-gate` decides, the Linux archives publish
first, and a later job adds the Darwin archives and the completed `SHA256SUMS` to the same release, failing
if the Linux checksums changed. A Darwin failure leaves the Linux release in place; rerun the failed jobs of
that run to add the Darwin archives. `gh workflow run release.yml` on `main` is the exception path for the
head of main when its release did not start automatically; it needs the same passing `ci` and `lint`
runs and every other run of that commit passing too. Do not tag releases by hand.

## Verification

`make clean` removes this checkout’s build output in `./target`. It refuses symlinks and ordinary files at those paths.

- Edit (config): `cargo test -p kache-config --all-features --lib NAME`; seconds including incremental build.
- Change (config component): `cargo test -p kache-config --all-features`; 117 tests, 0.05s execution / 1.73s total
  on Linux x86_64, capped to 4 of 8 CPUs. Explicit invocation snapshots and private temp files; no live-env tests added.
- Change (consumers): `make check` is the pre-PR gate: lint, client graph, resource guard, documentation checks, script tests, workspace tests.
  Verify both system `TMPDIR` and checkout-local `TMPDIR` with `KACHE_CACHE_DIR` exported.
- Scenario: PR CI runs workspace `make test` (`ci.yml`, Linux musl and macOS), `make lint` (`lint.yml`), and e2e/oracles.
  macOS jobs run only while the repository variable `KACHE_MACOS_CI` is not `off`
  (`gh variable set KACHE_MACOS_CI --body on` re-enables them); each macOS negative control is its own job.
  `make test` runs every test binary (`--no-fail-fast`). The oracle fails a case whose compiler, ccache or kache
  invocation runs past 300 s instead of stalling the run.
- Skipped prerequisites: an integration test that needs a tool routes its early return through `common::skip_unless`, which fails the test when `KACHE_TEST_DENY_SKIPS` is set; both CI test jobs set it. Root-only and host-limit skips use `common::skip_if_host_limit` and stay skips (the macOS job, which is not root, proves the mode-bit tests).
- CI shards: the musl tests run as three jobs split by `scripts/ci/test-shard.sh` on the per-binary times in
  `scripts/ci/test-shard-weights.txt`; refresh the weights from a recent run when a shard drifts, and
  `scripts/ci/test-shard.sh check 3` proves the split runs every test once. Measured on a warm run (ci run 50491980103): the slowest musl test shard took 397 s, with 41 to 60 s of setup (checkout, toolchain, cache, image restore and load). The oracle runs as four shards per
  cell of concurrent lanes (`make cc-oracle-shard`, `scripts/cc-oracle-lanes.sh`), each with one toolchain; the
  shard lists in `ci.yml` must together hold the cohort once and every negative control once per toolchain. A pull
  request runs the x86_64 musl cell, which has every case and control. A push to main runs the ARM64 and glibc cells too.
- CI builds the Linux image once: the `changes` job looks up the `kache-builder-TARGET-HASH` cache entry of each architecture (HASH is of the `Dockerfile` and `rust-toolchain.toml`; `scripts/ci/image.sh` is the only place the key is computed, proved by `scripts/ci/test-image.sh`). Only a missing entry starts the `image` job, which builds it and saves a `docker save` tarball; every musl job restores and `docker load`s that entry. An entry that cache eviction removed since the lookup makes the job warn with the key and build the image itself (`image.sh load`, covered by `test-image.sh`). A push to main fills a missing entry even when it reuses a pull request run. A job that loads the image must need `image` and run when it succeeded or was skipped (`scripts/ci/test-ci-jobs.sh`).
- CI builds once: the `build (Linux ARCH musl|glibc)` jobs run `make release-bins` and upload kache, kache-engine and the
  kache-e2e binaries; the e2e and oracle jobs download them and run the `*-run` goals (`e2e-run`,
  `e2e-negative-control-run`, `cc-oracle-shard-run`), which build nothing. The musl e2e job runs the negative control
  after the e2e. A push to main whose tree a pull request run of `ci.yml` already passed, or whose `ci result` passed while other jobs still run, skips the tests, the e2e and the x86_64 musl oracle
  (`scripts/ci/reuse.sh`, proved by `scripts/ci/test-reuse.sh`); any other push runs in full. macOS jobs are not reused.
- The [Freight](https://github.com/laputa-systems/freight) trial pins `FREIGHT_REF` in `ci.yml`. It runs on pushes to main and on dispatch, not on pull requests. On each musl architecture the same runner and image time Cargo and Freight after fetching inputs. Freight must match Cargo's unit graphs and build with Cargo removed. An untimed replay from each original target snapshot counts Cargo artifacts and Freight compiler commands, scripts and reused tasks separately. Run `sh ../../.work/freight/bootstrap/xsht test freight_units_test.xsh` from `scripts/ci` with the pinned checkout to test `freight_units.xsh`. The local `xsht-config.ini` limits discovery to that directory.
- After the musl oracle, Freight binaries run e2e, GCC and Clang checks with negative controls. The e2e summary also checks static linkage and reports binary differences, paired times and cache matches. Separate runner step times and unequal cache states cannot qualify adoption. Inspect individual jobs because `continue-on-error` and `ci result` exclude trial failures. Cancellation can still fail the run. Cargo stays in production until the owner accepts five comparable ordinary changes, performance parity, cancellation and reproducibility evidence.
- Run `gh workflow run ci.yml --ref BRANCH` for a paired musl qualification at the selected branch tip. Confirm the run's head SHA before using it. Dispatch skips tree reuse and unrelated jobs, requires both exact cache hits, matching compiler crate lists and script counts, and fails the workflow on Freight errors. Verify both architectures and every oracle in the run. A replay never adds an ordinary change to the adoption gate.
- Freight cache: like the Cargo build job, the Freight job starts from the dependencies that main compiled. The entry (`freight-` with the builder image's key, `FREIGHT_REF` and the hash of `Cargo.lock`) holds `target` without the workspace's own units, and the unpacked crates, whose file times decide whether a unit is current. Only a push to main writes it, so the first run after a change of the lockfile or of `FREIGHT_REF` finds an older entry or none. The summary says what a build started from.
- CI caches are written only from `main`: every `swatinem/rust-cache` step sets `save-if` to `refs/heads/main`, so pull request runs restore main's cache without saving. The buildx gha cache (`kache-TARGET` scope) is written only by `release.yml` with `mode=min` (the final image's layers, all that CI's `cache-from` needs); `ci.yml` only reads it.
- CI path filter: both workflows keep the `pull_request` and `push` triggers unrestricted (a trigger `paths:` filter leaves a required check unreported) and decide inside the run. buildlib's `ci-filter` action (`mode: changes`) maps a pull request's changed paths (its merge commit against the base it merged into) to job groups from the one table `scripts/ci/changed-paths.txt`; the first matching rule wins and a path no rule names runs every group. `ci.yml`'s `changes` job gates every build, test, e2e and oracle job on the `code` group, and `ci result` (`ci-filter`, `mode: aggregate`, every job skippable) always runs and passes only when every job succeeded or was skipped, so it is the one check to require. `lint.yml` gates its Rust steps (`make lint`, `client-crates-check`, `test-resource-guard-check`) the same way and always runs `docs-check` and `test-scripts`. Workflows, `scripts/` (the table included), manifests, `Cargo.lock`, the toolchain pin, the `Dockerfile` and the `Makefile` run everything, as do `docs/commands/` and `crates/kache-daemon/README.md`, which Rust includes. A push to main is diffed against the tip it replaced when that tip is its first parent, as a merged pull request or a single commit lands, and that tip's push run of the same workflow passed, so a docs-only merge skips the groups too without hiding a red main; a push of several commits, a force-push, or a tip whose run failed, is still running or cannot be looked up runs everything (or reuses a pull request run as above). buildlib's tests prove the mapping and the aggregator; `scripts/ci/test-table.sh` runs the action's `paths` mode (its `entry` output, `CI_FILTER`; skipped outside CI when unset) against the real table; `scripts/ci/test-ci-jobs.sh` proves that `ci result` waits for every other `ci.yml` job and that each gates on the filter; a new `ci.yml` job must join the `needs` of `result` and gate on `needs.changes.outputs.code`.
- CI gates: `lint.yml` runs `make lint`, `client-crates-check`, `test-resource-guard-check`, `docs-check` and `test-scripts`; `scripts/ci/test-gates.sh` (in `test-scripts`) fails when a goal of `make check` runs in no workflow, a test script runs in no make target or workflow, or a script has no caller. `scripts/ci/test-musl-modes.sh` proves every `MUSL_BUILD_MODE` the Makefile passes is one the builder image's `musl-cargo` accepts. `tests/cli_reference_test.rs` holds `docs/commands/reference.mdx` to `kache --json --help`, and `scripts/check-mutants-config.sh` holds `.cargo/mutants.toml` to the source.
- Niceforge: `.niceforge/workflows/lint.yml` runs the `lint.yml` gates (`make lint`, `client-crates-check`, `test-resource-guard-check`, `docs-check`, `test-scripts`) on a Niceforge runner, a linux/arm64 Debian VM, beside the unchanged GitHub workflows, with `checkpoints: job-end`. `.niceforge/toolchain` installs rustup-init 1.29.1 by digest and the toolchain from `rust-toolchain.toml`, and caches it with the registry as one archive keyed by `rust-toolchain.toml` and `Cargo.lock`. The sealed checkout has no `.git`, so `.niceforge/git-index` commits the sealed files to a fresh repository before `test-scripts`, and `test-table.sh` skips because the guest has no `CI_FILTER` (`CI` is unset for that step). `make test` is not ported: GitHub runs it only in the Alpine musl `kache-builder` image, which needs Docker, and on the guest's Debian glibc seven targets fail (no clang under `KACHE_TEST_DENY_SKIPS`, glibc's `libc.so` linker script, daemon handoff fixtures). The e2e, oracle and macOS jobs need Docker or macOS. The workflows are proved on a Niceforge instance, not by `make test`.
- Volume shards: the e2e glibc jobs run `make volume-shards-run` (plain directories). The bind-mount form needs root: `python3 scripts/volume-shards-check.py ./target/release/kache`.
- Full: performance/project/oracle campaigns and `make pr` are manual/on request; not run in the config tests slice.
- CLI flags and exit codes: `tests/cli_commands_test.rs` (`argument_errors_exit_two`); wrapper invocation:
  `tests/integration_test.rs` (`test_wrapper_hello_world`, `test_rust_restored_outputs_allow_build_without_wrapper`).
- Cache key (a wrong hit silently serves a stale artifact): `tests/cache_key_underkeying_test.rs`, `src/cache_key/tests.rs`.
- On-disk store format, integrity, concurrent writers: `crates/kache-store/src/store/tests.rs`; entry schema in `crates/kache-format`.
- Wrapper/daemon wire protocol: `crates/kache-protocol/src/execution.rs`
  (`native_strings_round_trip_without_loss_and_reject_nuls`, `execution_diagnostics_reject_legacy_and_foreign_protocols`).
- Performance workload: `make perf-gate-local` (HEAD against its merge base) and `make bench-short PROJECT=<project>`
  (cold and warm builds).
- No vendored trees.

## C/C++ parity campaign

Roadmap: [docs/roadmap.md](docs/roadmap.md) holds all current and future work;
its Status is the resume point. The C/C++ campaign supplements the verification
and PR rules below.

## Before `gh pr create`

```sh
make check
```

That is `cargo check` with warnings denied, the client-crates graph, the resource-guard self-check, the documentation checks, the script tests, and the workspace tests. Do not open the PR until it exits 0.

For end-to-end scenario verification, `make e2e` runs gate scenarios with `--deny-missing-tools` to ensure required compilers and tools are present.

`make pr` runs `make check` plus `make mutants-diff` against `origin/main`. If you use it:

```sh
cargo install --locked cargo-mutants --version 27.1.0
```

Do not invoke `cargo mutants` with `RUSTC_WRAPPER=kache`. The Makefile clears it (unless `KACHE_SELF_HOST=1`). Hand-running mutants with a dogfood wrapper wraps kache in itself and the unmutated baseline dies.

## Verification tiers

Run the smallest tier that covers the change. CI is the cross-platform gate:
it runs a superset of every local lane below on every PR.

| Tier | What | When | Cost on an M1 |
| --- | --- | --- | --- |
| Edit | The regression: `cargo test -p kache --lib NAME` or `cargo test --test BINARY -- NAME`. Apply the mutation by hand and watch it fail | While iterating | Seconds to a minute |
| Change | `make check`. When the change touches C/C++ keying, restore, outputs or diagnostics, also `make cc-oracle CASE=ID` for the cases it affects, or `make cc-oracle` and `make cc-oracle-negative-control` when it is broad | Before `gh pr create` | About 12 min for `make check`; the full cohort with its negative controls adds about 8 min (both estimated from one run) |
| Scenario | CI on the PR: the oracle and its negative controls on macOS and four Linux cells, `e2e` and `e2e-negative-control`, and the Linux musl workspace tests | Every PR. Merge only when green | Not on the local host |
| Full | `make cc-oracle-full`, `make cc-project-zlib`, `make cc-project-llvm`, `make cc-bench`, `make pr` | Only on request | Tens of minutes to hours |

Do not rerun the oracle cohort, `make e2e` and a Linux container locally before
every push. CI runs them on more cells, and a local container that runs only
the oracle misses the Linux workspace tests. When a CI job fails, reproduce
that job's target in its cell, for Linux musl in the `kache-builder` image the
way `ci.yml` runs it, and rerun only what failed.

## How mutants die here

Prefer tests and deleting dead branches over skip annotations.

- `if !s.is_empty() { print!("{s}") }` — printing `""` is a no-op, so `delete !` is missed. Call a helper that already has empty vs nonempty tests (`replay_cached_diagnostics`).
- `a && b` / `a || b` — one test where the left is false, one where the right is false.
- Named size constants built with `*` (`5 * 1024 * 1024 * 1024`) — do not `assert_eq!` against that same constant. Use an independent literal (`5 << 30`).
- macOS-only helpers Linux never calls: `#[cfg(any(test, target_os = "macos"))]`.
- `Drop` / file locks — a second process must acquire after the first drops.
- New event-log fields — grep `event.schema` in the same commit and bump the tests.
- A test that passes is not a test that kills the mutant. Apply the mutation by hand, watch the test fail, then revert. A stale-record test passed under both `==` and `!=` because a single client refreshed its own record before the branch was ever reached; it took two clients to make the branch observable.
- Moving code without changing it still marks every moved line as changed, so the lane mutates lines your change never touched. Wrapping a 200-line block in a `loop` cost six survivors, four of them in code that predated the branch. Extract a function instead: the call site is one changed line and the body is none.
- Tests that read the live process environment race the rest of the suite, which mutates it (`set_env_for_test`). Take a snapshot and pass it in, or the test passes alone and fails in `make check`.

## PRs

Every PR targets `main`. Do not stack PRs on each other's branches. After one merges, rebase the others onto `main`.

Work in a git worktree. Do not mix unrelated dirty-tree WIP into the PR.

People keep running `cargo`. There is no `kache build`. Caching is `kache init` / `RUSTC_WRAPPER`.
