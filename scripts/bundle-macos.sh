#!/usr/bin/env bash
# Build Hyperlime and assemble target/release/Hyperlime.app (macOS).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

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

cargo build -p hyperlime --release

VERSION="$(grep -m1 '^version' Cargo.toml | sed -E 's/.*"([^"]+)".*/\1/')"
APP="$ROOT/target/release/Hyperlime.app"

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/hyperlime "$APP/Contents/MacOS/hyperlime"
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
echo "Built $APP"
