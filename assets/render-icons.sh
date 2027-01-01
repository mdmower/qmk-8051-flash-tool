#!/usr/bin/env bash
# Generates icon.png and icon.ico from the SVGs in this directory. The app uses icon.png
# (keycap-51-bolt.svg at 256 px) as its window icon, and build.rs embeds icon.ico in the
# Windows executable. For icon.ico, 16, 20, and 24 px come from keycap-51.svg; 32, 40, 48, 64,
# and 256 px come from keycap-51-bolt.svg. The smaller sizes are stored as bitmaps, and the
# 256 px image as PNG to keep icon.ico small. Requires Inkscape and icotool (from icoutils).
#
# Usage: render-icons.sh
set -euo pipefail

cd "$(dirname "$0")"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

render() {
    inkscape --export-type=png --export-width="$2" --export-height="$2" \
        --export-filename="$tmp/$2.png" "$1"
}

for size in 16 20 24; do
    render keycap-51.svg "$size"
done
for size in 32 40 48 64 256; do
    render keycap-51-bolt.svg "$size"
done

cp "$tmp/256.png" icon.png
icotool --create --output=icon.ico "$tmp"/{16,20,24,32,40,48,64}.png --raw="$tmp/256.png"
