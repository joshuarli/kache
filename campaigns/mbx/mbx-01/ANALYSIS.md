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
interval. It also ran before the lanes were pinned to 8 CPUs and jobs, with up
to 34 units in flight, so do not compare its row with the others.

## Results

Medians over pairs. Wall in seconds, CPU in seconds of the build's process tree
plus its cache daemon, sizes in MiB.

| lane | arm | cold wall | cold CPU | rebuild wall | rebuild CPU | cache | archive |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| hk (5, unpinned) | kache | 200.8 | - | 16.9 | - | - | - |
| | mbx | 60.3 | - | 9.1 | - | - | - |
| | mbx state off | 53.3 | - | 19.0 | - | - | - |
| | cargo (3 passes) | 40.5 | - | 41.4 | - | - | - |
| eza (7) | kache | 49.9 | 197 | 12.2 | 19 | 640 | 156 |
| | mbx | 48.6 | 218 | 7.4 | 11 | 865 | 276 |
| | mbx state off | 42.6 | 192 | 14.1 | 22 | 665 | 162 |
| | cargo | 43.0 | 202 | 44.6 | 212 | - | - |
| aube (7) | kache | 251.6 | 1016 | 50.2 | 113 | 6015 | 1127 |
| | mbx | 208.0 | 992 | 44.1 | 112 | 7217 | 1827 |
| | mbx state off | 186.3 | 784 | 62.2 | 151 | 6077 | 1141 |
| | cargo | 177.4 | 867 | 163.9 | 877 | - | - |
| aube-mid (7) | kache | 256.3 | 1145 | 83.1 | 126 | 6042 | 1131 |
| | mbx | 242.8 | 868 | 54.1 | 100 | 7213 | 1825 |
| | mbx state off | 232.0 | 876 | 67.5 | 156 | 6104 | 1145 |
| | cargo | 187.6 | 749 | 220.5 | 869 | - | - |
| fork (7) | kache | 75.9 | 234 | 42.8 | 68 | 357 | 73 |
| | mbx | 84.2 | 247 | 16.9 | 23 | 873 | 417 |
| | mbx state off | 71.5 | 204 | 48.2 | 85 | 369 | 75 |
| | cargo | 87.0 | 257 | 81.8 | 225 | - | - |
| mise (7) | kache | 369.9 | 1633 | 193.1 | 264 | 10249 | 1874 |
| | mbx | 364.2 | 1556 | 63.4 | 62 | 11566 | 3326 |
| | mbx state off | 336.0 | 1516 | 71.3 | 88 | 9553 | 1796 |
| | cargo | 328.1 | 1476 | 327.4 | 1449 | - | - |

mbx against kache, median of the paired changes and their range. At seven pairs
the range is also the 97.5% interval. Negative favours mbx. Bold marks the
results the exact test accepts.

| lane | rebuild wall | rebuild CPU | cold wall | cold CPU |
| --- | --- | --- | --- | --- |
| eza | -47% (-57..+5) | **-53% (-57..-1)** | +9% (-80..+22) | +8% (-10..+129) |
| aube | -18% (-58..+24) | +9% (-51..+90) | -14% (-45..+74) | -19% (-39..+68) |
| aube-mid | -18% (-56..+44) | -31% (-54..+11) | -9% (-51..+52) | **-27% (-50..-14)** |
| fork | **-58% (-70..-47)** | **-72% (-77..-55)** | -3% (-27..+42) | +8% (-27..+31) |
| mise | **-68% (-75..-62)** | **-77% (-80..-69)** | -3% (-20..+36) | -4% (-17..+16) |
| hk | -52% (no interval) | - | -69% (no interval) | - |

The `mise` rebuild result is mostly a kache failure to restore, described
below, and not a difference between the two designs.

kache cold build against plain Cargo, the overhead the acceptance matrix caps at
5% (descriptive, no interval):

| lane | wall | CPU |
| --- | --- | --- |
| eza | +7% (-24..+436) | -2% (-55..+39) |
| aube | +82% (-34..+159) | +16% (-27..+188) |
| aube-mid | +37% (-5..+245) | +50% (+7..+111) |
| fork | -7% (-44..+46) | 0% (-22..+44) |
| mise | +13% (-18..+55) | +11% (-20..+43) |
| hk, unpinned | about 5 times (not paired) | - |
| hk, 8 jobs, four samples | +68 to +78% | +74 to +94% |

