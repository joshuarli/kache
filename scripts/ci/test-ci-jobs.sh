#!/bin/sh
# Prove ci.yml's wiring: the `ci result` job waits for every job but the Freight trial and always runs, and each job gates on the
# path filter. The filter and the aggregator are buildlib's ci-filter action, which its own tests prove.
set -eu

root=$(cd "$(dirname "$0")/../.." && pwd)
failures=0
fail() {
  echo "test-ci-jobs: $*" >&2
  failures=$((failures + 1))
}

oneline() { printf '%s\n' "$1" | tr '\n' ' '; }

ci_yml="$root/.github/workflows/ci.yml"
jobs=$(awk '/^jobs:/ { in_jobs = 1; next } in_jobs && /^  [A-Za-z0-9_-]+:[[:space:]]*$/ { sub(/^  /, ""); sub(/:.*/, ""); print }' "$ci_yml")
others=$(printf '%s\n' "$jobs" | awk '$1 != "result"')
block() { awk -v job="$1" '$0 == "  " job ":" { on = 1; next } on && /^  [A-Za-z0-9_-]+:[[:space:]]*$/ { exit } on { print }' "$ci_yml"; }
freight_job=$(block freight-linux-musl)
grep -qx '  workflow_dispatch:' "$ci_yml" || fail 'missing explicit paired trial'
block reuse | grep -Fxq "    if: github.event_name == 'push'" || fail 'dispatch must bypass reuse'
block changes | grep -Fq "paired: \${{ github.event_name == 'workflow_dispatch' || fromJSON(steps.paths.outputs.groups).code }}" || fail 'dispatch must force the pair'
for trial in freight-linux-musl freight-check-linux-musl; do
  block "$trial" | grep -Fq "continue-on-error: \${{ github.event_name != 'workflow_dispatch' }}" || fail "dispatch must require $trial"
done
for seeder in build-linux-musl freight-linux-musl; do
  gate=$(block "$seeder" | grep '^    if:')
  case "$gate" in
    *"(needs.changes.outputs.paired == 'true' || (github.event_name == 'push' && needs.changes.outputs.freight_cached != 'true'))"*) ;;
    *) fail "$seeder must refresh its dependencies on main" ;;
  esac
  case "$gate" in
    *needs.reuse.*) fail "a reused pull request run must not skip $seeder on main" ;;
  esac
done
# What a pull request leaves out must run on main, also when main reuses that pull request's run.
for later in freight-linux-musl freight-check-linux-musl; do
  block "$later" | grep '^    if:' | grep -Fq "github.event_name != 'pull_request'" || fail "$later must not run on pull requests"
done
block cc-oracle-linux-glibc | grep '^    if:' | grep -Fq "github.event_name == 'push'" || fail 'main must run the glibc oracle'
# reuse.sh matches jobs by name prefix, and a job that pull requests skip would never match as passed.
block cc-oracle-linux-glibc | grep '^    name:' | grep -Fq 'cc-oracle (Linux' && fail 'the glibc oracle must not share the reuse prefix of the musl oracle'
for later in freight-linux-musl freight-check-linux-musl build-linux-glibc cc-oracle-linux-glibc cc-oracle-linux-musl; do
  ! block "$later" | grep '^    if:' | grep -Fq needs.reuse. || fail "a reused pull request run must not skip $later on main"
done
arches=$(printf "        arch: %s{{ fromJSON(github.event_name == 'pull_request' && '[\"x86_64\"]' || needs.reuse.outputs.run != '' && '[\"ARM64\"]' || '[\"x86_64\",\"ARM64\"]') }}" '$')
block cc-oracle-linux-musl | grep -Fxq "$arches" || fail 'the musl oracle must cover both architectures between a pull request and main'
freight_setup=$(awk '/- name: Install Rust toolchain/ { install = NR } /run: rustup show active-toolchain/ && NR == install + 1 { setup = NR } /- name: Build the release binaries with Freight/ { build = NR } END { if (setup && build && setup < build) print "yes" }' <<EOF
$freight_job
EOF
)
[ "$freight_setup" = yes ] || fail 'Freight must install the host toolchain before the timed build'
pair_setup=$(awk '
  /- name: Restore the Cargo dependencies/ { cargo_cache = NR }
  /shared-key: musl-release-.*-build-linux-musl/ { key = NR }
  /- name: Measure Cargo on this runner/ { cargo = NR }
  /- name: Check out Freight/ { checkout = NR }
  /- name: Restore the dependencies that main built with Freight/ { freight_cache = NR }
  /- name: Compare the plans with Cargo/ { plans = NR }
  /- name: Build the release binaries with Freight/ { freight = NR }
  /run: make freight-ci FREIGHT_STEP=units/ { units = NR }
  /target\/release\/pair-units/ { evidence = NR }
  END { if (cargo_cache && cargo_cache < key && key < cargo && cargo < checkout && checkout < freight_cache && freight_cache < plans && plans < freight && freight < units && units < evidence) print "yes" }
' <<EOF
$freight_job
EOF
)
[ "$pair_setup" = yes ] || fail 'paired builds must restore each cache and prefetch before its build'
[ -n "$(block result)" ] || fail 'ci.yml has no result job'
needs=$(block result | sed -n 's/^    needs: *\[\(.*\)\].*$/\1/p' | tr -d ' ' | tr ',' '\n' | sort)
want=$(printf '%s\n' "$others" | grep -v '^freight-' | sort)
[ "$needs" = "$want" ] || fail "the result job needs: $(oneline "$needs"), but the required jobs are: $(oneline "$want")"
always=$(printf 'if: %s{{ always() }}' '$')
block result | grep -Fq "$always" || fail 'the result job does not run always()'
block result | grep -Fq 'toJSON(needs)' || fail 'the result job does not report its needs'
for job in $others; do
  case $job in
    changes | reuse) continue ;;
    # The image job builds what the cache lacks: the filter and the lookup decide that in image_matrix, which image.sh proves.
    image)
      block image | grep -Fq "needs.changes.outputs.image_matrix != ''" || fail 'image does not gate on the images it must build'
      continue
      ;;
  esac
  # GitHub reports a failed job with continue-on-error as passed, so only the Freight trial may have it.
  case $job in
    freight-linux-musl | freight-check-linux-musl) ;;
    *)
      ! block "$job" | grep -Eq '^    continue-on-error:' || fail "$job can fail without failing ci result"
      ;;
  esac
  case $job in
    build-linux-musl | freight-linux-musl | freight-check-linux-musl | e2e-linux-musl | cc-oracle-linux-musl) group=paired ;;
    *) group=code ;;
  esac
  block "$job" | grep -Fq "needs.changes.outputs.$group == 'true'" || fail "$job does not gate on $group"
  # A job that loads the builder image waits for the job that may build it, and runs unless that failed.
  if block "$job" | grep -Fq 'Restore the Linux image'; then
    block "$job" | grep -Fq 'image.sh load' || fail "$job restores the image but has no fallback to build it"
    block "$job" | grep -Eq '^    needs:.*[[,] *image[],]' || fail "$job loads the image but does not need the image job"
    block "$job" | grep -Fq "needs.image.result" || fail "$job loads the image but does not check that the image job passed or was skipped"
  fi
done

[ "$failures" -eq 0 ] || exit 1
echo 'test-ci-jobs: ok'
