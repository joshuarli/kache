# MBX-01 analysis

Pull lanes: a cold build at a seed commit, then a fresh-target rebuild at the
child commit with the store kept. `base` is kache, `head` is mbx 2.0.0,
`mbx-stateoff` is mbx with `MBX_SHARED_INCREMENTAL=0`, `cargo` has no cache.
Pins are in [pins.md](../pins.md). Each lane directory holds `samples.json`,
`summary.json`, `report.txt`, `gate.txt` and `logs.tgz`.

The host was shared and busy for the second pass, so results are paired ratios
within one sample. Absolute walls are not claims.

## What the statistics can say

The `[None, None]` intervals in the first pass were not a multi-arm problem.
With five blocks the smallest two-sided p is 2/32, and a family of three
adjusted it past 0.05 at any effect size. The lanes now compare the two phases
they measure (`cold`, `pull`) as a family of two and default to seven pairs,
the fewest that can reject.

At seven pairs the 97.5% interval spans the smallest and largest paired ratio,
so an `improvement` or `regression` needs every pair to agree. Treat
`inconclusive` as "not shown", never as parity.

The `hk` lane ran before this change: five pairs, so it has ratios and no
interval.

## hk cold overhead

kache cold took 183-228 s against 39 s for plain Cargo. The time is daemon CPU
in the header availability-probe analysis on cold `cc` misses, not store writes
or process startup. Evidence and the candidate fix are in
[hk-cold-overhead/ATTRIBUTION.md](hk-cold-overhead/ATTRIBUTION.md). Production
code is unchanged; the fix belongs to MBX-04.

## Dropped cache entries under load

In one of the seven `aube-mid` kache cold builds, seven entries were not stored:
`publication failed after 5 retries: database is locked`. The build succeeded,
and those seven units missed on the rebuild (14 misses against 7 in the other
passes). No kache pass in `eza`, `aube`, `hk` or the partial mise matrix logged
it. The engine's `max_errors` assertion does not count store errors, so the
lane reported no failure. The error and the lost hits are in that lane's
`logs.tgz` under `02-base`. This is a reliability gap for MBX-04, not only a
speed one.

## Disk and transfer

Three different quantities were being compared:

- At rest. Neither tool compresses its store: mbx's content store holds raw
  rlibs, rmetas and JSON. `du` sizes are comparable as allocated bytes.
- Transfer. Each pass records `tar | zstd -3` of its cache, which is what a CI
  cache step would upload.
- State. mbx's shared incremental state is in the first two. With it off, mbx's
  cache is about the size of kache's.

kache offers no shared incremental state, so the smaller kache cache is not a
like-for-like win against state-on mbx.

## Mise restart

The first mise matrix was restarted from nothing. One kache sample recorded a
summed key time of 22 minutes, which marked the host as overloaded, and pooling
those runs with later ones would mix load levels. The partial records stay in
[mise-partial/](mise-partial/) as history.

## Correctness gate posture

Every pass requires the build to succeed. The kache arm also requires no cache
errors, plus a hit floor on `hk` (200), `eza` (150) and the fork (100). `aube`,
`aube-mid` and `mise` have no hit floor, so read their hit counts from the
report. The 90% hit-rate line is advisory. mbx arms assert nothing beyond
success; their hit and miss counts are recorded. Built binaries are not run,
so these lanes do not show that restored outputs behave correctly.

## Harness facts

- mbx stores its content store read-only; scratch removal must chmod first.
- Lane scratch must stay outside `/home`, where the host Cargo config injects a
  rustc wrapper.
- mise needs the staged static OpenSSL prefix and `zlib-static` on
  `LIBRARY_PATH`.
- aube builds a `cdylib`, which musl's static CRT default cannot produce; its
  arms set `-C target-feature=-crt-static`.
- A pass leaves up to about 20 GiB of scratch. Each is removed once recorded,
  and a pass waits while free space is below the floor.
- The hk cargo supplement reports `cargo 1.102.0-nightly`. The driver read the
  version outside the checkout; the builds ran in it, under its 1.100.1
  toolchain file.
