#!/bin/sh
# Builds dist/Rino.app. Set RINO_SIGN_IDENTITY to a code signing certificate
# so macOS keeps the app's permissions across rebuilds.
set -eu
cd "$(dirname "$0")/.."
PATH="$HOME/.cargo/bin:$PATH"
cargo build --release
app=dist/Rino.app
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp assets/Rino.icns "$app/Contents/Resources/Rino.icns"
cp scripts/Info.plist "$app/Contents/Info.plist"
cp target/release/rino "$app/Contents/MacOS/rino"
codesign --force --sign "${RINO_SIGN_IDENTITY:--}" "$app"
echo "built $app"
