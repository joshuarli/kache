#!/bin/sh
# The cache entries of the Linux builder image that the CI jobs load instead of each building it.
#
#   image.sh hash                                     the hash of the image's inputs, run in the checkout
#   image.sh matrix CODE EVENT HIT_X86_64 HIT_ARM64   the `image` job matrix as JSON, empty when no image is to be built
#
# The hash names the cache entry (kache-builder-TARGET-HASH): the Dockerfile and the toolchain pin it copies
# are its only inputs. A pull request builds the images its cache lacks when it runs the code group (CODE is
# true); a push to main builds them even when it reuses a pull request run, so that main holds the entry
# every later pull request restores. HIT_* is the cache lookup's `cache-hit` output, true for a found entry.
set -eu

die() {
  echo "image.sh: $*" >&2
  exit 2
}

hash() {
  sums=$(sha256sum Dockerfile rust-toolchain.toml)
  digest=$(printf '%s\n' "$sums" | sha256sum)
  printf '%.16s\n' "$digest"
}

matrix() {
  [ "$#" -eq 4 ] || die "usage: matrix CODE EVENT HIT_X86_64 HIT_ARM64"
  code=$1 event=$2 hit_x86_64=$3 hit_arm64=$4
  [ "$code" = true ] || [ "$event" = push ] || return 0
  include=
  if [ "$hit_x86_64" != true ]; then
    include='{"arch":"x86_64","runner":"ubuntu-26.04","target":"x86_64-unknown-linux-musl","platform":"linux/amd64"}'
  fi
  if [ "$hit_arm64" != true ]; then
    include="${include:+$include,}"'{"arch":"ARM64","runner":"ubuntu-26.04-arm","target":"aarch64-unknown-linux-musl","platform":"linux/arm64"}'
  fi
  [ -z "$include" ] || printf '{"include":[%s]}\n' "$include"
}

case "${1:-}" in
  hash) hash ;;
  matrix) shift; matrix "$@" ;;
  *) die "usage: image.sh hash|matrix" ;;
esac
