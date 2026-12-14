#!/usr/bin/env bash
# Regenerates packaging/flatpak/cargo-sources.json (the offline crate sources) from Cargo.lock.
# Run in a local terminal from anywhere; needs python3 with aiohttp, tomlkit and PyYAML
# (`sudo apt install python3-aiohttp python3-tomlkit python3-yaml`) and network access.
# The generator is pinned to a commit and verified by checksum; to update it, change both
# values below together after reviewing the upstream diff.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
generator_commit=9d86d336a39b9af38b86f114b6ce5820fe260f91
generator_sha256=0a2db6be87d75910facef28ab46d4d6460802e8419ab850d0caa6a364d26b380
tool="${FLATPAK_CARGO_GENERATOR:-}"
if [ -z "$tool" ]; then
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' EXIT
  tool="$tmp/flatpak-cargo-generator.py"
  curl -fsSL -o "$tool" \
    "https://raw.githubusercontent.com/flatpak/flatpak-builder-tools/$generator_commit/cargo/flatpak-cargo-generator.py"
  echo "$generator_sha256  $tool" | sha256sum -c --quiet -
fi
python3 "$tool" "$root/Cargo.lock" -o "$here/cargo-sources.json"
echo "wrote $here/cargo-sources.json"
