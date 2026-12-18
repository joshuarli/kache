#!/bin/sh
set -eu

here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/path-shim.XXXXXX")
trap 'rm -rf "$work"' EXIT

mkdir "$work/shim" "$work/real" "$work/other" "$work/engine"
: > "$work/real/cargo"
: > "$work/real/kache"
ln -s "$work/real/kache" "$work/shim/cargo"
ln -s "$work/real/kache-engine" "$work/engine/cargo"
ln -s "$work/real/cargo" "$work/other/cargo"

got=$("$here/path-without-cargo-shim.sh" "/usr/bin:$work/shim:$work/real:$work/engine:$work/other:/bin")
want="/usr/bin:$work/real:$work/other:/bin"
if [ "$got" != "$want" ]; then
    echo "path-without-cargo-shim: got $got, want $want" >&2
    exit 1
fi

got=$("$here/path-without-cargo-shim.sh" "$work/shim")
if [ -n "$got" ]; then
    echo "path-without-cargo-shim: expected an empty path, got $got" >&2
    exit 1
fi
