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
version=$(plutil -extract CFBundleShortVersionString raw dist/Rino.app/Contents/Info.plist)
pkgbuild --root "$root/files" --component-plist "$root/parts.plist" \
    --install-location /Applications --identifier local.rino.pkg \
    --version "$version" "$root/app.pkg" >/dev/null

# The installer window, with the logo in its corner.
mkdir "$root/resources"
sips -s format png -Z 150 assets/Rino.icns --out "$root/resources/logo.png" >/dev/null
cat >"$root/distribution.xml" <<EOF
<?xml version="1.0" encoding="utf-8"?>
<installer-gui-script minSpecVersion="2">
<title>Rino</title>
<background file="logo.png" alignment="bottomleft" scaling="none"/>
<background-darkAqua file="logo.png" alignment="bottomleft" scaling="none"/>
<options customize="never" require-scripts="false" hostArchitectures="arm64"/>
<choices-outline><line choice="app"/></choices-outline>
<choice id="app"><pkg-ref id="local.rino.pkg"/></choice>
<pkg-ref id="local.rino.pkg" version="$version">app.pkg</pkg-ref>
</installer-gui-script>
EOF
productbuild --distribution "$root/distribution.xml" --resources "$root/resources" \
    --package-path "$root" dist/Rino.pkg >/dev/null

# The file's own icon. It stays on this Mac: a download doesn't carry it.
osascript -l JavaScript - "$PWD/assets/Rino.icns" "$PWD/dist/Rino.pkg" >/dev/null <<'EOF'
ObjC.import("AppKit");
function run([icon, file]) {
    const image = $.NSImage.alloc.initWithContentsOfFile(icon);
    if (!$.NSWorkspace.sharedWorkspace.setIconForFileOptions(image, file, 0))
        throw new Error("could not set the icon of " + file);
}
EOF
# A second Rino would show up in Spotlight next to the installed one.
rm -r dist/Rino.app
echo "built dist/Rino.pkg"
