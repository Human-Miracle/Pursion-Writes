#!/usr/bin/env bash
# Builds a shareable, universal (Apple Silicon + Intel) "Pursion Writes" disk image:
#
#   scripts/package.sh
#
# Output: target/dist/Pursion-Writes-<version>.dmg
#
# Signing: if SIGN_IDENTITY is set to a "Developer ID Application: ..." identity
# (and NOTARY_PROFILE names a `xcrun notarytool store-credentials` profile), the
# app is signed with the hardened runtime and the DMG is notarised and stapled,
# so it opens on other Macs without warnings. Otherwise the app is ad-hoc signed
# and recipients must approve it once (see "How to open.txt" inside the DMG).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_NAME="Pursion Writes"
BIN_NAME="pursion-writes"
APP="$ROOT/target/bundle/$APP_NAME.app"
DIST="$ROOT/target/dist"
export MACOSX_DEPLOYMENT_TARGET=13.0

if ! command -v cargo >/dev/null 2>&1 && [ -f "$HOME/.cargo/env" ]; then
  # shellcheck disable=SC1091
  source "$HOME/.cargo/env"
fi

VERSION="$(awk -F'"' '/^\[/ { sec = $0 } sec == "[workspace.package]" && /^version[[:space:]]*=/ { print $2; exit }' "$ROOT/Cargo.toml")"

echo "==> Assembling the app bundle (Apple Silicon build)"
"$ROOT/scripts/bundle.sh"

echo "==> Building for Intel and Apple Silicon"
(cd "$ROOT" && cargo build --release -p pursion-writes --target x86_64-apple-darwin)
(cd "$ROOT" && cargo build --release -p pursion-writes --target aarch64-apple-darwin)

echo "==> Making a universal binary"
lipo -create \
  "$ROOT/target/x86_64-apple-darwin/release/$BIN_NAME" \
  "$ROOT/target/aarch64-apple-darwin/release/$BIN_NAME" \
  -output "$APP/Contents/MacOS/$BIN_NAME"
lipo -archs "$APP/Contents/MacOS/$BIN_NAME"

if [ -n "${SIGN_IDENTITY:-}" ]; then
  echo "==> Signing with $SIGN_IDENTITY (hardened runtime)"
  ENT="$(mktemp)"
  cat > "$ENT" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>com.apple.security.device.audio-input</key><true/>
</dict></plist>
EOF
  codesign --force --deep --options runtime --timestamp --entitlements "$ENT" -s "$SIGN_IDENTITY" "$APP"
  rm -f "$ENT"
else
  echo "==> Ad-hoc signing (no Developer ID set)"
  codesign --force --deep -s - "$APP"
fi
codesign -v --strict "$APP"

echo "==> Building the disk image"
STAGE="$(mktemp -d)"
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
if [ -z "${SIGN_IDENTITY:-}" ]; then
  cat > "$STAGE/How to open.txt" <<'EOF'
Pursion Writes — installing

1. Drag "Pursion Writes" onto the Applications folder.
2. Open Applications and double-click Pursion Writes.

The first time, macOS may say the app "cannot be opened" or is "from an
unidentified developer", because this build is not notarised by Apple.
To allow it once:

  • macOS 15 and later: click Done, then open System Settings › Privacy &
    Security, scroll down and click "Open Anyway" next to Pursion Writes,
    then confirm.
  • macOS 13–14: right-click (Control-click) the app in Applications,
    choose Open, then click Open in the dialog.

After that it opens normally. Requires macOS 13 or later
(Apple Silicon or Intel).
EOF
fi
mkdir -p "$DIST"
DMG="$DIST/Pursion-Writes-$VERSION.dmg"
rm -f "$DMG"
hdiutil create -volname "$APP_NAME" -srcfolder "$STAGE" -ov -format UDZO "$DMG" >/dev/null
rm -rf "$STAGE"

if [ -n "${SIGN_IDENTITY:-}" ]; then
  codesign --force --timestamp -s "$SIGN_IDENTITY" "$DMG"
  if [ -n "${NOTARY_PROFILE:-}" ]; then
    echo "==> Notarising (this can take a few minutes)"
    xcrun notarytool submit "$DMG" --keychain-profile "$NOTARY_PROFILE" --wait
    xcrun stapler staple "$DMG"
  fi
fi

echo "==> Done: $DMG"
