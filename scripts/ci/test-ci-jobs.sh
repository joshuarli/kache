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
release_yml="$root/.github/workflows/release.yml"
freight_pin() {
  awk '$1 == "FREIGHT_REF:" { print $2 }' "$1"
}
builder=$(freight_pin "$ci_yml")
case "$builder" in
  *[!0-9a-f]*) fail 'Freight must use one lowercase commit ID' ;;
esac
[ "${#builder}" -eq 40 ] || fail 'Freight must use a full commit ID'
[ "$builder" = "$(freight_pin "$release_yml")" ] || fail 'CI and release must use the same Freight commit'
for workflow in "$ci_yml" "$release_yml"; do
  awk '
    $1 == "repository:" && $2 == "laputa-systems/freight" {
      found = 1
      if (getline <= 0 || $0 !~ /ref: \$\{\{ env\.FREIGHT_REF \}\}$/) bad = 1
    }
    END { exit (!found || bad) }
  ' "$workflow" || fail "every Freight checkout in $workflow must use FREIGHT_REF"
done
jobs=$(awk '/^jobs:/ { in_jobs = 1; next } in_jobs && /^  [A-Za-z0-9_-]+:[[:space:]]*$/ { sub(/^  /, ""); sub(/:.*/, ""); print }' "$ci_yml")
others=$(printf '%s\n' "$jobs" | awk '$1 != "result"')
block() { awk -v job="$1" '$0 == "  " job ":" { on = 1; next } on && /^  [A-Za-z0-9_-]+:[[:space:]]*$/ { exit } on { print }' "$ci_yml"; }
freight_job=$(block freight-linux-musl)
grep -qx '  workflow_dispatch:' "$ci_yml" || fail 'missing explicit paired trial'
block reuse | grep -Fxq "    if: github.event_name == 'push'" || fail 'dispatch must bypass reuse'
block changes | grep -Fq "paired: \${{ github.event_name == 'workflow_dispatch' || fromJSON(steps.paths.outputs.groups).code }}" || fail 'dispatch must force the pair'
for trial in freight-linux-musl freight-check-linux-musl; do
  trial_job=$(block "$trial")
  printf '%s\n' "$trial_job" | grep '^    if:' | grep -Fq "github.event_name == 'workflow_dispatch'" || fail "$trial must run only on dispatch"
  case "$trial_job" in
    *'    continue-on-error:'*) fail "$trial must fail dispatch on errors" ;;
  esac
done
gate=$(block build-linux-musl | grep '^    if:')
case "$gate" in
  *"(needs.changes.outputs.code == 'true' || (github.event_name == 'push' && needs.changes.outputs.freight_cached != 'true'))"*) ;;
  *) fail 'build-linux-musl must refresh its dependencies on main' ;;
esac
case "$gate" in
  *needs.reuse.*) fail 'a reused pull request run must not skip build-linux-musl on main' ;;
esac
# What a pull request leaves out must run on main, also when main reuses that pull request's run.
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
  /- name: Measure Cargo on this runner/ { cargo = NR }
  /- name: Check out Freight/ { checkout = NR }
  /- name: Compare the plans with Cargo/ { plans = NR }
  /- name: Build the release binaries with Freight/ { freight = NR }
  /run: make freight-ci FREIGHT_STEP=units/ { units = NR }
  /target\/release\/pair-units/ { evidence = NR }
  END { if (cargo && cargo < checkout && checkout < plans && plans < freight && freight < units && units < evidence) print "yes" }
' <<EOF
$freight_job
EOF
)
[ "$pair_setup" = yes ] || fail 'paired builds must compare Cargo and Freight on the same runner'
! printf '%s\n' "$freight_job" | grep -Fq 'path: target' || fail 'paired builds must start cold'
! printf '%s\n' "$freight_job" | grep -Fq 'swatinem/rust-cache' || fail 'paired Cargo build must start cold'
printf '%s\n' "$freight_job" | grep -Fq "Cargo exact cache hit: false; Freight exact cache hit: false" || fail 'paired builds must require cold inputs'
build=$(block build-linux-musl)
printf '%s\n' "$build" | grep -Fq 'run: make freight-ci' || fail 'musl release binaries must use Freight'
! printf '%s\n' "$build" | grep -Eq 'make (build-ci|release-bins)' || fail 'musl release binaries must not use Cargo'
printf '%s\n' "$build" | grep -Fq "name: release-bins-musl-\${{ matrix.arch }}" || fail 'musl release artifact missing'
for consumer in e2e-linux-musl cc-oracle-linux-musl; do
  block "$consumer" | grep -Fq "name: release-bins-musl-\${{ matrix.arch }}" || fail "$consumer must consume the production binaries"
  block "$consumer" | grep -Fq "needs.build-linux-musl.result == 'success'" || fail "$consumer must require the production build"
done
block freight-check-linux-musl | grep -Fq "name: cargo-bins-musl-\${{ matrix.arch }}" || fail 'dispatch must compare its own Cargo binaries'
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
    freight-linux-musl | freight-check-linux-musl) group=paired ;;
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
