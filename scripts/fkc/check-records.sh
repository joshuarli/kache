#!/bin/sh
set -eu

records=${1:?usage: check-records.sh RECORDS_DIRECTORY}

awk -F '\t' '
  $1 == "kp-seed" && $2 == "hit_miss" && $3 == "hit=0 miss=25 warn=0" { seed = 1 }
  $1 == "kp-restore" && $2 == "hit_miss" && $3 == "hit=25 miss=0 warn=0" { restore = 1 }
  $1 == "kp-control-empty" && $2 == "hit_miss" && $3 == "hit=0 miss=25 warn=0" { empty = 1 }
  $1 == "kp-restore-vs-seed" && $3 == "identical n=42" { seed_equal = 1 }
  END { if (!seed || !restore || !empty || !seed_equal) exit 1 }
' "$records/slice-kp-control.tsv" || { printf '%s\n' 'invalid hit or seed comparison records' >&2; exit 1; }

awk '
  NR == FNR { if ($1 in oracle) exit 1; oracle[$1] = $2; count++; next }
  !($1 in oracle) || ($1 in seen) { exit 1 }
  { seen[$1] = 1; restored++; if (oracle[$1] != $2) { differences++; print $1 } }
  END { if (count != 42 || restored != 42 || differences != 4) exit 1 }
' "$records/kp-oracle.sums" "$records/kp-restore.sums" || { printf '%s\n' 'invalid artifact comparison' >&2; exit 1; }

awk -F '\t' '
  NR == 1 { next }
  $9 != 25 || $10 != 0 || $11 !~ /8_passed;_0_failed/ { invalid = 1 }
  $3 == "S" { stock[$1] = $5 + $6; s++ }
  $3 == "P" { provider[$1] = $5 + $6; p++ }
  END {
    if (invalid || s != 6 || p != 6) exit 1
    for (i = 0; i < 6; i++) {
      if (!(i in stock) || !(i in provider) || stock[i] <= 0) exit 1
      ratio[i] = provider[i] / stock[i]
      if (ratio[i] <= 1) exit 1
    }
    for (i = 1; i < 6; i++)
      for (j = i; j > 0 && ratio[j] < ratio[j-1]; j--) {
        t = ratio[j]; ratio[j] = ratio[j-1]; ratio[j-1] = t
      }
    printf "paired provider/Forge CPU ratio: median %.2f, range %.2f–%.2f\n", (ratio[2]+ratio[3])/2, ratio[0], ratio[5]
  }
' "$records/cost.tsv" || { printf '%s\n' 'invalid paired results' >&2; exit 1; }
