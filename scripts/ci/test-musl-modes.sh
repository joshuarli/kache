#!/bin/sh
# Prove every build mode the Makefile passes to musl-cargo is one the builder image's musl-cargo accepts.
#
# The image's musl-cargo is the heredoc in the Dockerfile. A fake cargo stands in for the real one, so the
# goals run in seconds and fail only on a rejected mode or a recipe error.
set -eu

root=$(cd "$(dirname "$0")/../.." && pwd)
scratch=${TMPDIR:-/tmp}/kache-test-musl-modes.$$
trap 'rm -rf "$scratch"' EXIT
mkdir -p "$scratch/bin"

awk '/^RUN cat > \/usr\/local\/bin\/musl-cargo <</ { armed = 1; next } armed { armed = 0; inside = 1; next } /^EOF$/ { inside = 0 } inside' \
  "$root/Dockerfile" > "$scratch/bin/musl-cargo"
[ -s "$scratch/bin/musl-cargo" ] || { echo "test-musl-modes: no musl-cargo in the Dockerfile" >&2; exit 2; }
cat > "$scratch/bin/cargo" <<'CARGO'
#!/bin/sh
printf '%s\n' "$MUSL_BUILD_MODE" >> "$FAKE_CARGO_LOG"
CARGO
chmod +x "$scratch/bin/musl-cargo" "$scratch/bin/cargo"

status=0
for target in x86_64-unknown-linux-musl aarch64-unknown-linux-musl; do
  for goal in build test test-shard release; do
    : > "$scratch/log"
    if ! FAKE_CARGO_LOG="$scratch/log" PATH="$scratch/bin:$PATH" \
      make -C "$root" --no-print-directory "$goal" TARGET="$target" SHARD=1 SHARDS=3 > "$scratch/out" 2>&1; then
      echo "test-musl-modes: make $goal TARGET=$target failed" >&2
      cat "$scratch/out" >&2
      status=1
    elif [ ! -s "$scratch/log" ]; then
      echo "test-musl-modes: make $goal TARGET=$target never reached musl-cargo" >&2
      status=1
    fi
  done
done
exit "$status"
