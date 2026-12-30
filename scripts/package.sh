#!/bin/sh
# Builds dist/Rino.pkg, which installs Rino.app into /Applications.
set -eu
cd "$(dirname "$0")/.."
scripts/bundle.sh
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
mkdir "$root/files"
ditto dist/Rino.app "$root/files/Rino.app"
pkgbuild --analyze --root "$root/files" "$root/parts.plist" >/dev/null
# Otherwise the installer updates any copy it finds, such as dist/Rino.app.
plutil -replace 0.BundleIsRelocatable -bool NO "$root/parts.plist"
pkgbuild --root "$root/files" --component-plist "$root/parts.plist" \
    --install-location /Applications --identifier local.rino.pkg \
    --version "$(plutil -extract CFBundleShortVersionString raw scripts/Info.plist)" \
    dist/Rino.pkg >/dev/null
echo "built dist/Rino.pkg"
