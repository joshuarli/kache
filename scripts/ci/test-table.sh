#!/bin/sh
# Prove the real path table scripts/ci/changed-paths.txt: prose and tickets run nothing; source, the lockfile,
# workflows, the table itself and a path no rule names run everything.
#
#   CI_FILTER=PATH/TO/buildlib/ci-filter/run ./scripts/ci/test-table.sh
#
# CI_FILTER is buildlib's ci-filter entry, which runs on the same pinned XSH runtime as the action. The lint
# job takes it from the `entry` output of the action step that maps the changed paths. Outside CI a missing
# CI_FILTER skips the test, with a notice; in CI it fails.
set -eu

root=$(cd "$(dirname "$0")/../.." && pwd)
table="$root/scripts/ci/changed-paths.txt"

if [ -z "${CI_FILTER:-}" ]; then
  if [ -n "${CI:-}" ]; then
    echo "test-table: CI_FILTER is not set" >&2
    exit 2
  fi
  echo "test-table: skipped; set CI_FILTER to buildlib's ci-filter/run to run it"
  exit 0
fi

failures=0
fail() {
  echo "test-table: $*" >&2
  failures=$((failures + 1))
}

# expect LABEL WANT PATH...: the code group the real table gives a change of exactly these paths.
expect() {
  label=$1
  want=$2
  shift 2
  got=$("$CI_FILTER" paths "$table" "$@") || { fail "$label: the filter failed"; return; }
  [ "$(printf '%s\n' "$got" | head -n 1)" = "code=$want" ] || fail "$label: want code=$want, got $got"
}

expect 'a ticket edit' false work/tickets/ABC-1.json
expect 'a decision edit' false work/decisions/abc-1-choice.json
expect 'agent instructions and license' false AGENTS.md LICENSE
expect 'the readme' false README.md
expect 'the roadmap and charter' false docs/roadmap.md docs/charter.md
expect 'a guide page' false docs/getting-started/quick-start.mdx
expect 'the docs navigation' false docs/meta.json docs/how-it-works/meta.json
expect 'a crate readme' false crates/kache-store/README.md
expect 'a scenario readme' false scenarios/README.md
expect 'a campaign note' false campaigns/mbx/pins.md
expect 'several prose files' false work/tickets/ABC-1.json docs/roadmap.md README.md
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
expect 'prose with one source file' true work/tickets/ABC-1.json src/main.rs
expect 'a path with a space' true 'campaigns/cpp/oracle/cc-depfile-escape/source/sp ace/h h.h'

[ "$failures" -eq 0 ] || exit 1
echo 'test-table: ok'
