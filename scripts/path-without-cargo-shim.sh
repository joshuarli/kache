#!/bin/sh
# Print PATH without the directories whose cargo is a link to an installed kache.
# That cargo runs every build through the installed kache and starts its daemon
# with the caller's KACHE_CACHE_DIR and TMPDIR, which outlives the run.
set -eu

path=${1-$PATH}
out=
old_ifs=$IFS
IFS=:
for dir in $path; do
    target=$(readlink "$dir/cargo" 2>/dev/null || true)
    case ${target##*/} in
    kache | kache-engine) continue ;;
    esac
    out=${out:+$out:}$dir
done
IFS=$old_ifs
printf '%s\n' "$out"
