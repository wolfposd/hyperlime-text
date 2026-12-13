#!/usr/bin/env bash
# Download the Python the plugin host runs on, and unpack it into DEST
# (DEST/bin/python3.8, DEST/lib/python3.8, ...).
#
#   scripts/fetch-python.sh TARGET DEST
#
# TARGET is a python-build-standalone triple: aarch64-apple-darwin or
# x86_64-apple-darwin. Packages for Sublime Text target Python 3.8 (Package
# Control reports version 4200 and installs libraries into Lib/python38), and
# the system's Python is a poor fit (macOS's /usr/bin/python3 links LibreSSL,
# Homebrew's is too new for old packages), so releases carry their own.
#
# 3.8.20 from release 20241002 is the last python-build-standalone build of
# 3.8. Archives are cached in target/python-cache and checked against the
# pinned SHA-256 before they are used.
set -euo pipefail

PBS_RELEASE=20241002
PY_VERSION=3.8.20

case "${1:-}" in
  aarch64-apple-darwin)
    SHA256=30ba44af64e599bde7307908393374bdcd99e185bf9b3c9de3f697f3fbe6bf8f ;;
  x86_64-apple-darwin)
    SHA256=375b6eead6c852cabbf3ccfd43dc4f6dd4c36381bf74c9a7910acb839fd5c57f ;;
  *) echo "usage: $0 aarch64-apple-darwin|x86_64-apple-darwin DEST" >&2; exit 2 ;;
esac
TARGET="$1"
DEST="${2:?usage: $0 TARGET DEST}"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CACHE="$ROOT/target/python-cache"
NAME="cpython-$PY_VERSION+$PBS_RELEASE-$TARGET-install_only_stripped.tar.gz"
FILE="$CACHE/$NAME"

check() { [ "$(shasum -a 256 "$1" | cut -d' ' -f1)" = "$SHA256" ]; }

mkdir -p "$CACHE"
if [ ! -f "$FILE" ] || ! check "$FILE"; then
  # The "+" in the name must be escaped in the URL.
  curl -fsSL --retry 3 -o "$FILE.part" \
    "https://github.com/astral-sh/python-build-standalone/releases/download/$PBS_RELEASE/${NAME//+/%2B}"
  mv "$FILE.part" "$FILE"
  check "$FILE" || { echo "error: $NAME does not match its pinned checksum" >&2; rm -f "$FILE"; exit 1; }
fi

rm -rf "$DEST"
mkdir -p "$DEST"
# The archive's top-level directory is "python".
tar -xzf "$FILE" -C "$DEST" --strip-components=1

# Not needed to run plugins; saves size.
rm -rf "$DEST/share" "$DEST/include" "$DEST/lib/pkgconfig" \
  "$DEST/lib/python3.8/test" "$DEST/lib/python3.8/idlelib" \
  "$DEST/lib/python3.8/tkinter" "$DEST/lib/python3.8/turtledemo" \
  "$DEST/lib/python3.8/lib2to3/tests" "$DEST/lib/python3.8/ensurepip"
find "$DEST" -name __pycache__ -type d -prune -exec rm -rf {} +
echo "Python $PY_VERSION ($TARGET) in $DEST"
