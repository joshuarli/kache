#!/bin/sh
# Build the aube lane mirror: upstream plus the two synthetic edit commits the
# shootout measures. Upstream's PR #1086 aube rows build c95323df with one
# earlier single-file commit undone — e040ee1f (top crate) or 478121b5
# (aube-resolver) — so each child tree differs from the seed by exactly one
# commit's change. Both reverts apply cleanly, so each synthetic commit is
# c95323df with the revert applied, giving real parent/child pairs the engine
# can clone. Prints the two commit SHAs; pin them in the aube pull scenarios.
set -eu

mirror=/var/tmp/mbx-lanes/mirrors/aube.git
seed=c95323dfd3082a242faf51b20ac5cf028f137538

mkdir -p /var/tmp/mbx-lanes/mirrors
if [ ! -d "$mirror" ]; then
    git clone --bare --single-branch https://github.com/aubepkg/aube.git "$mirror" >/dev/null 2>&1
fi

stage=$(mktemp -d /var/tmp/mbx-lanes/aube-stage.XXXXXX)
trap 'rm -rf "$stage"' EXIT
git clone -q "$mirror" "$stage/wt" 2>/dev/null
cd "$stage/wt"
git checkout -q "$seed"

export GIT_AUTHOR_NAME=bench GIT_AUTHOR_EMAIL=bench@localhost \
    GIT_AUTHOR_DATE="2026-12-01T00:00:00Z" \
    GIT_COMMITTER_NAME=bench GIT_COMMITTER_EMAIL=bench@localhost \
    GIT_COMMITTER_DATE="2026-12-01T00:00:00Z"

construct() {
    undone=$1
    git revert --no-commit "$undone" >/dev/null 2>&1
    tree=$(git write-tree)
    commit=$(git commit-tree "$tree" -p "$seed" -m "bench: c95323df with $undone undone

Synthetic shootout edit tree constructed by campaigns/mbx/build-aube-mirror.sh.
The tree equals $seed with the single-file commit $undone reverted cleanly,
reproducing the aube after-a-commit shape of upstream mr-boxington PR #1086.")
    git reset -q --hard "$seed"
    echo "$commit"
}

top=$(construct e040ee1f2baf21ddf1e27dc0e3046a16d0d3e384)
mid=$(construct 478121b5d9475b9ef710022009d6cebf6bd573a3)
git push -q "$mirror" "$top:refs/bench/top-edit" "$mid:refs/bench/mid-edit" 2>/dev/null \
    || git -C "$mirror" fetch "$stage/wt" "$top" "$mid" 2>/dev/null \
    || { git -C "$mirror" config receive.denyNonFastForwards false 2>/dev/null; git push -q "$mirror" "$top:refs/bench/top-edit" "$mid:refs/bench/mid-edit"; }
echo "top-edit: $top"
echo "mid-edit: $mid"
