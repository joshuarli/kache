#!/bin/sh
# Maps the paths a change touches to the CI job groups that must run.
#
#   changes.sh paths TABLE          changed paths on stdin, one per line
#   changes.sh diff TABLE BASE HEAD paths that differ between two commits
#   changes.sh ci TABLE             the pull request's own change, or everything
#
# TABLE is the one checked-in table (scripts/ci/changed-paths.txt). Each mode prints one
# `GROUP=true` or `GROUP=false` line per group the table declares, ready for $GITHUB_OUTPUT.
#
# `ci` diffs a pull request's merge commit against its first parent, the base branch tip it was
# merged into, which is the change since the merge base. A push is diffed against the tip it
# replaced ($CHANGES_BEFORE, the event's `before`) when that tip is its first parent, which is how
# a merged pull request or a single commit lands, and this workflow's push run on that tip passed.
# A filtered push therefore reports green only on top of a green tip, so it cannot hide a red main.
# Any other event, a push of several commits or a force-push, a tip whose run failed, is still
# running or cannot be looked up, a failed diff and a path no rule names all turn every group on: a
# filter that cannot tell what changed runs everything. The lookup needs gh and GH_TOKEN with
# actions: read.
set -eu

die() {
  echo "changes.sh: $*" >&2
  exit 2
}

# Reads the table into $groups (the declared group names) and $rules (one "PATTERN GROUPS" per line),
# and rejects a rule that is malformed or names a group the table does not declare.
load_table() {
  [ -r "$1" ] || die "cannot read the table $1"
  body=$(sed -e 's/[[:space:]]*#.*$//' -e '/^[[:space:]]*$/d' "$1")
  groups=$(printf '%s\n' "$body" | awk '$1 == "@groups" { for (i = 2; i <= NF; i++) printf "%s ", $i }')
  rules=$(printf '%s\n' "$body" | awk '$1 != "@groups"')
  [ -n "$groups" ] || die "$1 declares no @groups"
  while read -r pattern effect extra; do
    [ -n "$pattern" ] || continue
    [ -z "$extra" ] || die "$1: a rule is PATTERN GROUPS, not: $pattern $effect $extra"
    [ -n "$effect" ] || die "$1: the rule for $pattern names no groups"
    case $effect in
      '-' | '*') ;;
      *)
        for group in $(printf '%s' "$effect" | tr ',' ' '); do
          case " $groups " in
            *" $group "*) ;;
            *) die "$1: the rule for $pattern names the undeclared group $group" ;;
          esac
        done
        ;;
    esac
  done <<RULES
$rules
RULES
}

# Prints "GROUP=true|false" for each declared group; $1 is the comma-joined groups that were hit.
report() {
  for group in $groups; do
    case ",$1," in
      *,'*',* | *",$group,"*) echo "$group=true" ;;
      *) echo "$group=false" ;;
    esac
  done
}

# Reads paths on stdin. The first rule whose pattern matches a path decides the groups it touches;
# a path no rule matches touches every group. A pattern is a shell glob in which * also crosses /.
paths() {
  load_table "$1"
  hit=
  while IFS= read -r path; do
    [ -n "$path" ] || continue
    effect='*'
    while read -r pattern groups_of; do
      [ -n "$pattern" ] || continue
      # shellcheck disable=SC2254
      case $path in
        $pattern)
          effect=$groups_of
          break
          ;;
      esac
    done <<RULES
$rules
RULES
    hit="$hit,$effect"
  done
  report "$hit"
}

everything() {
  load_table "$1"
  report '*'
}

diff_paths() {
  # --no-renames lists both sides of a move, so a file moved out of a covered directory still counts.
  if changed=$(git -c core.quotepath=off diff --name-only --no-renames "$2" "$3"); then
    printf '%s\n' "$changed" | paths "$1"
  else
    echo "changes.sh: git diff $2 $3 failed; running everything" >&2
    everything "$1"
  fi
}

# Succeeds when the newest push run of this workflow ($GITHUB_WORKFLOW_REF) on commit $1 completed
# with success.
passed_on() {
  workflow=${GITHUB_WORKFLOW_REF:-}
  workflow=${workflow#"${GITHUB_REPOSITORY:-}/"}
  workflow=${workflow%%@*}
  [ -n "${GITHUB_REPOSITORY:-}" ] && [ -n "$workflow" ] || return 1
  runs=$(gh api "repos/$GITHUB_REPOSITORY/actions/runs?head_sha=$1&event=push&per_page=100" \
    --jq ".workflow_runs[] | select(.path == \"$workflow\") | \"\(.status) \(.conclusion)\"" </dev/null) || return 1
  [ "$(printf '%s\n' "$runs" | head -n 1)" = 'completed success' ]
}

ci() {
  case ${GITHUB_EVENT_NAME:-} in
    pull_request)
      if git rev-parse --verify --quiet 'HEAD^2' >/dev/null; then
        diff_paths "$1" 'HEAD^1' HEAD
        return
      fi
      ;;
    push)
      parent=$(git rev-parse --verify --quiet 'HEAD^1' || true)
      if [ -n "$parent" ] && [ "$parent" = "${CHANGES_BEFORE:-}" ]; then
        if passed_on "$parent"; then
          diff_paths "$1" "$parent" HEAD
          return
        fi
        echo "changes.sh: this workflow has no passing push run on $parent; running everything" >&2
        everything "$1"
        return
      fi
      ;;
  esac
  echo "changes.sh: neither a pull request merge commit nor a push onto the previous tip; running everything" >&2
  everything "$1"
}

usage() {
  echo "usage: changes.sh paths TABLE | diff TABLE BASE HEAD | ci TABLE" >&2
  exit 2
}

[ "$#" -ge 2 ] || usage
mode=$1
shift
case $mode in
  paths) [ "$#" -eq 1 ] || usage; paths "$1" ;;
  diff) [ "$#" -eq 3 ] || usage; diff_paths "$1" "$2" "$3" ;;
  ci) [ "$#" -eq 1 ] || usage; ci "$1" ;;
  *) usage ;;
esac
