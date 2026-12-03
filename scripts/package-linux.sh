#!/usr/bin/env bash
# Build Hyperlime and package it for Linux into target/dist/:
#   hyperlime-VERSION-linux-ARCH.tar.gz   (portable; also the Flatpak source)
#   hyperlime_VERSION_DEBARCH.deb         (dpkg-deb)
#   hyperlime-VERSION-1.ARCH.rpm          (rpmbuild, when installed)
#   Hyperlime-VERSION-ARCH.AppImage       (appimagetool, when on PATH or $APPIMAGETOOL)
#
# Layout everywhere: lib/hyperlime/{hyperlime,subl}; bin/hyperlime is the
# `subl` launcher (a terminal is not held by the editor), the desktop entry
# runs it too. A `subl` command is not installed (Sublime Text's packages
# own that name); `ln -s /usr/lib/hyperlime/subl ~/.local/bin/subl` adds it.
#
# Options: --no-build (use target/dist-release as is), --flatpak (also fill in
# the Flatpak manifest's version and checksum into target/dist).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

BUILD=1
FLATPAK=0
for a in "$@"; do
  case "$a" in
    --no-build) BUILD=0 ;;
    --flatpak) FLATPAK=1 ;;
    *) echo "unknown option $a" >&2; exit 2 ;;
  esac
done

if [ "$BUILD" = 1 ]; then
  cargo build --profile dist-release -p hyperlime -p hl-subl
fi

BIN="$ROOT/target/dist-release"
VERSION="$(grep -m1 '^version' Cargo.toml | sed -E 's/.*"([^"]+)".*/\1/')"
ARCH="$(uname -m)"
case "$ARCH" in
  x86_64) DEBARCH=amd64 ;;
  aarch64) DEBARCH=arm64 ;;
  *) DEBARCH="$ARCH" ;;
esac
DATE="$(date -u +%Y-%m-%d)"
DIST="$ROOT/target/dist"
WORK="$ROOT/target/package-linux"
rm -rf "$WORK"
mkdir -p "$DIST" "$WORK"

# Installs the files under prefix $1 (e.g. $STAGE/usr).
install_tree() {
  local p="$1"
  install -Dm755 "$BIN"/hyperlime "$p/lib/hyperlime/hyperlime"
  install -Dm755 "$BIN"/subl "$p/lib/hyperlime/subl"
  mkdir -p "$p/bin"
  ln -sf ../lib/hyperlime/subl "$p/bin/hyperlime"
  install -Dm644 packaging/linux/org.hyperlime.Hyperlime.desktop \
    "$p/share/applications/org.hyperlime.Hyperlime.desktop"
  install -Dm644 assets/icons/hyperlime-256.png \
    "$p/share/icons/hicolor/256x256/apps/org.hyperlime.Hyperlime.png"
  mkdir -p "$p/share/metainfo"
  sed -e "s/@VERSION@/$VERSION/" -e "s/@DATE@/$DATE/" \
    packaging/linux/org.hyperlime.Hyperlime.metainfo.xml \
    > "$p/share/metainfo/org.hyperlime.Hyperlime.metainfo.xml"
  install -Dm644 LICENSE "$p/share/doc/hyperlime/LICENSE"
  install -Dm644 README.md "$p/share/doc/hyperlime/README.md"
}

# --- tarball: a flat folder runnable in place.
TAR_ROOT="$WORK/hyperlime-$VERSION"
mkdir -p "$TAR_ROOT"
install -Dm755 "$BIN"/hyperlime "$TAR_ROOT/hyperlime"
install -Dm755 "$BIN"/subl "$TAR_ROOT/subl"
install_tree "$TAR_ROOT/share-tmp"
mv "$TAR_ROOT/share-tmp/share" "$TAR_ROOT/share"
rm -rf "$TAR_ROOT/share-tmp"
cp LICENSE README.md "$TAR_ROOT/"
TARBALL="$DIST/hyperlime-$VERSION-linux-$ARCH.tar.gz"
tar -C "$WORK" -czf "$TARBALL" "hyperlime-$VERSION"
echo "built $TARBALL"

