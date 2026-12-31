#!/bin/sh
# Builds Rino and replaces the installed one, without a password. Then restarts it.
# Needs /Applications/Rino.app to belong to you; the package gives it to root.
set -eu
cd "$(dirname "$0")/.."
app=/Applications/Rino.app
if [ ! -O "$app" ] || [ ! -O "$app/Contents/MacOS/rino" ]; then
    echo "$app isn't yours. Run once: sudo chown -R \"\$USER\" $app" >&2
    exit 1
fi
scripts/bundle.sh
new=$(mktemp -d /Applications/.rino-update.XXXXXX)
trap 'rm -rf "$new"' EXIT
ditto dist/Rino.app "$new/Rino.app"
codesign --verify --strict "$new/Rino.app"
# A second Rino would show up in Spotlight next to the installed one.
rm -r dist/Rino.app

is_running() { pgrep -f "^$app/Contents/MacOS/rino" >/dev/null; }
pkill -TERM -f "^$app/Contents/MacOS/rino" || true
tries=0
while is_running; do
    tries=$((tries + 1))
    [ "$tries" -lt 50 ] || { echo "Rino didn't quit, nothing was replaced" >&2; exit 1; }
    sleep 0.2
done
mv "$app" "$new/old.app"
if ! mv "$new/Rino.app" "$app"; then
    mv "$new/old.app" "$app"
    exit 1
fi
# macOS refuses to open it for a moment after the old one quit.
sleep 2
for _ in 1 2 3; do
    open "$app" || true
    sleep 2
    if is_running; then
        echo "running Rino $(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist")"
        exit 0
    fi
done
echo "Rino is installed but didn't start" >&2
exit 1
