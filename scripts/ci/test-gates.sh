#!/bin/sh
# Prove that the gates and scripts the repository names are run by something.
#
#   - every goal `make check` runs is run by a workflow (a workflow job may carry several);
#   - every test script is run by a make target or a workflow;
#   - every other script is reachable from a Makefile recipe, a workflow, a doc, or source that is
#     not itself a script, directly or through a script that is.
set -eu

root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"
status=0
bad() {
  echo "test-gates: $*" >&2
  status=1
}

goals=$(sed -n 's/^check:[[:space:]]*//p' Makefile)
[ -n "$goals" ] || { echo "test-gates: the Makefile has no check goal" >&2; exit 2; }
for goal in $goals; do
  grep -Eq "(^|[[:space:]])make[[:space:]]([^#]*[[:space:]])?$goal([[:space:]]|\$)" .github/workflows/*.yml ||
    bad "make check runs $goal but no workflow does"
done

scripts=$(git ls-files scripts | grep -v '^scripts/bench/' | grep -v '\.txt$' || true)
tests=$(printf '%s\n' "$scripts" | grep -E '^scripts/(ci/)?test-' || true)
callers=$(printf '%s\n' "$scripts" | grep -v -E '^scripts/(ci/)?test-' || true)

for f in $tests; do
  name=${f#scripts/}
  grep -Fq -e "$name" Makefile .github/workflows/*.yml || bad "$f is run by no make target or workflow"
done

live=
named_by_live() {
  for g in $live; do
    ! grep -Fq -e "$1" "$g" || return 0
  done
  return 1
}
pending=$callers
progress=1
while [ "$progress" -eq 1 ]; do
  progress=0
  still=
  for f in $pending; do
    name=${f##*/}
    if git grep -Fq -e "$name" -- . ':!TODO.md' ':!scripts' ||
      git grep -Fq -e "$name" -- scripts/bench ||
      named_by_live "$name"; then
      live="$live $f"
      progress=1
    else
      still="$still $f"
    fi
  done
  pending=$still
done
for f in $pending; do
  bad "$f has no caller: no recipe, workflow, doc or live script names it"
done
exit "$status"
