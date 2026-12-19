#!/bin/sh
# Prove the path filter and the result aggregator.
#
#   - scripts/ci/changes.sh maps changed paths to job groups from scripts/ci/changed-paths.txt: prose
#     and tickets run nothing, source, the lockfile, workflows and the table itself run everything, and
#     a path no rule names runs everything;
#   - a pull request's merge commit is diffed against the base it was merged into, a push against the
#     tip it replaced when that tip is its parent and its push run passed, any other event or push
#     runs everything, and a move out of a covered path counts;
#   - scripts/ci/aggregate.sh passes on success and skips and fails on anything else;
#   - ci.yml's result job waits for, and reports, every other job, and each job gates on the filter.
set -eu

root=$(cd "$(dirname "$0")/../.." && pwd)
changes="$root/scripts/ci/changes.sh"
aggregate="$root/scripts/ci/aggregate.sh"
table="$root/scripts/ci/changed-paths.txt"
scratch=${TMPDIR:-/tmp}/kache-test-changes.$$
trap 'rm -rf "$scratch"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
mkdir -p "$scratch"

failures=0
fail() {
  echo "test-changes: $*" >&2
  failures=$((failures + 1))
}

# expect LABEL WANT PATH...: the real table's code group for a change of exactly these paths.
expect() {
  label=$1
  want=$2
  shift 2
  got=$(printf '%s\n' "$@" | "$changes" paths "$table")
  [ "$got" = "code=$want" ] || fail "$label: want code=$want, got $got"
}

expect 'a ticket edit' false TODO.md
expect 'agent instructions and license' false AGENTS.md LICENSE
expect 'the readme' false README.md
expect 'the roadmap and charter' false docs/roadmap.md docs/charter.md
expect 'a guide page' false docs/getting-started/quick-start.mdx
expect 'the docs navigation' false docs/meta.json docs/how-it-works/meta.json
expect 'a crate readme' false crates/kache-store/README.md
expect 'a scenario readme' false scenarios/README.md
expect 'a campaign note' false campaigns/mbx/pins.md
expect 'several prose files' false TODO.md docs/roadmap.md README.md
expect 'no paths' false
expect 'a root source file' true src/main.rs
expect 'a crate source file' true crates/kache-store/src/store.rs
expect 'a test file' true tests/cli_reference_test.rs
expect 'a fixture' true test-projects/cc-autotools/configure.ac
expect 'a fixture readme' true test-projects/cc-autotools/README.md
expect 'the lockfile' true Cargo.lock
expect 'the root manifest' true Cargo.toml
expect 'a crate manifest' true crates/kache-store/Cargo.toml
expect 'the toolchain pin' true rust-toolchain.toml
expect 'cargo config' true .cargo/config.toml
expect 'the builder image' true Dockerfile
expect 'the Makefile' true Makefile
expect 'a ci workflow' true .github/workflows/ci.yml
expect 'the lint workflow' true .github/workflows/lint.yml
expect 'the tool lock' true .github/tools.lock.json
expect 'the filter table' true scripts/ci/changed-paths.txt
expect 'the filter script' true scripts/ci/changes.sh
expect 'a script' true scripts/check-docs.sh
expect 'the command reference a test includes' true docs/commands/reference.mdx
expect 'a schema a test includes' true docs/commands/report.schema.json
expect 'the readme a crate documents itself from' true crates/kache-daemon/README.md
expect 'a path no rule names' true brand-new-file.xyz
expect 'prose with one source file' true TODO.md src/main.rs
expect 'a path with a space' true 'campaigns/cpp/oracle/cc-depfile-escape/source/sp ace/h h.h'