# --- .deb
DEB="$WORK/deb"
install_tree "$DEB/usr"
mkdir -p "$DEB/DEBIAN"
SIZE="$(du -sk "$DEB/usr" | cut -f1)"
cat > "$DEB/DEBIAN/control" <<CONTROL
Package: hyperlime
Version: $VERSION
Architecture: $DEBARCH
Maintainer: Hyperlime contributors <noreply@github.com>
Installed-Size: $SIZE
Depends: libc6, libgcc-s1, libxkbcommon0, libvulkan1 | libgl1, libwayland-client0 | libx11-6
Recommends: python3, git, curl
Section: editors
Priority: optional
Homepage: https://github.com/wolfposd/hyperlime-text
Description: Open-source, Sublime-compatible text editor
 A fast, GPU-rendered text editor that reads Sublime Text packages:
 syntaxes, colour schemes, themes, key bindings and Python plugins.
CONTROL
DEBFILE="$DIST/hyperlime_${VERSION}_${DEBARCH}.deb"
dpkg-deb --root-owner-group --build "$DEB" "$DEBFILE" >/dev/null
echo "built $DEBFILE"

# --- .rpm
if command -v rpmbuild >/dev/null 2>&1; then
  RPM="$WORK/rpm"
  mkdir -p "$RPM"/{BUILD,RPMS,SOURCES,SPECS,SRPMS,stage}
  install_tree "$RPM/stage/usr"
  cat > "$RPM/SPECS/hyperlime.spec" <<SPEC
Name: hyperlime
Version: $VERSION
Release: 1
Summary: Open-source, Sublime-compatible text editor
License: MIT
URL: https://github.com/wolfposd/hyperlime-text
Recommends: python3, git, curl
AutoReqProv: yes
%global debug_package %{nil}
%global __strip /bin/true

%description
A fast, GPU-rendered text editor that reads Sublime Text packages.

%install
cp -a $RPM/stage/. %{buildroot}/

%files
/usr/bin/hyperlime
/usr/lib/hyperlime
/usr/share/applications/org.hyperlime.Hyperlime.desktop
/usr/share/icons/hicolor/256x256/apps/org.hyperlime.Hyperlime.png
/usr/share/metainfo/org.hyperlime.Hyperlime.metainfo.xml
/usr/share/doc/hyperlime
SPEC
  rpmbuild --quiet --define "_topdir $RPM" -bb "$RPM/SPECS/hyperlime.spec"
  cp "$RPM"/RPMS/*/*.rpm "$DIST/"
  echo "built $(ls "$RPM"/RPMS/*/*.rpm | xargs -n1 basename)"
else
  echo "rpmbuild not found: no .rpm"
fi

# --- AppImage
TOOL="${APPIMAGETOOL:-$(command -v appimagetool || true)}"
if [ -n "$TOOL" ]; then
  APPDIR="$WORK/Hyperlime.AppDir"
  install_tree "$APPDIR/usr"
  cp packaging/linux/org.hyperlime.Hyperlime.desktop "$APPDIR/"
  cp assets/icons/hyperlime-256.png "$APPDIR/org.hyperlime.Hyperlime.png"
  cat > "$APPDIR/AppRun" <<'APPRUN'
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
exec "$HERE/usr/lib/hyperlime/subl" "$@"
APPRUN
  chmod 755 "$APPDIR/AppRun"
  APPIMAGE="$DIST/Hyperlime-$VERSION-$ARCH.AppImage"
  ARCH="$ARCH" "$TOOL" --no-appstream "$APPDIR" "$APPIMAGE" >/dev/null
  echo "built $APPIMAGE"
else
  echo "appimagetool not found: no AppImage"
fi

# --- Flatpak manifest for this release
if [ "$FLATPAK" = 1 ]; then
  SUM="$(sha256sum "$TARBALL" | cut -d' ' -f1)"
  sed -e "s/@VERSION@/$VERSION/g" -e "s/@SHA256@/$SUM/" \
    packaging/linux/org.hyperlime.Hyperlime.yml > "$DIST/org.hyperlime.Hyperlime.yml"
  echo "wrote $DIST/org.hyperlime.Hyperlime.yml"
fi
