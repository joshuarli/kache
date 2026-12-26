#!/bin/sh
# Lets a push to main skip the CI jobs that a pull request run already passed on the same tree.
#
#   reuse.sh tree
#   reuse.sh find REPOSITORY SHA WORKFLOW PREFIX VERDICT_JOB JOB_PREFIX...
#
# `tree` prints `tree=TREE` for the checked-out commit. A pull request run of WORKFLOW uploads an
# artifact named PREFIX-TREE for the merge it tests. `find` prints `run=ID` when such an artifact
# names the tree of commit SHA and the run that uploaded it tested SHA or one of its parents, came
# from a branch of REPOSITORY, its VERDICT_JOB and every job whose name starts with a JOB_PREFIX
# succeeded (at least one job per prefix), and it completed with success or still runs the jobs
# that VERDICT_JOB does not wait for. Otherwise, and when any query fails, it prints
# `run=` so the push runs in full. Needs gh and GH_TOKEN with actions: read.
set -eu

tree() {
  id=$(git rev-parse 'HEAD^{tree}')
  printf 'tree=%s\n' "$id"
}

# Succeeds when each job-name prefix matches at least one job and every job it matches succeeded.
# The listing is one "CONCLUSION<TAB>NAME" line per job.
jobs_passed() {
  listing=$1
  shift
  for need in "$@"; do
    awk -F'\t' -v need="$need" 'index($2, need) == 1 { n++; if ($1 != "success") bad++ } END { exit !(n > 0 && bad == 0) }' <<LISTING || return 1
$listing
LISTING
  done
}

# Prints the run to reuse, or nothing.
reusable() {
  repository=$1
  sha=$2
  workflow=$3
  prefix=$4
  shift 4
  commit=$(gh api "repos/$repository/git/commits/$sha" --jq '[.tree.sha] + [.parents[].sha] | join(" ")') || return 1
  tree_id=${commit%% *}
  commits="$sha ${commit#* }"
  listing=$(gh api "repos/$repository/actions/artifacts?name=$prefix-$tree_id&per_page=100" \
    --jq '.artifacts[] | select(.expired | not) | select(.workflow_run.head_repository_id == .workflow_run.repository_id) | "\(.workflow_run.id) \(.workflow_run.head_sha)"') || return 1
  candidates=$(sort -rn <<LISTING
$listing
LISTING
  )
  while read -r id head; do
    [ -n "$id" ] || continue
    case " $commits " in *" $head "*) ;; *) continue ;; esac
    info=$(gh api "repos/$repository/actions/runs/$id" \
      --jq '[.path, .event, .status, .conclusion, .head_sha, .repository.full_name, (.head_repository.full_name // "")] | join(" ")' </dev/null) || return 1
    case "$info" in
      "$workflow pull_request completed success $head $repository $repository") ;;
      "$workflow pull_request in_progress  $head $repository $repository") ;;
      "$workflow pull_request queued  $head $repository $repository") ;;
      *) continue ;;
    esac
    jobs=$(gh api --paginate "repos/$repository/actions/runs/$id/jobs?filter=latest&per_page=100" \
      --jq '.jobs[] | "\(.conclusion // "none")\t\(.name)"' </dev/null) || return 1
    if jobs_passed "$jobs" "$@"; then
      printf '%s\n' "$id"
      return 0
    fi
  done <<CANDIDATES
$candidates
CANDIDATES
}

lookup() {
  if found=$(reusable "$@"); then
    if [ -n "$found" ]; then
      echo "run $found already tested this tree" >&2
    else
      echo "no passing pull request run of $3 tested this tree" >&2
    fi
    printf 'run=%s\n' "$found"
  else
    echo "the lookup failed; running in full" >&2
    printf 'run=\n'
  fi
}

case "${1:-}" in
  tree) [ "$#" -eq 1 ] || { echo "usage: reuse.sh tree" >&2; exit 2; }; tree ;;
  find) [ "$#" -ge 7 ] || { echo "usage: reuse.sh find REPOSITORY SHA WORKFLOW PREFIX VERDICT_JOB JOB_PREFIX..." >&2; exit 2; }; shift; lookup "$@" ;;
  *) echo "usage: reuse.sh tree | find REPOSITORY SHA WORKFLOW PREFIX VERDICT_JOB JOB_PREFIX..." >&2; exit 2 ;;
esac
