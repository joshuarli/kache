# MBX-00: pinned baseline and smoke qualification, threadripper 2026-12-04

The dependency-free CI-shaped smoke of [the campaign protocol](../README.md) is
executed and qualified on the primary Linux host. Every behavioral check the
protocol names passes in all three samples of all four arms. Wall-clock numbers
in `results.json` are preliminary: the fixture compiles in tens to hundreds of
milliseconds, so walls measure process overhead and host noise, not compiler
work, and the host carried other agents' load during the run.

## Pins

| Artifact | Pin |
| --- | --- |
| fork source | `b4aeca6c3754620163bcbcbd0203ed35461fb8d5` (`main` at measurement; the harness fix `f78f172d` changes only the Python script) |
| `kache` binary | sha256 `4f8b2f23666ac340a64530aaf7d027755d32650e67d5de8d7ced2e9736b63b0b`, musl static, built `cargo build --release --locked` |
| `kache-engine` binary | sha256 `b627ec2f61b5eaaab9be1c5f236f84fa82b9dcd5977cf8d9ea615f3d8f9372db` |
| mbx v2.0.0 archive | `mbx-x86_64-unknown-linux-musl.tar.gz`, sha256 `4445aa0a35cb9e2eae79a7b825fc848838dba7fe23732699e6757087e1f99771`, verified against the release `SHA256SUMS` |
| `mbx` binary | sha256 `1abfc056272ab282b3b91945da836da6dda80b095cf59290fa563e8d325cab87`, reports `mbx 2.0.0` |
| toolchain | rustup `nightly-2026-11-09-x86_64-unknown-linux-musl` (the fork's `rust-toolchain.toml` pin), rustc/cargo binary sha256s in `results.json` |

kache is `2.0.0-rc.2` plus this fork's divergence; it is not upstream kache
2.5.0. `results.json` records every binary hash, version string and host fact
the smoke captures. `host-facts.txt` and `toolchain-facts.txt` record the host:
Ryzen 9 9950X (32 logical CPUs), 60 GiB RAM, Alpine Linux musl, kernel
7.2.9-2-stable, ext4 root (no reflink; restore is hardlink/copy semantics),
52.9 GiB free of 1.8 TiB at record time, clang 23.1.3, mold 3.0.0, binutils
2.45.1. `mbx-settings.txt` records mbx's effective settings in the smoke
environment. The kache arm runs with an empty `KACHE_CONFIG`, `KACHE_HOST_CONFIG=""`
and `KACHE_LOCAL_ONLY=1`, so no host configuration leaks in either direction.

## Deviations forced by the host, both recorded in the harness commit `f78f172d`

- **`MBX_GC_MIN_FREE_SIZE=1GiB` in the mbx arms.** mbx's default floor is 10%
  of each disk capped at 50 GiB; this host has ~45-53 GiB free of 1.8 TiB.
  Probed before the fix: background collection ran during the smoke and evicted
  incremental state first and store objects after, so even an unchanged-source
  fresh-target build missed both crates (0 hits, 2 misses). With the floor the
  same build hits both crates. The smoke emulates fresh CI runners, whose
  disks sit far above any floor, so the floor belongs to the host, not to the
  scenario. Deployment finding: on any disk more than ~90% full — this fleet's
  musl host included — mbx 2.0 with defaults continuously evicts its own cache
  and is worse than no cache. Real CI runners do not look like that, and the
  shootout lanes must not measure it.
- **Live incremental sessions are wiped whenever a phase removes `target`.**
  mbx keeps private sessions inside the cache directory, so a same-store smoke
  otherwise reuses them in place and the fetch path — the behavior mbx 2.0
  exists for — never engages. A fresh CI runner holds only what the cache
  restore carries. Probed: after wiping the session generations a missed
  compile fetches the packed state (`shared_state_fetched_bytes` equals the
  packed bytes) and compiles from it. Whether real action archives carry live
  sessions is open and belongs to MBX-02's archive lanes.

`/tmp` is tmpfs here and everything under `$HOME` sits below
`~/.cargo/config.toml`, which the smoke rejects as an ancestor config, so the
output tree is `/var/tmp/mbx-ci-smoke` (ext4). Per-arm scratch is retained
there for inspection; it is regenerable and not committed.

## Qualification verdicts (3 samples each, uniform)

| Check | Result |
| --- | --- |
| mbx state-on fetches state on a changed unit | yes: `app_edit` 1 compilation restored (~63 KiB), `library_edit` 2 compilations restored (~408 KiB), every sample |
| mbx-state-off never fetches or packs | yes: zero `shared_state_*` in every phase |
| exact hits restore real outputs with no compile | yes: `same_source` and `revert` are 2 hits / 0 compiles in both mbx arms; kache diffs show the same pattern |
| semantic outputs correct and agreeing | yes: enforced per build; 8128 base, +1 after the app edit, +7 more after the library edit, back to 8128 on revert, in all four arms |
| kache exact reuse | per-phase diffs of cumulative stats match the correct pattern exactly (cold +2 misses, same-source +2 hits, app edit +1/+1, library edit +2 misses, revert +2 hits) |

`logs/` holds every per-phase build log and stats report; `results.json` is the
smoke's full structured output, written incrementally during the run.

## What the smoke does not yet show, and preliminary observations

Nothing below is a conclusion; the fixture is intentionally trivial and the
host was loaded. They are the hypotheses MBX-01/02/03 exist to test on real
projects with paired design.

- kache has no cross-session incremental mechanism: a library edit on a fresh
  target recompiles the crate from scratch, where mbx compiles it from fetched
  state. At this scale the difference is invisible (the crate compiles in tens
  of milliseconds either way); on real workspaces it is the entire game.
- mbx cold builds pay session packing (median cold 0.600 s state-on against
  0.329 s state-off here); kache cold paid 0.460 s against plain Cargo's 0.204 s.
  Cold-overhead acceptance is <=5% of real compile time, which this fixture
  cannot resolve.
- No-op medians: cargo 0.014 s, kache 0.017 s, mbx 0.044 s. The acceptance
  matrix's 10 ms no-op margin makes this worth a real measurement in MBX-03.
- Revert is an exact-hit case and both caches restore it without compiling;
  mbx's median (0.165 s) sits between kache (0.176 s) and mbx-state-off
  (0.085 s) with wide overlap. No signal yet.

## Reproduce

```sh
cargo build --release --locked --bin kache --bin kache-engine   # at b4aeca6c
python3 scripts/bench-mbx-ci.py \
  --kache ./target/release/kache --kache-revision b4aeca6c3754620163bcbcbd0203ed35461fb8d5 \
  --mbx /path/to/mbx-2.0.0-musl \
  --cargo "$(rustup which cargo)" --rustc "$(rustup which rustc)" \
  --samples 3 --output /var/tmp/mbx-ci-smoke-rerun   # must not exist, not under a Cargo config
```

The mbx archive URL and checksum are in the pins table; the harness since
`f78f172d` is required, or the run measures the host's disk famine instead of
the tools.
