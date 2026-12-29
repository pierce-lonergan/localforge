#!/bin/sh
# Makes the icons of the desktop app from two drawings in crates/desktop/icons:
# icon.svg, and icon-small.svg for 16 to 32 px, which is simpler and a little brighter.
# Needs Node.js. The official Tauri tool comes ready to run from npm, nothing is compiled.
# Run it from the root of the repository: sh scripts/icons.sh
set -eu
icons=crates/desktop/icons
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
npx --yes @tauri-apps/cli@2.12.6 icon "$icons/icon.svg" --output "$out/large"
npx --yes @tauri-apps/cli@2.12.6 icon "$icons/icon-small.svg" --output "$out/small"
# The tool also makes icons for phones and app stores.
cp "$out/large/128x128.png" "$out/large/128x128@2x.png" "$out/small/32x32.png" "$icons/"
node scripts/join-ico.mjs "$out/large/icon.ico" "$out/small/icon.ico" "$icons/icon.ico"
