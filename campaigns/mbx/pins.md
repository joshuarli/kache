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
- Expected confounder per upstream: on a fresh runner the `libgit2-sys` and `aws-lc-sys` build scripts re-run because registry sources unpack with new mtimes, recompiling their C. Reproduce independently; do not assume the incremental effect until the build-script behavior is explained. Re-extracting the registry on this host caused no miss: see [mbx-01/ANALYSIS.md](mbx-01/ANALYSIS.md).

### mise — one large top crate plus a time-varying build script

Upstream PR #1086 pins, resolved:

- seed `809489d68c0f7a0c2eca0dd55d3757f6072b072b` (2026-12-01)
- child `603ddb87b8d49e82e0284da29f2daadc251fd9dd`, its direct child: one commit changing `src/cli/install.rs` (the top crate) plus an e2e fixture file.
- Confounder per upstream: mise's build script records the build time, so mise's own crate recompiles whenever the script reruns; a cache that restores the script's recorded run avoids that.

### aube — 15-crate workspace with C dependencies

Upstream PR #1086 pins, resolved:

- seed `c95323dfd3082a242faf51b20ac5cf028f137538` (2026-11-29)
- top-crate edit tree: c95323df with `e040ee1f2baf21ddf1e27dc0e3046a16d0d3e384` undone; that commit is `perf(install)` touching `crates/aube/src/commands/install/mod.rs`.
- middle-crate edit tree: c95323df with `478121b5d9475b9ef710022009d6cebf6bd573a3` undone; that commit is `perf(resolver)` touching `crates/aube-resolver/src/peer_context.rs`.
- Construction: both commits are single-file and both reverts apply cleanly on c95323df. `build-aube-mirror.sh` constructs them as deterministic synthetic commits (fixed authorship and dates, so the SHAs reproduce on any host) in a local bare mirror at `/var/tmp/mbx-lanes/mirrors/aube.git`, and the construction is verified exact: the top-edit tree differs from the seed only in `crates/aube/src/commands/install/mod.rs`, the mid-edit tree only in `crates/aube-resolver/src/peer_context.rs`, each diff the exact inverse of the original commit.
- top-crate edit tree: `14e5fd38fd2209a1e675a98f2b9889f4ffb20f32` (child of the seed)
- aube-resolver edit tree: `cb71429c23379da80694443890a1a2af9e808d1d` (child of the seed)

### fork (joshuarli/kache itself)

- seed `1757c99e3ca8a3b1c0adda7d9cf1d9df11f9fb67`, child `5f6ad1ed4620856974a22ce227295a98afa87077`, its direct child: `fix(cc): cache Bun Darwin compiler invocations`, touching `src/compiler/cc.rs` and its tests in the main crate.
- Built with the repository's own pinned toolchain (`nightly-2026-11-09`); no toolchain file is written. The checkout's `.cargo/config.toml` points crates.io at the fleet mirror, the same for every arm.

### eza — the C-heavy consumer

- seed `33a6626dcb1a0c8a022c0d55afdea07370da7afe`, child `08152f891c680f890afa384c2d4012c0eacc025c`, its direct child: `fix: color code parsing in theme.yml`, touching `src/options/config.rs`.
- Bundled libgit2 and zlib make C objects the majority of its cacheable units. Dev profile, like the other lanes; eza's fat-LTO release profile is a negative control for MBX-02.

## Method facts mined from upstream PR #1086 (the reproduction target)

