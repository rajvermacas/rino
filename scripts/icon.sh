#!/bin/sh
# Makes assets/Rino.icns from scripts/icon.swift.
set -eu
cd "$(dirname "$0")/.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
swiftc -o "$work/draw" scripts/icon.swift
mkdir "$work/Rino.iconset"
for size in 16 32 128 256 512; do
    "$work/draw" "$size" "$work/Rino.iconset/icon_${size}x${size}.png"
    "$work/draw" $((size * 2)) "$work/Rino.iconset/icon_${size}x${size}@2x.png"
done
iconutil -c icns -o assets/Rino.icns "$work/Rino.iconset"
