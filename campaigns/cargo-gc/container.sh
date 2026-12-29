#!/bin/sh
set -u

[ "$#" -ge 1 ] || {
	echo "container.sh: linux.sh runs this inside the container: container.sh COMMAND [REPLAY-ARGS]..." >&2
	exit 2
}
status=0
mounted=
cleanup() {
	for root in $mounted; do
		df -k "$root" >>"/w/results/$CGC_NAME.df" 2>&1
		umount "$root" || umount -l "$root"
	done
	mounted=
	chown -R "$CGC_OWNER" /w/results /w/cargo-home /w/runs /w/images
}
attached() {
	for backing in /sys/block/loop*/loop/backing_file; do
		[ -r "$backing" ] || continue
		case "$(cat "$backing")" in
		*"/$1") return 0 ;;
		esac
	done
	return 1
}
# XFS on a loop device left 31,046 kworkers on a shared Linux 7.3.9 host and exhausted its PIDs.
if [ "$CGC_FS" = xfs ] && ! grep -qw hypervisor /proc/cpuinfo; then
	echo "container.sh: refusing to mount XFS on a loop device outside a virtual machine: it can exhaust the host's PIDs; run the container daemon in a disposable VM" >&2
	exit 2
fi
trap cleanup EXIT
case "$CGC_FS" in
xfs | ext4-image)
	apk add --no-cache --quiet xfsprogs e2fsprogs || exit 1
	for arm in arm-0 arm-1; do
		name=$CGC_NAME-$arm.img
		image=/w/images/$name
		root=$CGC_WORK/$arm
		if [ ! -e "$image" ]; then
			truncate -s "$CGC_IMAGE_SIZE" "$image" || exit 1
			if [ "$CGC_FS" = xfs ]; then
				mkfs.xfs -m reflink=1 "$image" >"/w/results/$name.mkfs" || exit 1
			else
				mkfs.ext4 -F -m 0 "$image" >"/w/results/$name.mkfs" 2>&1 || exit 1
			fi
		fi
		if attached "$name"; then
			echo "container.sh: $image is still attached to a loop device; wait until the container that mounted it is gone" >&2
			exit 1
		fi
		mkdir -p "$root" && mount -o loop "$image" "$root" || exit 1
		mounted="$mounted $root"
	done
	;;
esac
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
