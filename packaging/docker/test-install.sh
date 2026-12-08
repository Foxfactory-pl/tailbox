#!/usr/bin/env bash
# Install-tests a .deb in a clean Ubuntu container: apt resolves the dependencies, the binary
# must start (`--version`), resolve every shared library, and open its window headlessly (Xvfb,
# demo accounts, `--bench-startup` quits by itself after the first populated list).
#   packaging/docker/test-install.sh ubuntu:24.04 target/debian-ubuntu24.04/tailbox_0.1.0-1_amd64.deb
# Run in a local terminal; needs docker.
set -euo pipefail
image="${1:?usage: test-install.sh IMAGE DEB}"
deb="$(cd "$(dirname "${2:?usage: test-install.sh IMAGE DEB}")" && pwd)/$(basename "$2")"
docker run --rm -v "$deb":/tmp/tailbox.deb:ro "$image" bash -euxc '
  export DEBIAN_FRONTEND=noninteractive
  . /etc/os-release; echo "== $PRETTY_NAME =="
  apt-get update
  apt-get install -y --no-install-recommends /tmp/tailbox.deb xvfb xauth dbus-x11 \
    adwaita-icon-theme fonts-cantarell gnome-keyring
  tailbox --version
  if ldd /usr/bin/tailbox | grep "not found"; then echo "MISSING LIBRARIES"; exit 1; fi
  tailbox --help | head -n 3
  test -f /usr/share/applications/pl.foxfactory.Tailbox.desktop
  test -f /usr/share/metainfo/pl.foxfactory.Tailbox.metainfo.xml
  for s in 16 24 32 48 64 128 256 512; do test -f /usr/share/icons/hicolor/${s}x${s}/apps/pl.foxfactory.Tailbox.png; done
  GSK_RENDERER=cairo timeout 60 xvfb-run -a dbus-run-session -- tailbox --demo --bench-startup
  echo "== install test passed =="
'
