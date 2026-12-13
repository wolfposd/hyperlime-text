#!/usr/bin/env bash
# Build Hyperlime and assemble Hyperlime.app (macOS) in target/dist/.
#
# Options:
#   --universal   build for arm64 and x86_64 and join them with lipo
#   --dmg         also make target/dist/Hyperlime-VERSION-macos.dmg
#   --cask        also write target/dist/hyperlime.rb, the Homebrew cask for the
#                 .dmg (needs --dmg; the cask clears the quarantine flag unless
#                 the .dmg was notarized)
#   --no-build    use the binaries already in target/dist-release
#   --no-python   don't bundle Python 3.8 (the plugin host then uses the
#                 system's python3); universal builds don't bundle it either
#
# Signing and notarization happen only when the environment provides them
# (the release workflow passes repository secrets):
#   MACOS_SIGN_IDENTITY   e.g. "Developer ID Application: Name (TEAMID)";
#                         without it the app is ad-hoc signed
#   MACOS_NOTARY_PROFILE  a `xcrun notarytool store-credentials` profile, or
#   MACOS_NOTARY_APPLE_ID, MACOS_NOTARY_TEAM_ID, MACOS_NOTARY_PASSWORD
#                         (an app-specific password)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

UNIVERSAL=0
DMG=0
CASK=0
BUILD=1
PYTHON=1
for a in "$@"; do
  case "$a" in
    --universal) UNIVERSAL=1 ;;
    --dmg) DMG=1 ;;
    --cask) CASK=1 ;;
    --no-build) BUILD=0 ;;
    --no-python) PYTHON=0 ;;
    *) echo "unknown option $a" >&2; exit 2 ;;
  esac
done
if [ "$CASK" = 1 ] && [ "$DMG" != 1 ]; then
  echo "error: --cask needs --dmg" >&2
  exit 2
fi

# Homebrew's rustup and the standard rustup installer don't always put cargo on PATH.
if ! command -v cargo >/dev/null 2>&1; then
  for dir in /opt/homebrew/opt/rustup/bin /usr/local/opt/rustup/bin "$HOME/.cargo/bin"; do
    if [ -x "$dir/cargo" ]; then
      PATH="$dir:$PATH"
      break
    fi
  done
fi
command -v cargo >/dev/null 2>&1 || { echo "error: cargo not found; install Rust via rustup" >&2; exit 1; }

BIN="$ROOT/target/dist-release"
if [ "$UNIVERSAL" = 1 ]; then
  BIN="$ROOT/target/universal"
  if [ "$BUILD" = 1 ]; then
    for t in aarch64-apple-darwin x86_64-apple-darwin; do
      rustup target add "$t" >/dev/null
      cargo build --profile dist-release --target "$t" -p hyperlime -p hl-hlime
    done
  fi
  mkdir -p "$BIN"
  for b in hyperlime hlime; do
    lipo -create -output "$BIN/$b" \
      "target/aarch64-apple-darwin/dist-release/$b" \
      "target/x86_64-apple-darwin/dist-release/$b"
  done
elif [ "$BUILD" = 1 ]; then
  cargo build --profile dist-release -p hyperlime -p hl-hlime
fi

VERSION="$(grep -m1 '^version' Cargo.toml | sed -E 's/.*"([^"]+)".*/\1/')"
DIST="$ROOT/target/dist"
APP="$DIST/Hyperlime.app"

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$APP/Contents/SharedSupport/bin"
cp "$BIN/hyperlime" "$APP/Contents/MacOS/hyperlime"
# The terminal command, like Sublime's: ln -s "/Applications/Hyperlime.app/Contents/SharedSupport/bin/hlime" ~/bin/hlime
cp "$BIN/hlime" "$APP/Contents/SharedSupport/bin/hlime"
cp assets/icons/hyperlime.icns "$APP/Contents/Resources/hyperlime.icns"
cp assets/icons/hyperlime-document.icns "$APP/Contents/Resources/hyperlime-document.icns"

UTIS=(
  public.plain-text public.text public.source-code public.script
  public.shell-script public.python-script public.ruby-script
  public.perl-script public.php-script public.c-source public.c-header
  public.c-plus-plus-source public.c-plus-plus-header
  public.objective-c-source com.netscape.javascript-source public.json
  public.xml public.yaml net.daringfireball.markdown public.html public.css
)
EXTS=(
  sublime-settings sublime-keymap sublime-mousemap sublime-commands
  sublime-menu sublime-syntax sublime-color-scheme sublime-theme
  sublime-build sublime-completions sublime-snippet sublime-macro
  sublime-project tmTheme tmPreferences tmLanguage
)

{
  cat <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Hyperlime</string>
  <key>CFBundleDisplayName</key><string>Hyperlime</string>
  <key>CFBundleIdentifier</key><string>org.hyperlime.Hyperlime</string>
  <key>CFBundleExecutable</key><string>hyperlime</string>
  <key>CFBundleIconFile</key><string>hyperlime</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>CFBundleDocumentTypes</key>
  <array>
    <dict>
      <key>CFBundleTypeName</key><string>Text Document</string>
      <key>CFBundleTypeRole</key><string>Editor</string>
      <key>LSHandlerRank</key><string>Alternate</string>
      <key>CFBundleTypeIconFile</key><string>hyperlime-document</string>
      <key>LSItemContentTypes</key>
      <array>
PLIST
  for u in "${UTIS[@]}"; do echo "        <string>$u</string>"; done
  cat <<PLIST
      </array>
    </dict>
    <dict>
      <key>CFBundleTypeName</key><string>Sublime Package Resource</string>
      <key>CFBundleTypeRole</key><string>Editor</string>
      <key>LSHandlerRank</key><string>Alternate</string>
      <key>CFBundleTypeIconFile</key><string>hyperlime-document</string>
      <key>CFBundleTypeExtensions</key>
      <array>
PLIST
  for e in "${EXTS[@]}"; do echo "        <string>$e</string>"; done
  cat <<PLIST
      </array>
    </dict>
  </array>
</dict>
</plist>
PLIST
} > "$APP/Contents/Info.plist"

plutil -lint "$APP/Contents/Info.plist"

# --- the Python the plugin host runs on (Resources/python, found by
# plugins::bundled_interpreter)
if [ "$PYTHON" = 1 ] && [ "$UNIVERSAL" = 1 ]; then
  echo "note: universal builds don't bundle Python; the plugin host uses the system's python3"
  PYTHON=0
fi
if [ "$PYTHON" = 1 ]; then
  case "$(uname -m)" in
    arm64) PY_TARGET=aarch64-apple-darwin ;;
    x86_64) PY_TARGET=x86_64-apple-darwin ;;
    *) echo "error: no bundled Python for $(uname -m)" >&2; exit 1 ;;
  esac
  scripts/fetch-python.sh "$PY_TARGET" "$APP/Contents/Resources/python"
