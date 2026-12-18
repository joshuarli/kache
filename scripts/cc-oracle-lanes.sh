#!/bin/sh
# Run the C/C++ differential oracle as concurrent lanes and fail if any lane fails.
#
#   cc-oracle-lanes.sh [plan]
#
# Environment: ORACLE KACHE CCACHE OUT (paths), TOOLCHAINS (default cc), CASES and
# PROFILES (optional filters), BASE (1 runs the blocking cohort), CONTROLS (negative
# controls to run), JOBS (concurrent lanes, default 1).
#
# With one job each of the cohort and every control is a single oracle process. With
# more, the cohort splits into one lane per toolchain and profile, and each control
# into one lane per toolchain; a control is not split by profile because some inject
# into one profile only and an empty lane would report the control undetected. Lanes
# are independent oracle runs over disjoint selections, so together they cover what
# the single process would. "plan" prints the lanes without running them.
set -eu

die() {
  echo "cc-oracle-lanes: $*" >&2
  exit 2
}

each_arg() {
  flag=$1
  shift
  for value in "$@"; do
    printf ' %s %s' "$flag" "$value"
  done
}

lane_list() {
  # shellcheck disable=SC2086
  set -- $TOOLCHAINS
  toolchains=$*
  # shellcheck disable=SC2086
  cases=$(each_arg --case $CASES)
  # shellcheck disable=SC2086
  filters=$(each_arg --profile $PROFILES)
  # shellcheck disable=SC2086
  for control in $CONTROLS; do
    if [ "$JOBS" -le 1 ]; then
      # shellcheck disable=SC2086
      echo "control-$control --negative-control $control$(each_arg --toolchain $toolchains)$cases$filters"
    else
      for toolchain in $toolchains; do
        echo "control-$control-$toolchain --negative-control $control --toolchain $toolchain$cases$filters"
      done
    fi
  done
  if [ "$BASE" = 1 ]; then
    if [ "$JOBS" -le 1 ]; then
      # shellcheck disable=SC2086
      echo "base$(each_arg --toolchain $toolchains)$cases$filters"
    else
      profiles=${PROFILES:-transparent reproducible}
      for toolchain in $toolchains; do
        for profile in $profiles; do
          echo "base-$toolchain-$profile --toolchain $toolchain --profile $profile$cases"
        done
      done
    fi
  fi
}

lane() {
  # shellcheck disable=SC2086
  set -- $1
  label=$1
  shift
  started=$(date +%s)
  status=0
  if [ "$JOBS" -le 1 ]; then
    "$ORACLE" --kache "$KACHE" --ccache "$CCACHE" --out "$OUT" "$@" || status=$?
  else
    "$ORACLE" --kache "$KACHE" --ccache "$CCACHE" --out "$OUT" "$@" > "$LOGS/$label.log" 2>&1 || status=$?
  fi
  echo "cc-oracle-lanes: $label exited $status after $(($(date +%s) - started))s"
  return "$status"
}

: "${TOOLCHAINS:=cc}" "${CASES:=}" "${PROFILES:=}" "${BASE:=0}" "${CONTROLS:=}" "${JOBS:=1}"
case "$JOBS" in '' | *[!0-9]*) die "JOBS must be a number, not $JOBS" ;; esac

if [ "${1:-}" = lane ]; then
  lane "$2"
  exit
fi

planned=$(lane_list)
[ -n "$planned" ] || die "nothing to run: set BASE=1 or CONTROLS"
if [ "${1:-}" = plan ]; then
  printf '%s\n' "$planned"
  exit 0
fi

: "${ORACLE:?ORACLE is required}" "${KACHE:?KACHE is required}" "${CCACHE:?CCACHE is required}" "${OUT:?OUT is required}"
LOGS=$OUT/lane-logs
rm -rf "$LOGS"
mkdir -p "$LOGS"
export ORACLE KACHE CCACHE OUT LOGS JOBS

status=0
xargs -P "$JOBS" -I '{}' sh "$0" lane '{}' <<LANES || status=$?
$planned
LANES

if [ "$JOBS" -gt 1 ]; then
  for log in "$LOGS"/*.log; do
    label=${log##*/}
    label=${label%.log}
    [ -z "${CI:-}" ] || echo "::group::$label"
    cat "$log"
    [ -z "${CI:-}" ] || echo "::endgroup::"
  done
fi
[ "$status" -eq 0 ] || echo "cc-oracle-lanes: a lane failed (xargs status $status)" >&2
exit "$status"