# A synthetic table: groups apply by list, - touches none, the first match wins, and nothing named is every group.
cat > "$scratch/two.txt" <<'TABLE'
@groups app site
app/* app   # a comment
site/* site
notes/keep.md app,site
notes/* -
TABLE
two() {
  printf '%s\n' "$@" | "$changes" paths "$scratch/two.txt" | tr '\n' ' '
}
[ "$(two app/a)" = 'app=true site=false ' ] || fail "an app path: $(two app/a)"
[ "$(two site/a)" = 'app=false site=true ' ] || fail "a site path: $(two site/a)"
[ "$(two notes/other.md)" = 'app=false site=false ' ] || fail "a note: $(two notes/other.md)"
[ "$(two notes/keep.md)" = 'app=true site=true ' ] || fail "a kept note: $(two notes/keep.md)"
[ "$(two other)" = 'app=true site=true ' ] || fail "an unnamed path: $(two other)"

# A malformed table stops the job rather than guessing.
printf '@groups a\nx/* b\n' > "$scratch/undeclared.txt"
printf 'x/* a\n' > "$scratch/nogroups.txt"
printf '@groups a\nx/* a extra\n' > "$scratch/extra.txt"
printf '@groups a\nx/*\n' > "$scratch/bare.txt"
for bad in undeclared nogroups extra bare; do
  if out=$(echo x/y | "$changes" paths "$scratch/$bad.txt" 2>&1); then
    fail "the $bad table was accepted: $out"
  fi
done
if out=$("$changes" paths "$scratch/missing.txt" </dev/null 2>&1); then fail "a missing table was accepted: $out"; fi

# Git: a pull request's merge commit against its base, and the fail-closed paths.
repo="$scratch/repo"
mkdir -p "$repo"
git() { command git -C "$repo" -c user.name=t -c user.email=t@example.com -c commit.gpgsign=false "$@"; }
git init -q -b main
mkdir -p "$repo/src" "$repo/docs"
echo 'fn main() {}' > "$repo/src/main.rs"
echo 'notes' > "$repo/TODO.md"
echo 'doc' > "$repo/docs/roadmap.md"
git add -A
git commit -q -m base

# merge_pr BRANCH starts BRANCH from main; land BRANCH then merges it with a merge commit, as GitHub tests a pull request.
merge_pr() {
  git checkout -q main
  git checkout -q -b "$1"
}
land() {
  git checkout -q main
  git merge -q --no-ff -m "merge $1" "$1"
}
ci() {
  (cd "$repo" && PATH="$scratch/bin:$PATH" GITHUB_REPOSITORY=o/r GITHUB_WORKFLOW_REF=o/r/.github/workflows/ci.yml@refs/heads/main \
    GITHUB_EVENT_NAME=${2:-pull_request} CHANGES_BEFORE=${3:-} "$changes" ci "$table" 2>/dev/null | tr '\n' ' ')
}
# A gh that answers the run lookup for $FAKE_GH_SHA with $FAKE_GH_RUNS (the lines the real --jq prints,
# newest run first) and exits $FAKE_GH_EXIT; it checks that the query names the commit and the workflow.
mkdir -p "$scratch/bin"
cat > "$scratch/bin/gh" <<'GH'
#!/bin/sh
[ "${FAKE_GH_EXIT:-0}" -eq 0 ] || exit "$FAKE_GH_EXIT"
case "$2" in *"head_sha=${FAKE_GH_SHA:-}&event=push"*) ;; *) exit 0 ;; esac
case "$4" in *'select(.path == ".github/workflows/ci.yml")'*) ;; *) exit 0 ;; esac
printf '%s\n' "${FAKE_GH_RUNS:-}"
GH
chmod +x "$scratch/bin/gh"
FAKE_GH_EXIT=0
FAKE_GH_RUNS='completed success'
export FAKE_GH_EXIT FAKE_GH_RUNS FAKE_GH_SHA
# runs LABEL WANT [EVENT [BEFORE]]
runs() {
  got=$(ci "$1" "${3:-pull_request}" "${4:-}")
  [ "$got" = "code=$2 " ] || fail "$1: want code=$2, got $got"
}

merge_pr docs-only
echo more >> "$repo/TODO.md"
echo more >> "$repo/docs/roadmap.md"
git commit -q -am 'docs'
land docs-only
runs 'a docs-only pull request' false
FAKE_GH_SHA=$(git rev-parse HEAD^1)
runs 'the same merge as a push with no previous tip' true push
runs 'the same merge pushed onto the tip it replaced' false push "$FAKE_GH_SHA"
runs 'a push whose previous tip is not its parent' true push "$(git rev-parse HEAD^2)"
runs 'a force-push' true push 0000000000000000000000000000000000000000
FAKE_GH_RUNS='completed failure'
runs 'a push onto a tip whose run failed' true push "$FAKE_GH_SHA"
FAKE_GH_RUNS='in_progress null'
runs 'a push onto a tip whose run is still going' true push "$FAKE_GH_SHA"
FAKE_GH_RUNS=$(printf 'completed failure\ncompleted success')
runs 'a push onto a tip whose newest run failed after an older one passed' true push "$FAKE_GH_SHA"
FAKE_GH_RUNS=
runs 'a push onto a tip with no run' true push "$FAKE_GH_SHA"
FAKE_GH_RUNS='completed success'
FAKE_GH_EXIT=1
runs 'a push whose run lookup failed' true push "$FAKE_GH_SHA"
FAKE_GH_EXIT=0

git reset -q --hard HEAD^1
merge_pr source
echo more >> "$repo/src/main.rs"
git commit -q -am 'source'
land source
runs 'a source pull request' true
FAKE_GH_SHA=$(git rev-parse HEAD^1)
runs 'a source merge pushed onto the tip it replaced' true push "$FAKE_GH_SHA"

# Base moves on after the branch was cut: only the branch's own change counts.
git reset -q --hard HEAD^1
git checkout -q -b drifted-branch
echo branch >> "$repo/TODO.md"
git commit -q -am 'docs on the branch'
git checkout -q main
echo main >> "$repo/src/main.rs"
git commit -q -am 'source on main after the branch was cut'
git merge -q --no-ff -m 'merge drifted-branch' drifted-branch
runs 'a docs branch cut before the base gained source' false

# A move out of a covered path lists both sides.
git reset -q --hard HEAD^1
merge_pr move
git mv src/main.rs docs/main.md
git commit -q -m 'move source into docs'
land move
runs 'source moved to docs' true

# A checkout with no merge commit cannot say what changed.
git reset -q --hard HEAD^1
runs 'a pull request checkout without a merge commit' true
if [ "$(cd "$repo" && "$changes" diff "$table" HEAD HEAD | tr '\n' ' ')" != 'code=false ' ]; then fail 'an empty diff touches code'; fi
if [ "$(cd "$repo" && "$changes" diff "$table" no-such-commit HEAD 2>/dev/null | tr '\n' ' ')" != 'code=true ' ]; then fail 'a failed diff did not run everything'; fi

# The aggregator.
agg() { "$aggregate" "$@" >/dev/null 2>&1 && echo pass || echo "fail$?"; }
[ "$(agg changes=success linux=success)" = pass ] || fail 'all success did not pass'
[ "$(agg changes=success linux=skipped mac=skipped)" = pass ] || fail 'skips behind a successful filter did not pass'
[ "$(agg changes=success linux=failure)" = fail1 ] || fail 'a failure did not fail'
[ "$(agg changes=success linux=cancelled)" = fail1 ] || fail 'a cancellation did not fail'
[ "$(agg changes=failure linux=skipped)" = fail1 ] || fail 'a failed filter with skipped jobs did not fail'
[ "$(agg changes=success linux=)" = fail1 ] || fail 'an empty result did not fail'
[ "$(agg changes=success linux=success mac=failure)" = fail1 ] || fail 'one failure among successes did not fail'
[ "$(agg)" = fail2 ] || fail 'no jobs did not fail'
[ "$(agg changes)" = fail2 ] || fail 'a bare name was accepted'

oneline() { printf '%s\n' "$1" | tr '\n' ' '; }

# ci.yml: the result job waits for and reports every other job, and each of them gates on the filter.
ci_yml="$root/.github/workflows/ci.yml"
jobs=$(awk '/^jobs:/ { in_jobs = 1; next } in_jobs && /^  [A-Za-z0-9_-]+:[[:space:]]*$/ { sub(/^  /, ""); sub(/:.*/, ""); print }' "$ci_yml")
others=$(printf '%s\n' "$jobs" | awk '$1 != "result"')
block() { awk -v job="$1" '$0 == "  " job ":" { on = 1; next } on && /^  [A-Za-z0-9_-]+:[[:space:]]*$/ { exit } on { print }' "$ci_yml"; }
[ -n "$(block result)" ] || fail 'ci.yml has no result job'
needs=$(block result | sed -n 's/^    needs: *\[\(.*\)\].*$/\1/p' | tr -d ' ' | tr ',' '\n' | sort)
reported=$(block result | sed -n 's/.*needs\.\([A-Za-z0-9_-]*\)\.result.*/\1/p' | sort)
want=$(printf '%s\n' "$others" | sort)
[ "$needs" = "$want" ] || fail "the result job needs: $(oneline "$needs"), but the other jobs are: $(oneline "$want")"
[ "$reported" = "$want" ] || fail "the result job reports: $(oneline "$reported"), but the other jobs are: $(oneline "$want")"
always=$(printf 'if: %s{{ always() }}' '$')
block result | grep -Fq "$always" || fail 'the result job does not run always()'
for job in $others; do
  case $job in
    changes | reuse) continue ;;
    # The image job builds what the cache lacks: the filter and the lookup decide that in image_matrix, which image.sh proves.
    image)
      block image | grep -Fq "needs.changes.outputs.image_matrix != ''" || fail 'image does not gate on the images it must build'
      continue
      ;;
  esac
  block "$job" | grep -Fq "needs.changes.outputs.code == 'true'" || fail "$job does not gate on the filter"
  # A job that loads the builder image waits for the job that may build it, and runs unless that failed.
  if block "$job" | grep -Fq 'Restore the Linux image'; then
    block "$job" | grep -Fq 'image.sh load' || fail "$job restores the image but has no fallback to build it"
    block "$job" | grep -Eq '^    needs:.*[[,] *image[],]' || fail "$job loads the image but does not need the image job"
    block "$job" | grep -Fq "needs.image.result" || fail "$job loads the image but does not check that the image job passed or was skipped"
  fi
done

[ "$failures" -eq 0 ] || exit 1
echo 'test-changes: ok'
