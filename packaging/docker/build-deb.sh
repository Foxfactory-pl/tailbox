#!/usr/bin/env bash
# Builds the .deb inside an ubuntu:24.04 container, so it links against the 24.04 libraries
# (glibc 2.39, GTK 4.14, libadwaita 1.5) and therefore also installs on 26.04.
# Run in a local terminal from anywhere; needs docker and a host rustup toolchain (it is mounted
# read-only into the container) and cargo-deb in ~/.cargo (installed in the container if absent).
# Output: target/debian-ubuntu24.04/*.deb
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
image="${BASE_IMAGE:-ubuntu:24.04}"
out="${OUT_DIR:-target/debian-ubuntu24.04}"
docker run --rm \
  -v "$root":/src \
  -v "$HOME/.rustup":/root/.rustup:ro \
  -v "$HOME/.cargo/registry":/root/.cargo/registry \
  -e HOST_UID="$(id -u)" -e HOST_GID="$(id -g)" \
  -w /src -e CARGO_TARGET_DIR=/src/target/ubuntu24.04 \
  -e RUSTUP_HOME=/root/.rustup -e CARGO_HOME=/root/.cargo \
  "$image" bash -euxc '
    export DEBIAN_FRONTEND=noninteractive
    apt-get update
    apt-get install -y --no-install-recommends build-essential pkg-config ca-certificates curl \
      libgtk-4-dev libadwaita-1-dev libwebkitgtk-6.0-dev blueprint-compiler dpkg-dev
    tc=$(ls /root/.rustup/toolchains | head -n1)
    export PATH=/root/.rustup/toolchains/$tc/bin:/root/.cargo-bin:$PATH
    cargo install cargo-deb --locked --root /root/.cargo-install
    export PATH=/root/.cargo-install/bin:$PATH
    cargo build --release --locked -p tailbox
    cargo deb -p tailbox --no-build -o /src/'"$out"'/
    chown -R "$HOST_UID:$HOST_GID" /src/'"$out"' /src/target/ubuntu24.04
  '
ls -l "$root/$out"
