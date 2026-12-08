#!/bin/bash
# Renders the hicolor PNG app icons from data/icons/tailbox-icon-source.png.
# Run from the repository root after replacing the source artwork: data/icons/render-app-icon.sh
# Needs ImageMagick 7 (`magick`).
set -euo pipefail
src=data/icons/tailbox-icon-source.png
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
# Trim the transparent margin, then centre the artwork on a square canvas with a small margin.
magick "$src" -trim +repage "$tmp/trim.png"
side=$(magick "$tmp/trim.png" -format '%[fx:max(w,h)]' info:)
canvas=$(( side * 100 / 92 ))
magick "$tmp/trim.png" -background none -gravity center -extent "${canvas}x${canvas}" "$tmp/square.png"
for s in 16 24 32 48 64 128 256 512; do
  out="data/icons/hicolor/${s}x${s}/apps/pl.foxfactory.Tailbox.png"
  mkdir -p "$(dirname "$out")"
  sharpen=""; [ "$s" -le 48 ] && sharpen="-unsharp 0x0.6+0.6+0.02"
  magick "$tmp/square.png" -filter Lanczos -resize "${s}x${s}" $sharpen -strip "$out"
done
echo "rendered $(ls data/icons/hicolor/*x*/apps/pl.foxfactory.Tailbox.png | wc -l) sizes"
