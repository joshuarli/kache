# MBX-01 open analysis questions

Recorded mid-measurement so the analysis pass does not rediscover them.
Evidence so far: `hk/` complete (5 paired samples x 3 arms + 3-pass cargo
supplement); mise/aube/aube-mid matrices chained overnight.

## Statistical machinery

- `summarize` with `phases=("cold", "pull")` yields `interval95 [None, None]`
  at n=5: the exact order-randomization inference in `bench/inference.py` was
  designed for two-arm cold/warm bench-short shapes. With 3-4 arms per sample
  the `order[0] == "base"` coding degenerates. Decide: extend the design to
  multi-arm, or restrict inference to the base/head pairing that the acceptance
  matrix actually compares. The pairing itself (per-sample log ratios) is sound
  and does not depend on this machinery.
- Upstream PR #1086 is corroborating evidence only, never the oracle.

## Signal already visible (preliminary, n small, noisy host)

hk: mbx medians 68.8% under kache cold, 52.4% under on pull. kache cold
183-228s against cargo 39.2s and mbx 47-66s — the cold-overhead acceptance
leg (<=5% over cargo) looks blown on hk; check whether this is store-write
cost, per-invocation overhead, or noise before concluding.

mise s0: cargo 320.7/312.7 (pull ~= cold, the upstream shape corroborated),
mbx pull 60.8 (upstream oracle 63.4/101.7 — matches), kache pull 109.6.
kache cold +39% over cargo, mbx cold +20% over cargo.

## Mechanism questions the report must answer

- mise state-on pull 60.8s vs state-off 72.6s: only 12s apart although the
  changed crate is the giant mise binary. Hypothesis: the final link of the
  binary dominates and incremental state cannot remove it. Verify against the
  wrapper logs (what did the state-on compile actually redo?).
- Cache volumes: kache 9416 MiB vs mbx 11505 MiB on mise; 1569 vs 1994 on hk.
  mbx carries packed incremental state (~2 GiB of the mise total). For the
  disk/transfer acceptance leg, separate: (a) at-rest store volume, (b) what a
  fresh CI job actually transfers per arm (fetch bytes are in the engine logs),
  (c) compression — mbx compresses its CAS, kache stores uncompressed. du
  comparisons must state which semantics they use.
- The mbx head scratch on du looked anomalously small mid-lane (~1 GiB):
  hardlink+compression dedup within one du invocation. Not a leak; do not
  misread it as one.

## Correctness gate posture

Lanes enforce compile completion + hit-rate assertions (min 200 hits, >=90%
hit rate on pull) + content-addressed exact-restore semantics. Built binaries
are never smoke-executed. Consider a cheap supplement: run `binary --version`
per arm once per project, or argue in the report why exact-restore makes it
unnecessary.

## Harness facts to carry forward

- mbx stores its CAS read-only; scratch wipes must chmod first (fixed in
  bench/pull.py `writable_rmtree`). The hk driver died to this after its last
  record; summarize was run post-hoc.
- Lane scratch must stay outside /home/josh (host cargo config injects a
  rustc wrapper); controlled CARGO_HOME with direct crates-io.
- mise needs the staged static openssl prefix + zlib-static on LIBRARY_PATH
  (musl); runner handles both.
- mise scratch footprint ~20 GiB/arm/pass at peak, ~50 GiB concurrent across
  arms; /var/tmp needs >=100 GiB free for comfort.
