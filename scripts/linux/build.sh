#!/usr/bin/env bash
# Build Loft's .deb and AppImage on Linux (x64).
# Usage:  scripts/linux/build.sh
# Installs npm packages and fetches the llama.cpp engines when they are missing.
# System packages are not installed for you: see the list in docs/building.md.
set -euo pipefail

cd "$(dirname "$0")/../.."

if [ "$(uname -s)" != "Linux" ]; then
  echo "scripts/linux/build.sh builds Loft on Linux. This is $(uname -s)." >&2
  exit 1
fi
if [ "$(uname -m)" != "x86_64" ]; then
  echo "Loft on Linux is built for x64 (x86_64). This machine is $(uname -m)." >&2
  exit 1
fi

missing=0
for tool in node npm cargo rustc cc pkg-config patchelf; do
  command -v "$tool" >/dev/null 2>&1 || { echo "missing: $tool" >&2; missing=1; }
done
for lib in webkit2gtk-4.1 ayatana-appindicator3-0.1 librsvg-2.0 openssl; do
  if ! command -v pkg-config >/dev/null 2>&1 || ! pkg-config --exists "$lib"; then
    echo "missing library: $lib" >&2
    missing=1
  fi
done
if [ "$missing" = 1 ]; then
  echo "Install Node.js 18+, Rust 1.85+ and the system packages listed in docs/building.md (Linux), then run this again." >&2
  exit 1
fi

# npm packages: install when the Tauri CLI is not there yet.
if [ ! -x node_modules/.bin/tauri ]; then
  npm install
fi

# The CPU and Vulkan engines that get bundled.
if [ ! -x src-tauri/binaries/linux-x64-cpu/llama-server ] || [ ! -x src-tauri/binaries/linux-x64-vulkan/llama-server ]; then
  npm run fetch-llama
fi

npm run tauri -- build --bundles deb,appimage

deb=$(ls -t src-tauri/target/release/bundle/deb/*.deb 2>/dev/null | head -n 1)
appimage=$(ls -t src-tauri/target/release/bundle/appimage/*.AppImage 2>/dev/null | head -n 1)
if [ -z "$deb" ] || [ -z "$appimage" ]; then
  echo "The build finished but the .deb or the AppImage was not found under src-tauri/target/release/bundle/." >&2
  exit 1
fi
echo
echo "Package:  $PWD/$deb"
echo "AppImage: $PWD/$appimage"
echo "The AppImage needs libfuse2 (libfuse2t64 on Ubuntu 24.04) to run."
