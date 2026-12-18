#!/bin/sh
# Fail when .cargo/mutants.toml names a source file or a function that no longer exists.
#
# An exclusion for code that was removed or renamed stays silent: it excludes nothing, and its
# comment keeps describing code that is gone. Every path under src/ or crates/, and every
# snake_case name outside the file's own keys, must appear in the Rust source.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
config=$root/.cargo/mutants.toml
status=0
bad() {
  echo "check-mutants-config: $*" >&2
  status=1
}

found=$(grep -oE '(src|crates)/[A-Za-z0-9_./-]+\.rs' "$config" || true)
paths=$(printf '%s\n' "$found" | sort -u)
for path in $paths; do
  [ -f "$root/$path" ] || bad "$path does not exist"
done

prose=$(grep -v -E '^[a-z_]+ *=' "$config" || true)
found=$(printf '%s\n' "$prose" | grep -oE '[a-z][a-z0-9]*(_[a-z0-9]+)+' || true)
names=$(printf '%s\n' "$found" | sort -u)
for name in $names; do
  git -C "$root" grep -qF -e "$name" -- 'src/*.rs' 'crates/*.rs' || bad "$name is not in the Rust source"
done
exit "$status"
