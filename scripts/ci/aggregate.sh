#!/bin/sh
# The one result of a workflow's jobs, for a required check that always reports.
#
#   aggregate.sh JOB=RESULT...      RESULT is the `needs.JOB.result` of each job the check waits for
#
# Passes when every job succeeded or was skipped. A skip is how the path filter, the reuse lookup
# and a disabled macOS runner leave a job out, and a job that an upstream failure skipped sits behind
# that failure, which is listed too and fails the check. Anything else fails: failure, cancelled, an
# empty result, and a list with no jobs at all.
set -eu

[ "$#" -gt 0 ] || { echo "usage: aggregate.sh JOB=RESULT..." >&2; exit 2; }

status=0
for entry in "$@"; do
  case $entry in
    ?*=*) ;;
    *)
      echo "aggregate.sh: $entry is not JOB=RESULT" >&2
      exit 2
      ;;
  esac
  job=${entry%%=*}
  result=${entry#*=}
  case $result in
    success | skipped) echo "ok: $job $result" ;;
    *)
      echo "not ok: $job ${result:-has no result}" >&2
      status=1
      ;;
  esac
done
exit "$status"
