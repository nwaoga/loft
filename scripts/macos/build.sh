#!/usr/bin/env bash
# Build Loft and its disk image on a Mac (Apple Silicon).
# Usage:  scripts/macos/build.sh
# Installs npm packages and fetches the llama.cpp engine when they are missing.
set -euo pipefail

cd "$(dirname "$0")/../.."

if [ "$(uname -s)" != "Darwin" ]; then
  echo "scripts/macos/build.sh builds Loft on macOS. This is $(uname -s)." >&2
  exit 1
fi
if [ "$(uname -m)" != "arm64" ]; then
  echo "Loft on macOS is built for Apple Silicon (arm64). This Mac is $(uname -m)." >&2
  exit 1
fi

missing=0
for tool in node npm cargo rustc; do
  command -v "$tool" >/dev/null 2>&1 || { echo "missing: $tool" >&2; missing=1; }
done
if [ "$missing" = 1 ]; then
  echo "Install Node.js 18+ and Rust 1.85+ (see docs/building.md), then run this again." >&2
  exit 1
fi
if ! xcode-select -p >/dev/null 2>&1; then
  echo "The Xcode command-line tools are missing: run  xcode-select --install" >&2
  exit 1
fi

# npm packages: install when the Tauri CLI is not there yet.
if [ ! -x node_modules/.bin/tauri ]; then
  npm install
fi

# The Metal engine that gets bundled.
if [ ! -x src-tauri/binaries/mac-arm64-metal/llama-server ]; then
  npm run fetch-llama
fi

npm run tauri build

app=src-tauri/target/release/bundle/macos/Loft.app
dmg=$(ls -t src-tauri/target/release/bundle/dmg/*.dmg 2>/dev/null | head -n 1)
if [ ! -d "$app" ] || [ -z "$dmg" ]; then
  echo "The build finished but Loft.app or the .dmg was not found under src-tauri/target/release/bundle/." >&2
  exit 1
fi
echo
echo "App:        $PWD/$app"
echo "Disk image: $PWD/$dmg"
echo "Unsigned (ad-hoc signed): see docs/first-open.md before opening it."