`hk`'s overhead is far outside any spread seen here and is explained below.
`aube-mid` CPU is above plain Cargo in every pair. That and the `aube` medians
are not attributed; both lanes build `aws-lc-sys` through the same `cc` path,
which makes the `hk` cause the first thing to check, not a conclusion.

## Shared incremental state

mbx's rebuild lead over kache comes mostly with its state sharing. Against its
own state-off arm, mbx rebuilt with less wall by a median 58% on the fork (every
pair, 54 to 71%), 50% on `eza`, 29% on `aube` and 22% on `aube-mid`. The last
three include pairs where state off was faster. With state off, mbx's median
rebuild is slower than kache's on `eza`, `aube` and the fork, and faster on
`aube-mid`. On `mise` it was 11% in wall (-33 to +4) and 30% in CPU (every pair).
The cost is at rest and in transfer: state adds about 0.2 GiB of cache on
`eza`, 0.5 GiB on the fork, 1.1 GiB on the aube lanes and 2.0 GiB on `mise`.

## mise: kache cannot restore the build script at 1024 open files

In all seven samples kache reran `mise`'s build script on the rebuild, although
the cold build had stored it under the same key (in one sample the rerun then
also failed to record, with `database is locked`). The script writes about 2,400
files. kache stages every file of an entry before it publishes any, holding one
descriptor per file, so at a soft limit of 1024 the restore fails with
`No file descriptors available (os error 24)`. kache then runs the script, and
says so only at debug level. The script writes a build timestamp into
`built.rs`, so the `mise` library misses too and both it (about 112 s) and the
binary (about 55 s) compile again. mbx misses one unit.

A rebuild against the same cache at a limit of 4096 restored the script in
0.17 s, and the library hit ([evidence](mise-restore/evidence.txt)).
`repro-build-script-restore-linux.sh` shows the same miss and hit on a
dependency-free crate. The lanes ran at 1024, the soft limit of the shell that
started them. The partial first matrix restored this script in all three
samples, so its shell must have had a higher limit; the limit was not recorded
then.

With the `hk` cold overhead below, this is one of the two large gaps with a
known cause, and nothing in a report shows it. The candidate fix, not holding a
descriptor for each staged file, is production code and belongs to MBX-04. `eza` also missed one build script in every sample,
a 19 ms one with two outputs, which is not this and was not investigated. No
other lane's rebuild missed a build script.

### The same lane at 4096 open files

Two further samples of the whole lane ran under `prlimit --nofile=4096:`
([mise-nofile4096/](mise-nofile4096/)). Every kache rebuild missed only the
binary. Two samples give no interval.

| `mise` rebuild | 1024, median of 7 | 4096, sample 1 and 2 |
| --- | ---: | ---: |
| kache wall | 193 s (186 to 251) | 102 s, 89 s |
| mbx wall | 63 s | 53 s, 67 s |
| kache CPU | 264 s | 129 s, 93 s |
| mbx CPU | 62 s | 65 s, 61 s |
| mbx against kache, wall | -68% (-75 to -62) | -48%, -25% |

The limit explains most of the gap and not all of it. What is left is in the
one unit both tools compile, where mbx has incremental state and kache does not:
mbx with state off rebuilt in 62 and 74 s. The samples are too few to say
whether kache is slower than that.

## mise: what state sharing saves

For mbx the rebuild misses exactly one unit, the `mise` crate, with state on or
off.
In the partial first matrix mbx compiled it in 41 and 44 s with state (210 MiB
fetched, 673 MiB unpacked, 208 MiB repacked) and in 58 to 60 s without, and the
rebuild took 61 and 65 s against 73 to 78 s. So the state saves about 15 s of a
roughly 60 s compile, and nothing else in the rebuild moves. A third state-on
pass took 105 s to compile on a loaded host and is left out of that comparison.

