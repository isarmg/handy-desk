#!/usr/bin/env bash
set -euo pipefail

apt-get install -y build-essential autoconf automake libtool clang-21 libclang-21-dev llvm-21-dev cmake nasm ninja-build pkg-config python3 python3-venv unzip zip tar file patchelf gdb \
    libayatana-appindicator3-dev libasound2-dev libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev libgtk-3-dev libpulse-dev libva-dev libxfixes-dev libssl-dev libdbus-1-dev libwayland-dev libxkbcommon-dev libfontconfig1-dev libfreetype-dev libvulkan1 mesa-vulkan-drivers libunwind-dev libvdpau-dev libxtst-dev libxi-dev libxrandr-dev \
    python3-jinja2 glslang-tools libopus-dev libdrm-dev libgbm-dev libcap-dev libevdev-dev \
    libvulkan-dev libnuma-dev libglib2.0-dev libpipewire-0.3-dev libx11-dev libx11-xcb-dev libxcb-shm0-dev \
    libxcb-xfixes0-dev libudev-dev nlohmann-json3-dev

python3 -m venv /opt/build-tools
/opt/build-tools/bin/pip install cmake==4.4.4
echo /opt/build-tools/bin >> "$GITHUB_PATH"
echo /usr/lib/llvm-21/bin >> "$GITHUB_PATH"
echo CC=clang-21 >> "$GITHUB_ENV"
echo CXX=clang++-21 >> "$GITHUB_ENV"
