#!/usr/bin/env bash
# Publish the latest GitHub release of Hyperlime to the Homebrew tap.
#
# Downloads the release's hyperlime.rb (the cask the release workflow
# generates), commits it to Casks/hyperlime.rb in the tap repository and
# pushes. Everything happens in a temporary directory that is removed
# afterwards. Needs `gh` (logged in) and push access to the tap.
#
# Usage: scripts/publish-homebrew.sh [--dry-run] [TAG]
#   --dry-run   do everything except the push
#   TAG         a release tag such as v0.1.0 (default: the latest release)
#
# Environment:
#   REPO       the release's repository   (default wolfposd/hyperlime-text)
#   TAP_REPO   the tap's clone URL        (default git@github.com:wolfposd/homebrew-tap.git)
set -euo pipefail

REPO="${REPO:-wolfposd/hyperlime-text}"
TAP_REPO="${TAP_REPO:-git@github.com:wolfposd/homebrew-tap.git}"

DRY=0
TAG=""
for a in "$@"; do
  case "$a" in
    --dry-run) DRY=1 ;;
    -h|--help) sed -n '2,/^set /p' "$0" | sed '$d; s/^# \{0,1\}//'; exit 0 ;;
    -*) echo "unknown option $a" >&2; exit 2 ;;
    *) TAG="$a" ;;
  esac
done

command -v gh >/dev/null 2>&1 || { echo "error: gh not found (brew install gh)" >&2; exit 1; }

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

# Without a tag, gh picks the latest published release (never a draft).
if [ -z "$TAG" ]; then
  TAG="$(gh release view -R "$REPO" --json tagName --jq .tagName)"
fi
echo "Release: $TAG"

gh release download "$TAG" -R "$REPO" -p hyperlime.rb -D "$WORK/release"
CASK="$WORK/release/hyperlime.rb"

# A cheap sanity check before it goes anywhere public.
grep -q '^cask "hyperlime" do' "$CASK" || { echo "error: $TAG's hyperlime.rb is not the hyperlime cask" >&2; exit 1; }
if command -v ruby >/dev/null 2>&1; then ruby -c "$CASK" >/dev/null; fi
VERSION="$(sed -nE 's/^[[:space:]]*version "([^"]+)".*/\1/p' "$CASK" | head -1)"
[ -n "$VERSION" ] || { echo "error: no version in hyperlime.rb" >&2; exit 1; }
if [ "v$VERSION" != "$TAG" ]; then
  echo "error: release $TAG contains a cask for version $VERSION" >&2
  exit 1
fi

git clone --quiet "$TAP_REPO" "$WORK/tap"
mkdir -p "$WORK/tap/Casks"
cp "$CASK" "$WORK/tap/Casks/hyperlime.rb"

cd "$WORK/tap"
git add Casks/hyperlime.rb
if git diff --cached --quiet; then
  echo "The tap already has hyperlime $VERSION. Nothing to do."
  exit 0
fi

git commit --quiet -m "hyperlime $VERSION"
if [ "$DRY" = 1 ]; then
  echo "Dry run: committed locally in a temporary clone, not pushed."
  git --no-pager show --stat --oneline HEAD
  exit 0
fi
git push --quiet origin HEAD
echo "Published hyperlime $VERSION to $TAP_REPO"
echo "Install with: brew install --cask wolfposd/tap/hyperlime"
