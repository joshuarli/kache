#!/bin/sh
# Prove scripts/ci/reuse.sh accepts exactly the runs that passed the pushed tree and no others.
#
# A fake gh serves the GitHub API responses in a scratch directory and applies each --jq filter
# with jq, so the filters in reuse.sh run against responses shaped like GitHub's.
set -eu

root=$(cd "$(dirname "$0")/../.." && pwd)
reuse="$root/scripts/ci/reuse.sh"
scratch=${TMPDIR:-/tmp}/kache-test-reuse.$$
trap 'rm -rf "$scratch"' EXIT
mkdir -p "$scratch/bin" "$scratch/api"

engine=$(command -v jq || command -v jaq) || { echo "test-reuse: jq or jaq is required" >&2; exit 2; }
cat > "$scratch/bin/gh" <<'GH'
#!/bin/sh
# gh api [--paginate] URL --jq FILTER: print the filter applied to the response file for URL.
set -eu
url=
filter=.
while [ "$#" -gt 0 ]; do
  case "$1" in
    api | --paginate) ;;
    --jq) shift; filter=$1 ;;
    *) url=$1 ;;
  esac
  shift
done
file="$FAKE_API/$(printf '%s' "$url" | tr '/?&=' '____')"
[ -f "$file" ] || { echo "gh: no response for $url" >&2; exit 1; }
"$FAKE_ENGINE" -r "$filter" < "$file"
GH
chmod +x "$scratch/bin/gh"
export FAKE_API="$scratch/api" FAKE_ENGINE="$engine"
PATH="$scratch/bin:$PATH"

repo=o/r
sha=cccc
parent=pppp
tree=tttt
workflow=.github/workflows/ci.yml

# The response file for an API path, named as the fake gh names it.
response() {
  printf '%s/%s' "$FAKE_API" "$(printf '%s' "$1" | tr '/?&=' '____')"
}
serve() {
  printf '%s\n' "$2" > "$(response "$1")"
}

