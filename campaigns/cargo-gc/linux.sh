#!/bin/sh
set -eu

usage() {
	cat <<'EOF'
Usage: sh campaigns/cargo-gc/linux.sh FS NAME COMMAND [REPLAY-ARGS]...

Runs campaigns/cargo-gc/replay.py COMMAND in a container, with the kache
checkout mounted read-only at /k and the scratch directory at /w.

  FS       ext4: the run lives in the scratch directory, on the host's file system
           xfs:  the run lives on a reflink XFS file system in a loop image, made in a
                 privileged container and removed afterwards
  NAME     names the run: its work directory, results/NAME.json and results/NAME-logs
  COMMAND  replay or concurrent; REPLAY-ARGS follow it, such as --run legacy

Environment:
  CGC_SCRATCH  scratch directory [default: <checkout>/.work/cgc]
  CGC_IMAGE    container image [default: kache-builder:x86_64-unknown-linux-musl]
  CGC_XFS_SIZE size of the sparse XFS image [default: 200G]
  DOCKER_HOST  container daemon [default: unix:///run/ctrs/docker.sock]

Build target/release/kache first with `cargo build --release`.

Example:
  sh campaigns/cargo-gc/linux.sh ext4 ext4-main replay --run main
EOF
}

case "${1:-}" in
-h | --help | "")
	usage
	exit 0
	;;
esac
[ "$#" -ge 3 ] || {
	usage >&2
	exit 2
}
fs=$1
name=$2
shift 2
case "$fs" in
ext4 | xfs) ;;
*)
	echo "linux.sh: FS is ext4 or xfs, not $fs" >&2
	exit 2
	;;
esac

root=$(cd "$(dirname "$0")/../.." && pwd)
scratch=${CGC_SCRATCH:-$root/.work/cgc}
image=${CGC_IMAGE:-kache-builder:x86_64-unknown-linux-musl}
xfs_size=${CGC_XFS_SIZE:-200G}
export DOCKER_HOST="${DOCKER_HOST:-unix:///run/ctrs/docker.sock}"
config=$root/campaigns/cargo-gc/nushell.json

[ -x "$root/target/release/kache" ] || {
	echo "linux.sh: build $root/target/release/kache first with cargo build --release" >&2
	exit 1
}
project=$(sed -n 's/^ *"project": *"\([^"]*\)".*/\1/p' "$config")
repo=$(sed -n 's/^ *"repo": *"\([^"]*\)".*/\1/p' "$config")
head=$(sed -n 's/^ *"head": *"\([^"]*\)".*/\1/p' "$config")
source=$scratch/src/$project
mkdir -p "$scratch/src" "$scratch/runs" "$scratch/results" "$scratch/cargo-home"
[ -d "$source/.git" ] || git clone --quiet "$repo" "$source"
git -C "$source" cat-file -e "$head^{commit}" 2>/dev/null || git -C "$source" fetch --quiet origin
rev=$(git -C "$root" rev-parse HEAD)

if [ "$fs" = xfs ]; then
	work=/x/$name
	privileged=--privileged
else
	work=/w/runs/$name
	privileged=
fi

docker run --rm --init $privileged --name "cgc-$name" \
	-v "$root:/k:ro" -v "$scratch:/w" \
	-e CGC_FS="$fs" -e CGC_NAME="$name" -e CGC_XFS_SIZE="$xfs_size" -e CGC_OWNER="$(id -u):$(id -g)" \
	"$image" sh -c '
set -u
command=$1
shift
status=0
image=/w/$CGC_NAME.xfs.img
cleanup() {
	if [ "$CGC_FS" = xfs ]; then
		df -k /x >"/w/results/$CGC_NAME.df" 2>&1
		umount /x || umount -l /x
		rm -f "$image"
	fi
	chown -R "$CGC_OWNER" "/w/results" "/w/cargo-home" "/w/runs"
}
trap cleanup EXIT
if [ "$CGC_FS" = xfs ]; then
	apk add --no-cache --quiet xfsprogs || exit 1
	truncate -s "$CGC_XFS_SIZE" "$image" && mkfs.xfs -m reflink=1 "$image" >"/w/results/$CGC_NAME.mkfs" && mkdir -p /x && mount -o loop "$image" /x || exit 1
fi
python3 -I /k/campaigns/cargo-gc/replay.py "$command" \
	--config /k/campaigns/cargo-gc/nushell.json --kache /k/target/release/kache \
	--source /w/src/'"$project"' --work "'"$work"'" --cargo-home /w/cargo-home \
	--results "/w/results/$CGC_NAME.json" --logs "/w/results/$CGC_NAME-logs" \
	--label "$CGC_NAME" --kache-rev '"$rev"' "$@" &
pid=$!
trap "kill -TERM $pid 2>/dev/null" INT TERM
wait "$pid" || status=$?
while kill -0 "$pid" 2>/dev/null; do wait "$pid" || status=$?; done
exit "$status"
' cgc "$@"
