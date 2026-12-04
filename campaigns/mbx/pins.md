# MBX pins: tools, subjects, and edit diffs

Every lane resolves abbreviated commits to immutable SHAs here before running.
Upstream's PR #1086 parent/child trees are reproduced exactly; where upstream
did not pin, the fleet's existing scenario pins stand. An untouched control
clone of each subject lives in the lane output, so every edit diff is
reproducible from this file alone.

## Tools

| Tool | Pin | Source |
| --- | --- | --- |
| kache + kache-engine (this fork) | source `b4aeca6c3754620163bcbcbd0203ed35461fb8d5`; binary sha256s in [mbx-00/results.json](mbx-00/results.json) | built from source |
| mbx | v2.0.0 release, `mbx-x86_64-unknown-linux-musl.tar.gz` sha256 `4445aa0a35cb9e2eae79a7b825fc848838dba7fe23732699e6757087e1f99771` (verified against release SHA256SUMS); binary sha256 `1abfc056272ab282b3b91945da836da6dda80b095cf59290fa563e8d325cab87` | github.com/jdx/mr-boxington/releases/tag/v2.0.0 |
| rustc/cargo | 1.100.1 stable, x86_64-unknown-linux-musl (`rustup toolchain install 1.100.1 --profile minimal`) — the toolchain upstream's benchmarks used | rustup |

## Subjects and edit diffs

### hk — mid-size Rust CLI, heavy C (aws-lc-sys, vendored libgit2)

Fleet pins (upstream did not pin hk trees in the PR):

- seed `27bb615768b85c9ac88e2abf8895219b44462871`, child `fc29ead1456ba7c1f62826c284126410a4014b00` (hk 1.56.1), already wired in `scenarios/bench-hk*` as ref/parent.
- Expected confounder per upstream: on a fresh runner the `libgit2-sys` and `aws-lc-sys` build scripts re-run because registry sources unpack with new mtimes, recompiling their C. Reproduce independently; do not assume the incremental effect until the build-script behavior is explained.

### mise — one large top crate plus a time-varying build script

Upstream PR #1086 pins, resolved:

- seed `809489d68c0f7a0c2eca0dd55d3757f6072b072b` (2026-12-01)
- child `603ddb87b8d49e82e0284da29f2daadc251fd9dd`, its direct child: one commit changing `src/cli/install.rs` (the top crate) plus an e2e fixture file.
- Confounder per upstream: mise's build script records the build time, so mise's own crate recompiles in every job regardless of cache; the shape measures how each tool behaves given that, not around it.

### aube — 15-crate workspace with C dependencies

Upstream PR #1086 pins, resolved:

- seed `c95323dfd3082a242faf51b20ac5cf028f137538` (2026-11-29)
- top-crate edit tree: c95323df with `e040ee1f2baf21ddf1e27dc0e3046a16d0d3e384` undone; that commit is `perf(install)` touching `crates/aube/src/commands/install/mod.rs`.
- middle-crate edit tree: c95323df with `478121b5d9475b9ef710022009d6cebf6bd573a3` undone; that commit is `perf(resolver)` touching `crates/aube-resolver/src/peer_context.rs`.
- Construction: a plain `git revert --no-commit` of either commit on c95323df conflicts (later commits touched the same code). Upstream says only that the tree "differs from the saved one by one commit's change". Lane construction: revert the commit with conflicts resolved toward the seed tree outside the commit's own hunks, or check out the parent revision of exactly the files the commit touched when the commit is single-file; record the exact construction and the resulting tree diff in the lane evidence.

### fork (joshuarli/kache itself) and one C-heavy consumer

Deferred to the second MBX-01 pass; `scenarios/bench-llvm` exists for the C-heavy lane.

## Method facts mined from upstream PR #1086 (the reproduction target)

- Workload: `cargo build --locked` on fresh `ubuntu-26.04` runners, rustc 1.100.1. Every job restores what one earlier job saved; "after a commit" builds the child tree.
- Fresh-runner shape in their own qualification example: "the store kept from the previous job and its local incremental state removed, as on a fresh runner" — confirms the shootout shape: store present, live incremental sessions absent.
- Their mbx `actions/cache` rows ran with `MBX_GC_AUTO=0` so a disk-short runner could not evict the store before saving it. The shootout's equivalent control is `MBX_GC_MIN_FREE_SIZE=1GiB` pinned in the environment (see mbx-00 evidence), which keeps collection enabled but off the famine floor; record both.
- Their measured effect sizes for orientation, not acceptance: hk after-commit crate compiled in 2.80 s from fetched state against 5.16 s without (238 MiB unpacked); aube after-commit 6-7 compilations started from 548-618 MiB unpacked state; mise after-commit one crate from 705 MiB.
- Most of mbx's end-to-end CI advantage in their rows is the restore phase and the action restoring target directories, source mtimes, and generated files. Pure compiler-cache comparison and target-restore comparison are separate lanes (MBX-02); do not mix them.
- First-build cost: their cold builds through mbx stored more and took longer than rust-cache's but roughly matched or beat upstream kache 2.5.0's; this fork's cold overhead acceptance is <=5% of plain Cargo where resolvable.

## Environment controls every lane must pin

- `CI=1` in the measurement environment: upstream's rows are CI-shaped, and mbx's shared incremental, compiler warm-up, and learned-incremental-off behavior all key on it. Arms share it so build scripts that detect CI behave identically across arms.
- `MBX_GC_MIN_FREE_SIZE=1GiB` on this host (famine avoidance, mbx-00 evidence).
- mbx state ablation: `MBX_SHARED_INCREMENTAL=0` for the state-off arm, default (on under CI) otherwise. The engine passes the driver environment through to builds.
- `MBX_REMOTE_URL` empty: local store only; remote transport is a separately scoped decision.
- kache arms: empty `KACHE_CONFIG`, `KACHE_HOST_CONFIG=""`, `KACHE_LOCAL_ONLY=1`, as in the smoke.
- Fresh-runner shape for changed-unit phases: live incremental sessions (`<cache>/incremental/**/s-*`) wiped between the seed and the edit build, exact-hit phases unaffected because hits need no state.
