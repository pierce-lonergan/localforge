#!/bin/sh
# Makes the icons of the desktop app from crates/desktop/icons/icon.svg.
# Needs Node.js. The official Tauri tool comes ready to run from npm, nothing is compiled.
# Run it from the root of the repository: sh scripts/icons.sh
set -eu
icons=crates/desktop/icons
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
npx --yes @tauri-apps/cli@2.12.6 icon "$icons/icon.svg" --output "$out"
# The tool also makes icons for phones and app stores.
cp "$out/32x32.png" "$out/128x128.png" "$out/128x128@2x.png" "$out/icon.ico" "$icons/"
