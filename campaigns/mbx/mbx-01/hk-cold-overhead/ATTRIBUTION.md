# hk kache cold overhead: where it goes

The MBX-01 hk lane measured kache cold at 183-228 s against a 40 s median
for plain Cargo. That lane was unpinned, with up to 34 units in flight. At 8
jobs the same cold build took 90-96 s against 52-54 s
([registry-mtime](../registry-mtime/)), so the cost grows with concurrency,
which fits the allocator-lock contention below; no run varied only the job
count. The cost is CPU in the kache daemon, spent on each cold `cc` miss in the
header availability-probe analysis: `cc_header_probe_pastes_are_resolved`,
reached from `cc_shadowing`. It is not store writes and not process startup.

The reproduction and the causal test ran on fork revision `b4aeca6c`,
threadripper (Alpine musl, ext4), 8 CPUs (`taskset -c 8-15`, 8 Cargo jobs), rustc 1.100.1, host busy
(`perf-gate-ready` exit 75 before and after; load 13-28). Busy host: paired
ratios. Absolute walls are not claims.

## Elimination

From the recorded hk lane reports (kache cold, sample 0, 927 units, summed
across concurrent units):

| Phase | Summed time |
| --- | ---: |
| key | 4405 s |
| store | 98 s |
| permit wait | 40 s |
| startup | 8 s |
| unattributed | 87 s |

573 of the 927 units are C or assembly and carry 4514 s of the 4638 s summed
overhead. `aws-lc-sys` dominates: the 369 traced units under its build
directory have a median `key` of 11.5 s, against 0.4 s for the 206 under
`libgit2-sys`. For comparison, mbx's cold hk pass reported 5.9 s summed `key`
and 33 s `store`.

Building `aws-lc-sys` alone reproduces it. The wrapper's own phase trace
([phase-trace.tsv](phase-trace.tsv)) puts 337 s of 400 s summed `cc` time in
`cc_shadowing`, against 26 s in compilers and 18 s preprocessing. A single-job
build still spends 110 ms median per unit there.

A `perf` sample of the daemon during that build is dominated by musl's
allocator lock (`__lock`, `__unlock`, `malloc`, `free`: about 60%), then
`regex_lite` compilation and matching and `cc_paste_use_can_name_probe`.

## Causal test

Two release builds of `b4aeca6c`, identical except that B returns early from
`cc_header_probe_pastes_are_resolved`. That is unsound and was built only to
time it; it is not committed. Five interleaved rounds building `aws-lc-sys`
(381 units, all misses in both, 0 errors), each in a fresh cache:

| Median of 5 (range) | cargo | A: pinned source | B: paste analysis skipped |
| --- | ---: | ---: | ---: |
| wall s | 12.2 (10.6-46.4) | 102.6 (82.8-171.0) | 27.5 (21.3-28.7) |
| client CPU s | 38 (33-45) | 66 (55-78) | 84 (68-90) |
| daemon CPU s | 0 | 461 (422-557) | 28 (23-30) |

B/A per pair: daemon CPU 0.061 (0.050-0.069), wall 0.26 (0.16-0.32). Raw rows:
[attribution-rounds.txt](attribution-rounds.txt).

So the paste analysis is about 94% of daemon CPU and about three quarters of
the cold wall on this unit set. It is paid once per distinct read set: a later
hit reads the recorded resolution and skips it.

## What remains

B is still about twice plain Cargo in wall and about three times in total CPU,
so the paste analysis is the largest part of the cold overhead, not all of it.
This note does not attribute the remainder.

## Candidate fix, for MBX-04

The analysis recompiles a regular expression for every header paste pattern
and every paste forwarder use, for every unit, across the dialect modes, and
allocates heavily while several daemon threads contend on one allocator lock.
Its inputs are mostly the same headers from unit to unit. Caching compiled
patterns or per-header results, or matching literal prefix and suffix without
a regex, would remove the repeated work without changing what is refused. Any
change needs the existing probe tests and the C/C++ oracle.
