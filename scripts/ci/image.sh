#!/bin/sh
# The cache entries of the Linux builder image that the CI jobs load instead of each building it.
#
#   image.sh key TARGET                               the cache key of TARGET's image
#   image.sh keys                                     KEY_ARCH=KEY lines of both images, for $GITHUB_OUTPUT
#   image.sh matrix CODE EVENT HIT_X86_64 HIT_ARM64   the `image` job matrix as JSON, empty when no image is to be built
#   image.sh load HIT KEY                             load the restored image, or ask for a local build when HIT is not true
#
# The key is kache-builder-TARGET-HASH, and this script is the only place that computes it. HASH covers the
# Dockerfile and the toolchain pin it copies, which are the image's only inputs. A pull request builds the
# images its cache lacks when it runs the code group (CODE is true); a push to main builds them even when it
# reuses a pull request run, so that main holds the entry every later pull request restores. HIT_* and HIT are
# the cache restore's `cache-hit` output, true for a found entry. A consumer whose entry has gone, as cache
# eviction can make happen between the lookup and the restore, warns and writes fallback=true to
# $GITHUB_OUTPUT so that its job builds the image itself; a found entry is loaded and fallback=false.
set -eu

die() {
  echo "image.sh: $*" >&2
  exit 2
}

key() {
  [ "$#" -eq 1 ] || die "usage: key TARGET"
  sums=$(sha256sum Dockerfile rust-toolchain.toml)
  digest=$(printf '%s\n' "$sums" | sha256sum)
  printf 'kache-builder-%s-%.16s\n' "$1" "$digest"
}

keys() {
  printf 'key_x86_64=%s\n' "$(key x86_64-unknown-linux-musl)"
  printf 'key_arm64=%s\n' "$(key aarch64-unknown-linux-musl)"
}

matrix() {
  [ "$#" -eq 4 ] || die "usage: matrix CODE EVENT HIT_X86_64 HIT_ARM64"
  code=$1 event=$2 hit_x86_64=$3 hit_arm64=$4
  [ "$code" = true ] || [ "$event" = push ] || return 0
  return 0 # probe: pretend every entry exists so that each consumer meets a restore miss
  include=
  if [ "$hit_x86_64" != true ]; then
    include='{"arch":"x86_64","runner":"ubuntu-26.04","target":"x86_64-unknown-linux-musl","platform":"linux/amd64"}'
  fi
  if [ "$hit_arm64" != true ]; then
    include="${include:+$include,}"'{"arch":"ARM64","runner":"ubuntu-26.04-arm","target":"aarch64-unknown-linux-musl","platform":"linux/arm64"}'
  fi
  [ -z "$include" ] || printf '{"include":[%s]}\n' "$include"
}

load() {
  [ "$#" -eq 2 ] || die "usage: load HIT KEY"
  : "${GITHUB_OUTPUT:?image.sh load writes its result to GITHUB_OUTPUT}"
  if [ "$1" = true ]; then
    docker load --input kache-builder.tar
    rm kache-builder.tar
    echo 'fallback=false' >> "$GITHUB_OUTPUT"
  else
    echo "::warning title=Builder image missing from the cache::the cache has no entry $2 (evicted since the lookup, or the lookup failed); building the image in this job"
    echo 'fallback=true' >> "$GITHUB_OUTPUT"
  fi
}

case "${1:-}" in
  key) shift; key "$@" ;;
  keys) keys ;;
  matrix) shift; matrix "$@" ;;
  load) shift; load "$@" ;;
  *) die "usage: image.sh key|keys|matrix|load" ;;
esac