rustc's own pass timings, from plain Cargo with and without incremental state,
show where that goes. `run-mise-passes-linux.sh` rebuilt the child commit twice,
in opposite order ([logs](mise-passes/passes.tgz)):

| `mise` rebuild, two runs | with state | without |
| --- | ---: | ---: |
| Everything but linking | 15 s, 18 s | 38 s, 34 s |
| Type and borrow checking | under 1 s | about 19 s |
| Code generation | 9 s, 10 s | 12 s, 9 s |
| Linker | 24 s, 37 s | 45 s, 22 s |

State removes the front-end work. It leaves code generation where it was, and
the linker runs in full either way. Linker time followed run order rather than
mode, so it is host noise here, and it is the largest single cost that state
cannot remove.

## hk cold overhead

kache cold took 183-228 s against a 40 s median for plain Cargo. The time is daemon CPU
in the header availability-probe analysis on cold `cc` misses, not store writes
or process startup. The size of the cost depends on concurrency: those lane
figures had up to 34 units in flight, and at 8 jobs the same cold build took
90 to 96 s against 52 to 54 s for Cargo and 57 to 60 s for mbx. Evidence and the candidate fix are in
[hk-cold-overhead/ATTRIBUTION.md](hk-cold-overhead/ATTRIBUTION.md). Production
code is unchanged; the fix belongs to MBX-04.

## Dropped cache entries under load

In one of the seven `aube-mid` kache cold builds, seven entries were not stored:
`publication failed after 5 retries: database is locked`. The build succeeded,
and those seven units missed on the rebuild (14 misses against 7 in the other
passes). No kache pass in `eza`, `aube`, `hk` or the partial mise matrix logged
it. In the `mise` lane one build-script result was refused for the same reason
after 21 s (`03-base`). The engine's `max_errors` assertion does not count store
errors, so neither lane reported a failure. The errors and the lost hits are in
those lanes' `logs.tgz`. This is a reliability gap for MBX-04, not only a speed
one.

## Upstream's PR #1086 claims

The `mise` and `aube` lanes build upstream's parent and child trees with
`cargo build --locked` ([pins](../pins.md)). They do it on one host with a kept
store and a fresh target, not on fresh runners with a cache action, so they say
nothing about upstream's restore-phase or target-restore results.

- The time-varying build script. Confirmed: whenever `mise`'s script reruns, its
  own crate recompiles. A cache avoids that by restoring the recorded run, which
  kache does only above the open-file limit described earlier.
- Registry timestamps. Not reproduced in this shape. `hk` was rebuilt at its
  seed commit with a fresh target, once with the unpacked registry retained and
  once with `registry/src` deleted and fetched again
  ([records](registry-mtime/), two samples each). kache and mbx missed nothing
  in either, and rebuilt in 0.7 to 1.9 s. This Cargo gives crate files the
  timestamps in the crate archive, so extracting again moves only directory and
  change times. Changed file timestamps and restored target directories are
  still untested and belong to MBX-02.

## Disk and transfer

Three different quantities were being compared:

- At rest. Neither tool compresses its store: mbx's content store holds raw
  rlibs, rmetas and JSON. `du` sizes are comparable as allocated bytes.
- Transfer. Each pass records `tar | zstd -3` of its cache, which is what a CI
  cache step would upload.
- State. mbx's shared incremental state is in the first two. With it off, mbx's
  cache is about the size of kache's.

kache offers no shared incremental state, so the smaller kache cache is not a
like-for-like win against state-on mbx. kache's archive was 38 to 82% smaller
than state-on mbx's and within 5% of state-off mbx's.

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
success; their hit and miss counts are recorded. A restore that fails and
reruns the real work passes all of these, as `mise` shows. Built binaries are not run,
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
- Free space on `/` fell below the 150 GiB floor during the `aube` and
  `aube-mid` lanes, to about 121 GiB, mostly from other lanes' files. The
  `aube-mid` driver was then paused for about 40 minutes in sample 3, after that
  sample's kache and mbx passes had run back to back. Later passes waited for
  free space before starting.
- The hk cargo supplement reports `cargo 1.102.0-nightly`. The driver read the
  version outside the checkout; the builds ran in it, under its 1.100.1
  toolchain file.
