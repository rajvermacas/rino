#!/bin/sh
# Builds dist/Rino.app, signed with the certificate in RINO_SIGN_IDENTITY or one
# called "Rino Local Signing", so macOS keeps its permissions across rebuilds.
set -eu
cd "$(dirname "$0")/.."
PATH="$HOME/.cargo/bin:$PATH"
scripts/cohere.sh
cargo build --release
app=dist/Rino.app
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$app/Contents/Frameworks"
cp assets/Rino.icns "$app/Contents/Resources/Rino.icns"
rm -rf "$app/Contents/Resources/cohere"
cp -Rc models/cohere "$app/Contents/Resources/cohere"
cp scripts/Info.plist "$app/Contents/Info.plist"
# Goes up with every commit, so each build that is installed has its own.
commits=$(git rev-list --count HEAD)
plutil -replace CFBundleShortVersionString -string "0.1.$commits" "$app/Contents/Info.plist"
plutil -replace CFBundleVersion -string "$commits" "$app/Contents/Info.plist"
cp target/release/rino "$app/Contents/MacOS/rino"
# A link to the file itself, which Cargo keeps elsewhere.
cp -L target/release/libwebgpu_dawn.dylib "$app/Contents/Frameworks/"
identity=${RINO_SIGN_IDENTITY:-}
if [ -z "$identity" ]; then
    # Not "-v": that hides certificates made on this Mac, which work as well.
    identity=-
    if security find-identity -p codesigning | grep -q '"Rino Local Signing"'; then
        identity="Rino Local Signing"
    fi
fi
codesign --force --sign "$identity" "$app/Contents/Frameworks/libwebgpu_dawn.dylib"
codesign --force --sign "$identity" "$app"
echo "built $app"
