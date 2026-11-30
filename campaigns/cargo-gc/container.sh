#!/bin/sh
set -u

[ "$#" -ge 1 ] || {
	echo "container.sh: linux.sh runs this inside the container: container.sh COMMAND [REPLAY-ARGS]..." >&2
	exit 2
}
status=0
image=/w/$CGC_NAME.xfs.img
cleanup() {
	if [ "$CGC_FS" = xfs ]; then
		df -k /x >"/w/results/$CGC_NAME.df" 2>&1
		umount /x || umount -l /x
		rm -f "$image"
	fi
	chown -R "$CGC_OWNER" /w/results /w/cargo-home /w/runs
}
trap cleanup EXIT
if [ "$CGC_FS" = xfs ]; then
	apk add --no-cache --quiet xfsprogs || exit 1
	truncate -s "$CGC_XFS_SIZE" "$image" || exit 1
	mkfs.xfs -m reflink=1 "$image" >"/w/results/$CGC_NAME.mkfs" || exit 1
	mkdir -p /x && mount -o loop "$image" /x || exit 1
fi
python3 -I /k/campaigns/cargo-gc/replay.py "$@" \
	--config /k/campaigns/cargo-gc/nushell.json --kache /k/target/release/kache \
	--source "/w/src/$CGC_PROJECT" --work "$CGC_WORK" --cargo-home /w/cargo-home \
	--results "/w/results/$CGC_NAME.json" --logs "/w/results/$CGC_NAME-logs" \
	--label "$CGC_NAME" --kache-rev "$CGC_REV" &
pid=$!
trap 'kill -TERM "$pid" 2>/dev/null' INT TERM
wait "$pid" || status=$?
while kill -0 "$pid" 2>/dev/null; do wait "$pid" || status=$?; done
trap - EXIT INT TERM
cleanup
if [ "$status" -gt 128 ]; then
	kill -s "$(kill -l "$status")" "$$"
fi
exit "$status"
