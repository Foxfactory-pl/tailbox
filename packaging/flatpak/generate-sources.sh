#!/usr/bin/env bash
# Regenerates packaging/flatpak/cargo-sources.json (the offline crate sources) from Cargo.lock.
# Run in a local terminal from anywhere; needs python3 with aiohttp, tomlkit and PyYAML
# (`sudo apt install python3-aiohttp python3-tomlkit python3-yaml`) and network access.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
tool="${FLATPAK_CARGO_GENERATOR:-}"
if [ -z "$tool" ]; then
  tool="$(mktemp -d)/flatpak-cargo-generator.py"
  curl -fsSL -o "$tool" \
    https://raw.githubusercontent.com/flatpak/flatpak-builder-tools/master/cargo/flatpak-cargo-generator.py
fi
python3 "$tool" "$root/Cargo.lock" -o "$here/cargo-sources.json"
echo "wrote $here/cargo-sources.json"
