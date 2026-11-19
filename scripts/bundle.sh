#!/usr/bin/env bash
# Builds the release binary and assembles "target/bundle/Pursion Writes.app".
#
#   scripts/bundle.sh
#
# The bundle is ad-hoc signed (no Developer ID), so it runs on this Mac but
# is not notarised for distribution.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CRATE="$ROOT/crates/pursion-writes"
APP_NAME="Pursion Writes"
BIN_NAME="pursion-writes"
BUNDLE_DIR="$ROOT/target/bundle"
APP="$BUNDLE_DIR/$APP_NAME.app"

if ! command -v cargo >/dev/null 2>&1 && [ -f "$HOME/.cargo/env" ]; then
  # rustup installs cargo here but does not add it to PATH for every shell.
  # shellcheck disable=SC1091
  source "$HOME/.cargo/env"
fi

# Version comes from [workspace.package] in the root Cargo.toml.
VERSION="$(awk -F'"' '/^\[/ { sec = $0 } sec == "[workspace.package]" && /^version[[:space:]]*=/ { print $2; exit }' "$ROOT/Cargo.toml")"
if [ -z "$VERSION" ]; then
  echo "bundle: could not read [workspace.package] version from Cargo.toml" >&2
  exit 1
fi

echo "==> Building release binary ($BIN_NAME $VERSION)"
(cd "$ROOT" && cargo build --release -p pursion-writes)

BIN="$ROOT/target/release/$BIN_NAME"
if [ ! -x "$BIN" ]; then
  echo "bundle: release binary not found at $BIN" >&2
  exit 1
fi

echo "==> Assembling $APP"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"

cp "$BIN" "$APP/Contents/MacOS/$BIN_NAME"
chmod 755 "$APP/Contents/MacOS/$BIN_NAME"

sed -e "s|__EXECUTABLE__|$BIN_NAME|g" \
    -e "s|__VERSION__|$VERSION|g" \
    "$CRATE/Info.plist" > "$APP/Contents/Info.plist"

printf 'APPL????' > "$APP/Contents/PkgInfo"

# Everything under resources/ (fonts, licences) goes into Contents/Resources/.
cp -R "$CRATE/resources/." "$APP/Contents/Resources/"

echo "==> Ad-hoc signing"
codesign --force --deep -s - "$APP"
codesign -v "$APP"

echo "==> Built $APP"
