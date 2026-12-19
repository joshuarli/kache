#!/bin/sh
# Prove which builder images a run builds (only the architectures whose cache entry is missing, only for
# a run that tests code or a push to main), that a key follows the image's two inputs, and that a job
# whose entry is missing warns and builds the image itself while one whose entry exists loads it.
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

# The key names the target and follows the Dockerfile and the toolchain pin and nothing else.
mkdir "$scratch/a"
cd "$scratch/a"
printf 'FROM scratch\n' > Dockerfile
printf 'channel = "1"\n' > rust-toolchain.toml
base=$("$image" key x86_64-unknown-linux-musl)
case $base in kache-builder-x86_64-unknown-linux-musl-????????????????) ;; *) fail "unexpected key: $base" ;; esac
[ "$base" = "$("$image" key x86_64-unknown-linux-musl)" ] || fail 'the key is not stable'
[ "$base" != "$("$image" key aarch64-unknown-linux-musl)" ] || fail 'two targets share a key'
printf 'x\n' > unrelated.txt
[ "$base" = "$("$image" key x86_64-unknown-linux-musl)" ] || fail 'an unrelated file changed the key'
printf 'FROM scratch\nRUN true\n' > Dockerfile
[ "$base" != "$("$image" key x86_64-unknown-linux-musl)" ] || fail 'a Dockerfile change kept the key'
printf 'FROM scratch\n' > Dockerfile
printf 'channel = "2"\n' > rust-toolchain.toml
[ "$base" != "$("$image" key x86_64-unknown-linux-musl)" ] || fail 'a toolchain change kept the key'
keys=$("$image" keys)
[ "$(printf '%s\n' "$keys" | sed -n 1p)" = "key_x86_64=$("$image" key x86_64-unknown-linux-musl)" ] || fail "keys: $keys"
[ "$(printf '%s\n' "$keys" | sed -n 2p)" = "key_arm64=$("$image" key aarch64-unknown-linux-musl)" ] || fail "keys: $keys"

# load: a found entry is loaded and its tarball removed; a missing one warns with the key, loads nothing and
# asks for a local build. A fake docker records its arguments.
mkdir "$scratch/bin"
cat > "$scratch/bin/docker" <<'DOCKER'
#!/bin/sh
echo "$*" >> "$FAKE_DOCKER_LOG"
DOCKER
chmod +x "$scratch/bin/docker"
FAKE_DOCKER_LOG="$scratch/docker.log"
GITHUB_OUTPUT="$scratch/output"
export FAKE_DOCKER_LOG GITHUB_OUTPUT
: > "$FAKE_DOCKER_LOG"
: > "$GITHUB_OUTPUT"
printf 'tar\n' > kache-builder.tar
out=$(PATH="$scratch/bin:$PATH" "$image" load true some-key)
[ -z "$out" ] || fail "loading a found entry printed: $out"
[ "$(cat "$FAKE_DOCKER_LOG")" = 'load --input kache-builder.tar' ] || fail "a found entry ran: $(cat "$FAKE_DOCKER_LOG")"
[ ! -e kache-builder.tar ] || fail 'the loaded tarball was kept'
[ "$(cat "$GITHUB_OUTPUT")" = 'fallback=false' ] || fail "a found entry wrote: $(cat "$GITHUB_OUTPUT")"
for hit in false ''; do
  : > "$FAKE_DOCKER_LOG"
  : > "$GITHUB_OUTPUT"
  out=$(PATH="$scratch/bin:$PATH" "$image" load "$hit" kache-builder-gone-0123456789abcdef)
  case $out in "::warning title="*"kache-builder-gone-0123456789abcdef"*) ;; *) fail "a missing entry (hit '$hit') warned: $out" ;; esac
  [ ! -s "$FAKE_DOCKER_LOG" ] || fail "a missing entry (hit '$hit') ran docker: $(cat "$FAKE_DOCKER_LOG")"
  [ "$(cat "$GITHUB_OUTPUT")" = 'fallback=true' ] || fail "a missing entry (hit '$hit') wrote: $(cat "$GITHUB_OUTPUT")"
done
if (unset GITHUB_OUTPUT; "$image" load true k) >/dev/null 2>&1; then fail 'load without GITHUB_OUTPUT was accepted'; fi

[ "$failures" -eq 0 ] || exit 1
echo 'test-image: ok'
