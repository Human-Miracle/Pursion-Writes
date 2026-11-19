#!/usr/bin/env bash
# Regenerates the app icon: renders the 1024 px master with make-icon.swift,
# makes the iconset sizes with sips and packs them with iconutil.
#
#   scripts/make-icon.sh
#
# Output: crates/pursion-writes/resources/AppIcon.icns (copied into the
# bundle by scripts/bundle.sh). Uses only macOS tools.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="$ROOT/crates/pursion-writes/resources/AppIcon.icns"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/pursion-icon.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

MASTER="$WORK/AppIcon-1024.png"
SET="$WORK/AppIcon.iconset"
mkdir -p "$SET"

echo "==> Rendering 1024 px master"
swift "$ROOT/scripts/make-icon.swift" "$MASTER"

echo "==> Building iconset"
# name -> pixel size: icon_16x16.png is 16 px, icon_16x16@2x.png is 32 px, ...
for px in 16 32 64 128 256 512 1024; do
  sips -z "$px" "$px" "$MASTER" --out "$WORK/px-$px.png" >/dev/null
done
cp "$WORK/px-16.png"   "$SET/icon_16x16.png"
cp "$WORK/px-32.png"   "$SET/icon_16x16@2x.png"
cp "$WORK/px-32.png"   "$SET/icon_32x32.png"
cp "$WORK/px-64.png"   "$SET/icon_32x32@2x.png"
cp "$WORK/px-128.png"  "$SET/icon_128x128.png"
cp "$WORK/px-256.png"  "$SET/icon_128x128@2x.png"
cp "$WORK/px-256.png"  "$SET/icon_256x256.png"
cp "$WORK/px-512.png"  "$SET/icon_256x256@2x.png"
cp "$WORK/px-512.png"  "$SET/icon_512x512.png"
cp "$WORK/px-1024.png" "$SET/icon_512x512@2x.png"

echo "==> Packing $OUT"
mkdir -p "$(dirname "$OUT")"
iconutil -c icns "$SET" -o "$OUT"
echo "==> Wrote $OUT"
