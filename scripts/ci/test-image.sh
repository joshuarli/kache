#!/bin/sh
# Prove which builder images a run builds: only the architectures whose cache entry is missing, only for
# a run that tests code or a push to main, and a hash that follows the image's two inputs.
set -eu

root=$(cd "$(dirname "$0")/../.." && pwd)
image="$root/scripts/ci/image.sh"
scratch=${TMPDIR:-/tmp}/kache-test-image.$$
trap 'rm -rf "$scratch"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
mkdir -p "$scratch"

failures=0
fail() {
  echo "test-image: $*" >&2
  failures=$((failures + 1))
}

x86='{"arch":"x86_64","runner":"ubuntu-26.04","target":"x86_64-unknown-linux-musl","platform":"linux/amd64"}'
arm='{"arch":"ARM64","runner":"ubuntu-26.04-arm","target":"aarch64-unknown-linux-musl","platform":"linux/arm64"}'
# want LABEL EXPECTED CODE EVENT HIT_X86_64 HIT_ARM64
want() {
  label=$1 expected=$2
  shift 2
  got=$("$image" matrix "$@")
  [ "$got" = "$expected" ] || fail "$label: want '$expected', got '$got'"
}

want 'both images cached' '' true pull_request true true
want 'neither image cached' "{\"include\":[$x86,$arm]}" true pull_request '' ''
want 'only x86_64 cached' "{\"include\":[$arm]}" true pull_request true ''
want 'only ARM64 cached' "{\"include\":[$x86]}" true pull_request '' true
want 'a lookup that failed builds' "{\"include\":[$x86,$arm]}" true pull_request false false
want 'a docs-only pull request builds nothing' '' false pull_request '' ''
want 'a push fills the cache though it is filtered' "{\"include\":[$x86,$arm]}" false push '' ''
want 'a push with the images cached' '' false push true true
if "$image" matrix true >/dev/null 2>&1; then fail 'a matrix call without all arguments was accepted'; fi
if "$image" nonsense >/dev/null 2>&1; then fail 'an unknown command was accepted'; fi

# The hash follows the Dockerfile and the toolchain pin and nothing else.
mkdir "$scratch/a"
cd "$scratch/a"
printf 'FROM scratch\n' > Dockerfile
printf 'channel = "1"\n' > rust-toolchain.toml
base=$("$image" hash)
[ "$base" = "$("$image" hash)" ] || fail 'the hash is not stable'
printf 'x\n' > unrelated.txt
[ "$base" = "$("$image" hash)" ] || fail 'an unrelated file changed the hash'
printf 'FROM scratch\nRUN true\n' > Dockerfile
[ "$base" != "$("$image" hash)" ] || fail 'a Dockerfile change kept the hash'
printf 'FROM scratch\n' > Dockerfile
printf 'channel = "2"\n' > rust-toolchain.toml
[ "$base" != "$("$image" hash)" ] || fail 'a toolchain change kept the hash'

[ "$failures" -eq 0 ] || exit 1
echo 'test-image: ok'
