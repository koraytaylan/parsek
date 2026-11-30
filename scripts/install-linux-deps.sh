#!/usr/bin/env bash
# Install the native packages Parsek needs to build on Debian/Ubuntu.
#
#   scripts/install-linux-deps.sh            # build dependencies
#   scripts/install-linux-deps.sh --validators   # + desktop-file-validate and appstreamcli
#
# The list is the one from the GPUI installation guide
# (https://gpui-kit.com/docs/installation, verified there on Ubuntu 24.04) plus
# the tools llama.cpp's build needs (cmake, libclang for bindgen). Other
# distributions need the equivalent development packages.
set -euo pipefail

packages=(
  # GPUI (gpui-kit installation guide)
  gcc g++ clang
  libfontconfig-dev libwayland-dev libwebkit2gtk-4.1-dev
  libxkbcommon-x11-dev libx11-xcb-dev
  libssl-dev libzstd-dev
  libasound2-dev
  vulkan-validationlayers libvulkan1
  # llama.cpp (llama-cpp-sys-2 compiles it from source and runs bindgen)
  libclang-dev pkg-config
)
# cmake is preinstalled on GitHub runners and newer than the distro package, so
# only add it when it is missing.
if ! command -v cmake >/dev/null 2>&1; then
  packages+=(cmake)
fi

case "${1:-}" in
  '') ;;
  --validators) packages+=(desktop-file-utils appstream) ;;
  *)
    echo "usage: $0 [--validators]" >&2
    exit 2
    ;;
esac

sudo=()
if [ "$(id -u)" -ne 0 ]; then
  sudo=(sudo)
fi

export DEBIAN_FRONTEND=noninteractive
"${sudo[@]+"${sudo[@]}"}" apt-get update -qq
"${sudo[@]+"${sudo[@]}"}" apt-get install -y --no-install-recommends "${packages[@]}"
