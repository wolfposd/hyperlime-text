#!/usr/bin/env bash
# Start a Hyperlime release: set the version, commit, tag and push.
#
# Sets `version` in the root Cargo.toml (and the workspace crates' versions
# in Cargo.lock), commits "Bump version to X.Y.Z", pushes the branch, then
# creates the annotated tag vX.Y.Z and pushes it. The tag starts the Release
# workflow (see docs/releasing.md), which builds the packages and drafts the
# GitHub release for you to publish.
#
# Refuses to run unless the tree is clean, you are on the release branch, it
# is level with its upstream and the tag does not exist yet, locally or on
# the remote.
#
# Usage: scripts/release.sh [--dry-run] VERSION
#   VERSION     the new version without the leading v, such as 0.1.4
#   --dry-run   check everything and say what would happen; change nothing
#
# Environment:
#   REMOTE   the remote to push to        (default origin)
#   BRANCH   the branch releases come from (default main)
set -euo pipefail

REMOTE="${REMOTE:-origin}"
BRANCH="${BRANCH:-main}"

DRY=0
VERSION=""
for a in "$@"; do
  case "$a" in
    --dry-run) DRY=1 ;;
    -h|--help) sed -n '2,/^set /p' "$0" | sed '$d; s/^# \{0,1\}//'; exit 0 ;;
    -*) echo "unknown option $a" >&2; exit 2 ;;
    *) VERSION="${a#v}" ;;
  esac
done

die() { echo "error: $*" >&2; exit 1; }

[ -n "$VERSION" ] || die "give the new version, e.g. scripts/release.sh 0.1.4"
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] \
  || die "'$VERSION' is not a version like 1.2.3 or 1.2.3-rc.1"
TAG="v$VERSION"

cd "$(git rev-parse --show-toplevel)"

CURRENT="$(grep -m1 '^version' Cargo.toml | sed -E 's/.*"([^"]+)".*/\1/')"
[ -n "$CURRENT" ] || die "no version in Cargo.toml"
[ "$CURRENT" != "$VERSION" ] || die "Cargo.toml already says $VERSION"

[ -z "$(git status --porcelain)" ] || die "the working tree is not clean"
[ "$(git rev-parse --abbrev-ref HEAD)" = "$BRANCH" ] \
  || die "not on $BRANCH (on $(git rev-parse --abbrev-ref HEAD))"
git fetch --quiet "$REMOTE" "$BRANCH"
[ "$(git rev-parse HEAD)" = "$(git rev-parse "$REMOTE/$BRANCH")" ] \
  || die "$BRANCH is not level with $REMOTE/$BRANCH; pull or push first"
! git rev-parse -q --verify "refs/tags/$TAG" >/dev/null \
  || die "the tag $TAG already exists locally"
[ -z "$(git ls-remote --tags "$REMOTE" "refs/tags/$TAG")" ] \
  || die "the tag $TAG already exists on $REMOTE"

echo "Release $TAG: $CURRENT -> $VERSION on $BRANCH ($REMOTE)"
if [ "$DRY" = 1 ]; then
  echo "dry run: would set the version, commit, push $BRANCH, tag $TAG and push it"
  exit 0
fi

# The first `version` line is the workspace's.
awk -v v="$VERSION" '!done && /^version[ \t]*=/ { print "version = \"" v "\""; done = 1; next } { print }' \
  Cargo.toml > Cargo.toml.new
mv Cargo.toml.new Cargo.toml
# Brings the workspace crates' versions in Cargo.lock along; no other
# dependency moves.
cargo update --workspace --quiet

CHANGED="$(git status --porcelain | awk '{print $2}' | sort | tr '\n' ' ')"
[ "$CHANGED" = "Cargo.lock Cargo.toml " ] \
  || die "expected only Cargo.toml and Cargo.lock to change, got: $CHANGED"

git add Cargo.toml Cargo.lock
git commit --quiet -m "Bump version to $VERSION"
git push "$REMOTE" "$BRANCH"
git tag -a "$TAG" -m "$TAG"
git push "$REMOTE" "$TAG"

echo "Pushed $BRANCH and $TAG. The Release workflow now builds the packages and"
echo "drafts the release; check the draft and publish it (docs/releasing.md)."