fi

# --- signing (inside out: the launcher, then the app)
ENTITLEMENTS="$ROOT/packaging/macos/entitlements.plist"
if [ -n "${MACOS_SIGN_IDENTITY:-}" ]; then
  SIGN=(codesign --force --timestamp --options runtime --entitlements "$ENTITLEMENTS" --sign "$MACOS_SIGN_IDENTITY")
else
  SIGN=(codesign --force --sign -)
fi
if [ -d "$APP/Contents/Resources/python" ]; then
  # Every Mach-O file (the interpreter, libpython, extension modules) needs its
  # own signature; the app's seal then covers them as resources.
  while IFS= read -r f; do
    if file -b "$f" | grep -q Mach-O; then
      "${SIGN[@]}" "$f"
    fi
  done < <(find "$APP/Contents/Resources/python" -type f)
fi
"${SIGN[@]}" "$APP/Contents/SharedSupport/bin/hlime"
"${SIGN[@]}" "$APP"
codesign --verify --strict "$APP"
echo "Built $APP"

NOTARIZED=0
notarize() {
  local file="$1"
  if [ -z "${MACOS_SIGN_IDENTITY:-}" ]; then
    return
  fi
  if [ -n "${MACOS_NOTARY_PROFILE:-}" ]; then
    xcrun notarytool submit "$file" --keychain-profile "$MACOS_NOTARY_PROFILE" --wait
  elif [ -n "${MACOS_NOTARY_APPLE_ID:-}" ]; then
    xcrun notarytool submit "$file" --apple-id "$MACOS_NOTARY_APPLE_ID" \
      --team-id "$MACOS_NOTARY_TEAM_ID" --password "$MACOS_NOTARY_PASSWORD" --wait
  else
    echo "no notarization credentials: $file is signed but not notarized"
    return
  fi
  xcrun stapler staple "$file"
  NOTARIZED=1
}

if [ "$DMG" = 1 ]; then
  # macos-universal, or macos-ARCH (arm64, x86_64) for the machine's own build
  SUFFIX="macos-$(uname -m)"
  [ "$UNIVERSAL" = 1 ] && SUFFIX="macos-universal"
  DMGFILE="$DIST/Hyperlime-$VERSION-$SUFFIX.dmg"
  STAGE="$(mktemp -d)"
  cp -R "$APP" "$STAGE/"
  ln -s /Applications "$STAGE/Applications"
  rm -f "$DMGFILE"
  hdiutil create -volname "Hyperlime $VERSION" -srcfolder "$STAGE" -fs HFS+ -format UDZO "$DMGFILE"
  rm -rf "$STAGE"
  if [ -n "${MACOS_SIGN_IDENTITY:-}" ]; then
    codesign --force --timestamp --sign "$MACOS_SIGN_IDENTITY" "$DMGFILE"
  fi
  notarize "$DMGFILE"
  echo "Built $DMGFILE"
fi

# --- Homebrew cask for this release
if [ "$CASK" = 1 ]; then
  SUM="$(shasum -a 256 "$DMGFILE" | cut -d' ' -f1)"
  CASKFILE="$DIST/hyperlime.rb"
  sed -e "s/@VERSION@/$VERSION/g" -e "s/@SHA256@/$SUM/" -e "s/@SUFFIX@/$SUFFIX/g" \
    packaging/macos/hyperlime.rb > "$CASKFILE"
  if [ "$UNIVERSAL" = 1 ]; then
    sed -i '' '/@ARCH@/d' "$CASKFILE"
  else
    sed -i '' "s/@ARCH@/$(uname -m)/" "$CASKFILE"
  fi
  if [ "$NOTARIZED" = 1 ]; then
    # Notarized: Gatekeeper accepts the quarantined app, so drop the workaround.
    sed -i '' '/# unsigned-begin/,/# unsigned-end/d' "$CASKFILE"
  else
    sed -i '' -e '/# unsigned-begin/d' -e '/# unsigned-end/d' "$CASKFILE"
  fi
  echo "Wrote $CASKFILE"
fi
