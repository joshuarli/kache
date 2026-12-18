#!/bin/sh
# Split the workspace tests across CI shards by measured duration.
#
#   test-shard.sh plan COUNT              print "SHARD ITEM WEIGHT" for every item
#   test-shard.sh check COUNT             fail unless the shards run every item exactly once
#   test-shard.sh run SHARD COUNT CMD...  run CMD with the cargo selection of one shard
#
# Items are the lib and bin unit tests of every workspace member, and each
# integration test file, named by its file stem. Every shard selects the whole
# workspace, so cargo resolves features exactly as for the unsharded run. Weights come from
# test-shard-weights.txt; a test without a weight lands in exactly one shard at the
# default weight. CMD is the cargo test command up to its selection flags.
set -eu

root=$(cd "$(dirname "$0")/../.." && pwd)
weights="$root/scripts/ci/test-shard-weights.txt"
default_weight=2

die() {
  echo "test-shard: $*" >&2
  exit 2
}

items() {
  echo lib
  stems=$(for f in "$root"/tests/*.rs "$root"/crates/*/tests/*.rs; do
    f=${f##*/}
    echo "${f%.rs}"
  done)
  sort -u <<STEMS
$stems
STEMS
}

guard() {
  for f in "$root"/tests/*/main.rs "$root"/crates/*/tests/*/main.rs; do
    [ ! -e "$f" ] || die "$f is outside tests/*.rs and is not sharded; extend scripts/ci/test-shard.sh"
  done
  for f in "$root"/Cargo.toml "$root"/crates/*/Cargo.toml; do
    if grep -q -E '^(\[\[test\]\]|autotests)' "$f"; then
      die "$f declares test targets that are not sharded; extend scripts/ci/test-shard.sh"
    fi
  done
  known=$(items)
  while read -r name _; do
    case "$name" in '' | '#'*) continue ;; esac
    printf '%s\n' "$known" | grep -q -x -F "$name" || die "$name in test-shard-weights.txt is not a test item"
  done < "$weights"
}

plan() {
  guard
  names=$(items)
  assigned=$(awk -v count="$1" -v default_weight="$default_weight" -v weights="$weights" '
    BEGIN {
      while ((getline line < weights) > 0) {
        if (line ~ /^#/ || line == "") continue
        split(line, f, " ")
        w[f[1]] = f[2]
      }
      for (s = 1; s <= count; s++) load[s] = 0
    }
    { name[NR] = $0; weight[NR] = ($0 in w) ? w[$0] : default_weight }
    END {
      n = NR
      for (i = 1; i <= n; i++) order[i] = i
      for (i = 2; i <= n; i++) {
        k = order[i]
        for (j = i - 1; j >= 1; j--) {
          o = order[j]
          if (weight[o] > weight[k] || (weight[o] == weight[k] && name[o] < name[k])) break
          order[j + 1] = o
        }
        order[j + 1] = k
      }
      for (i = 1; i <= n; i++) {
        k = order[i]
        best = 1
        for (s = 2; s <= count; s++) if (load[s] < load[best]) best = s
        load[best] += weight[k]
        print best, name[k], weight[k]
      }
    }' <<ITEMS
$names
ITEMS
  )
  sort -k1,1n -k3,3nr -k2,2 <<ASSIGNED
$assigned
ASSIGNED
}

check() {
  planned=$(plan "$1")
  planned_names=$(awk '{ print $2 }' <<PLANNED | sort
$planned
PLANNED
  )
  expected=$(items | sort)
  [ "$planned_names" = "$expected" ] || die "the $1 shards do not run every item exactly once"
  echo "test-shard: $1 shards run $(printf '%s\n' "$expected" | wc -l | tr -d ' ') items exactly once"
}

run() {
  shard=$1
  count=$2
  shift 2
  [ "$shard" -ge 1 ] && [ "$shard" -le "$count" ] || die "shard $shard is outside 1..$count"
  planned=$(plan "$count")
  selection=
  while read -r s name weight; do
    [ "$s" = "$shard" ] || continue
    echo "test-shard: shard $shard/$count runs $name (weight $weight)"
    case "$name" in
      lib) selection="$selection --lib --bins" ;;
      *) selection="$selection --test $name" ;;
    esac
  done <<PLANNED
$planned
PLANNED
  [ -n "$selection" ] || die "shard $shard/$count has no tests"
  # shellcheck disable=SC2086
  "$@" --workspace $selection
}

case "${1:-}" in
  plan) [ "$#" -eq 2 ] || die "usage: plan COUNT"; plan "$2" ;;
  check) [ "$#" -eq 2 ] || die "usage: check COUNT"; check "$2" ;;
  run) [ "$#" -ge 4 ] || die "usage: run SHARD COUNT CMD..."; shift; run "$@" ;;
  *) die "usage: test-shard.sh plan|check|run" ;;
esac