# One passing pull request run 100, head = the second parent, that uploaded ci-tree-tttt.
reset() {
  rm -f "$FAKE_API"/*
  serve "repos/$repo/git/commits/$sha" "{\"tree\":{\"sha\":\"$tree\"},\"parents\":[{\"sha\":\"zzzz\"},{\"sha\":\"$parent\"}]}"
  artifact 100 "$parent" 1 1 false
  run 100 "$workflow" pull_request completed success "$parent" "$repo" "$repo"
  jobs 100 success success success
}
artifact() { # id head_sha repository_id head_repository_id expired
  serve "repos/$repo/actions/artifacts?name=ci-tree-$tree&per_page=100" \
    "{\"artifacts\":[{\"expired\":$5,\"workflow_run\":{\"id\":$1,\"head_sha\":\"$2\",\"repository_id\":$3,\"head_repository_id\":$4}}]}"
}
run() { # id path event status conclusion head_sha repository head_repository
  serve "repos/$repo/actions/runs/$1" \
    "{\"path\":\"$2\",\"event\":\"$3\",\"status\":\"$4\",\"conclusion\":\"$5\",\"head_sha\":\"$6\",\"repository\":{\"full_name\":\"$7\"},\"head_repository\":{\"full_name\":\"$8\"}}"
}
jobs() { # id, the conclusions of the build and two test jobs, and that of ci result (success when absent)
  serve "repos/$repo/actions/runs/$1/jobs?filter=latest&per_page=100" \
    "{\"jobs\":[{\"name\":\"build (Linux x86_64 musl)\",\"conclusion\":\"$2\"},{\"name\":\"test (Linux x86_64 musl, 1/3)\",\"conclusion\":\"$3\"},{\"name\":\"test (Linux x86_64 musl, 2/3)\",\"conclusion\":\"$4\"},{\"name\":\"ci result\",\"conclusion\":${5:-\"success\"}},{\"name\":\"freight check (Linux x86_64 musl, e2e)\",\"conclusion\":null},{\"name\":\"test (macOS)\",\"conclusion\":null}]}"
}

unfinished() { # status
  serve "repos/$repo/actions/runs/100" \
    "{\"path\":\"$workflow\",\"event\":\"pull_request\",\"status\":\"$1\",\"conclusion\":null,\"head_sha\":\"$parent\",\"repository\":{\"full_name\":\"$repo\"},\"head_repository\":{\"full_name\":\"$repo\"}}"
}

failures=0
expect() { # name expected_run
  out=$("$reuse" find "$repo" "$sha" "$workflow" ci-tree 'ci result' 'build (Linux' 'test (Linux' 2>/dev/null)
  if [ "$out" = "run=$2" ]; then
    echo "ok   $1"
  else
    echo "FAIL $1: expected run=$2, got $out" >&2
    failures=$((failures + 1))
  fi
}

reset; expect "a passing pull request run of the tree is reused" 100
reset; run 100 "$workflow" pull_request completed failure "$parent" "$repo" "$repo"; expect "a failed run is not reused" ""
reset; unfinished in_progress; expect "a run that only has jobs outside its verdict left is reused" 100
reset; unfinished queued; expect "a run whose jobs outside its verdict wait for a runner is reused" 100
reset; unfinished in_progress; jobs 100 success success success null; expect "an unfinished run without its verdict is not reused" ""
reset; unfinished in_progress; jobs 100 success success success '"failure"'; expect "an unfinished run whose verdict failed is not reused" ""
reset; unfinished in_progress; jobs 100 success success failure; expect "an unfinished run with a failed test shard is not reused" ""
reset; jobs 100 success success success null; expect "a run without a verdict is not reused" ""
reset; run 100 "$workflow" push completed success "$parent" "$repo" "$repo"; expect "a push run is not reused" ""
reset; run 100 .github/workflows/lint.yml pull_request completed success "$parent" "$repo" "$repo"; expect "another workflow's run is not reused" ""
reset; run 100 "$workflow" pull_request completed success "$parent" "$repo" other/fork; expect "a run from a fork is not reused" ""
reset; artifact 100 "$parent" 1 2 false; expect "an artifact from a fork is not reused" ""
reset; artifact 100 "$parent" 1 1 true; expect "an expired artifact is not reused" ""
reset; artifact 100 dddd 1 1 false; run 100 "$workflow" pull_request completed success dddd "$repo" "$repo"; expect "a run that tested an unrelated commit is not reused" ""
reset; jobs 100 success success failure; expect "a run with a failed test shard is not reused" ""
reset; jobs 100 skipped success success; expect "a run that skipped its build is not reused" ""
reset; jobs 100 success success cancelled; expect "a run with a cancelled shard is not reused" ""
reset; serve "repos/$repo/actions/runs/100/jobs?filter=latest&per_page=100" '{"jobs":[{"name":"test (Linux x86_64 musl, 1/3)","conclusion":"success"},{"name":"ci result","conclusion":"success"}]}'; expect "a run without a required job is not reused" ""
reset; serve "repos/$repo/actions/runs/100/jobs?filter=latest&per_page=100" '{"jobs":[{"name":"build (Linux x86_64 musl)","conclusion":"success"},{"name":"test (Linux x86_64 musl, 1/3)","conclusion":"success"},{"name":"rerun test (Linux x86_64 musl, 1/3)","conclusion":"failure"},{"name":"ci result","conclusion":"success"}]}'; expect "a job name only contains a required prefix" 100
reset; rm "$(response "repos/$repo/actions/runs/100")"; expect "a failed query runs in full" ""
reset; artifact 90 "$parent" 1 1 false; serve "repos/$repo/actions/artifacts?name=ci-tree-$tree&per_page=100" '{"artifacts":[{"expired":false,"workflow_run":{"id":90,"head_sha":"pppp","repository_id":1,"head_repository_id":1}},{"expired":false,"workflow_run":{"id":100,"head_sha":"pppp","repository_id":1,"head_repository_id":1}}]}'
run 90 "$workflow" pull_request completed failure "$parent" "$repo" "$repo"; expect "the newest passing run wins over an older failed one" 100

[ "$failures" -eq 0 ] || { echo "test-reuse: $failures failed" >&2; exit 1; }
echo "test-reuse: all passed"