- Workload: `cargo build --locked` on fresh `ubuntu-26.04` runners, rustc 1.100.1. Every job restores what one earlier job saved; "after a commit" builds the child tree.
- Fresh-runner shape in their own qualification example: "the store kept from the previous job and its local incremental state removed, as on a fresh runner" — confirms the shootout shape: store present, live incremental sessions absent.
- Their mbx `actions/cache` rows ran with `MBX_GC_AUTO=0` so a disk-short runner could not evict the store before saving it. The shootout's equivalent control is `MBX_GC_MIN_FREE_SIZE=1GiB` pinned in the environment (see mbx-00 evidence), which keeps collection enabled but off the famine floor; record both.
- Their measured effect sizes for orientation, not acceptance: hk after-commit crate compiled in 2.80 s from fetched state against 5.16 s without (238 MiB unpacked); aube after-commit 6-7 compilations started from 548-618 MiB unpacked state; mise after-commit one crate from 705 MiB.
- Most of mbx's end-to-end CI advantage in their rows is the restore phase and the action restoring target directories, source mtimes, and generated files. Pure compiler-cache comparison and target-restore comparison are separate lanes (MBX-02); do not mix them.
- First-build cost: their cold builds through mbx stored more and took longer than rust-cache's but roughly matched or beat upstream kache 2.5.0's; this fork's cold overhead acceptance is <=5% of plain Cargo where resolvable.

## Second-pass host controls (2026-12-14)

- Every build and lane runs under `flock /tmp/stuff-build-slot-8.lock` and `taskset -c 8-15` with `CARGO_BUILD_JOBS=8`, the same for every arm. CPUs 0-7 belong to other lanes on this shared host; 8-15 are separate physical cores whose SMT siblings are not reserved.
- Tools live in `/var/tmp/mbx-lanes/tools` (`MBX_TOOLS`): the pinned binaries above and a Cargo home with an empty `config.toml`. `run-pull-lane-linux.sh` uses the scenario engine built from the checkout it lives in.
- Each phase records client process-tree CPU and the CPU of any daemon serving the arm (`scripts/bench/phase_cpu_linux.py`), and each pass records allocated, apparent and `tar | zstd -3` sizes of the arm and its cache.
- The host was busy for this pass (`perf-gate-ready` exit 75): results are paired ratios, and absolute walls are not claims.
- aube's arms set `RUSTFLAGS=-C target-feature=-crt-static`, because the workspace builds a `cdylib` and musl links the CRT statically by default. Every arm gets the same flag.
- A pass starts only with 150 GiB plus its scratch free on `/`: 176 GiB for mise, 165 GiB otherwise.
- The lanes inherited a soft open-file limit of 1024 (hard 4096). `gate.txt` records it for runs after the mise lane; the limit changes kache's result there.

## Environment controls every lane must pin

- `CI=1` in the measurement environment: upstream's rows are CI-shaped, and mbx's shared incremental, compiler warm-up, and learned-incremental-off behavior all key on it. Arms share it so build scripts that detect CI behave identically across arms.
- `MBX_GC_MIN_FREE_SIZE=1GiB` on this host (famine avoidance, mbx-00 evidence).
- mbx state ablation: `MBX_SHARED_INCREMENTAL=0` for the state-off arm, default (on under CI) otherwise. The engine passes the driver environment through to builds.
- `MBX_REMOTE_URL` empty: local store only; remote transport is a separately scoped decision.
- kache arms: empty `KACHE_CONFIG`, `KACHE_HOST_CONFIG=""`, `KACHE_LOCAL_ONLY=1`, as in the smoke.
- Fresh-runner shape for changed-unit phases: the engine runs `mbx clean` on the checkout between the seed and the edit build (`drop_live_incremental_state` in bench_runner.rs), dropping live sessions while leaving shared store objects — probe-verified that the next build then fetches packed state. Upstream's own qualification used the same shape.
- Lane scratch lives outside `/home/josh` (`/var/tmp/mbx-lanes`): the host's `~/.cargo/config.toml` injects `rustc-wrapper = ".cargo/bin/kache"` and the fleet registry mirror into every build under the home tree, the wrapper corrupting non-kache arms; the mirror also lacks some current crates (`clx`), so lanes use crates-io directly through a controlled `CARGO_HOME` with an empty config.
- Alpine splits static zlib into `zlib-static`, which nothing roots-install here: the runner fetches it unprivileged (`apk fetch`, extract) and puts it on `LIBRARY_PATH` for every arm, because musl self-contained linking wants `libz.a` and hk's libgit2 needs `-lz`.
- mbx state-off ablation arm: `MBX_SHARED_INCREMENTAL=0` passed through the measurement environment; everything else identical to the state-on mbx arm.
