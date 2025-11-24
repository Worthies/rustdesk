#!/usr/bin/env bash
set -euo pipefail

# desktop-ws.sh
# Install system dependencies and build the desktop-ws binary for Linux
# for Ubuntu 24.04 (tested in dev container). Run with sudo or a user
# with `sudo` privileges.

# Usage:
#   chmod +x desktop-ws.sh
#   ./desktop-ws.sh

# This script:
#  - installs packages required to compile native libs (GStreamer, libyuv, codec libs, X/GTK dev, etc.)
#  - ensures rust/cargo is present (via rustup) and `x86_64-unknown-linux-gnu` target
#  - ensures some pkg-config stubs (libyuv.pc) exist so pkg-config can find system libs
#  - builds the `desktop-ws` binary with `--features linux-pkg-config` for Ubuntu

# Why: The RustDesk repository uses native libraries that cargo build scripts find via pkg-config.
# Ubuntu sometimes lacks .pc files for certain libs (libyuv) — script will add a minimal .pc stub.

set -o pipefail
export DEBIAN_FRONTEND=noninteractive

# Make sure script is run from repo root
REPO_ROOT="$(dirname "$0")"
cd "$REPO_ROOT"

echo "Checking OS..."
if [ -f /etc/os-release ]; then
  . /etc/os-release
  if [ "${ID:-}" != "ubuntu" ]; then
    echo "Warning: Not running on Ubuntu; this script is tuned for Ubuntu 24.04. Proceeding anyway."
  else
    echo "OS: ${NAME} ${VERSION_ID}"
  fi
else
  echo "Could not detect OS. Proceeding..."
fi

# Basic build-tools and dev tools
echo "Updating apt and installing build tools (may take a few minutes)..."
sudo apt-get update -y
sudo apt-get install -y --no-install-recommends \
  build-essential \
  pkg-config \
  cmake \
  git \
  curl \
  ca-certificates \
  clang \
  libclang-dev \
  libssl-dev \
  libtool \
  automake \
  autoconf \
  python3 \
  python3-pip \
  ninja-build \
  curl \
  unzip \
  libdbus-1-dev \
  libglib2.0-dev \
  libx11-dev \
  libxtst-dev \
  libxi-dev \
  libxrandr-dev \
  libxinerama-dev \
  libxkbcommon-dev \
  libxcb-randr0-dev \
  libxcb-xfixes-dev \
  libx11-dev \
  libxdo-dev \
  libpulse-dev \
  libasound2-dev \
  libgtk-3-dev \
  libgdk-pixbuf2.0-dev \
  libpango1.0-dev \
  libcairo2-dev \
  libgstreamer1.0-dev \
  libgstreamer-plugins-base1.0-dev \
  libgstreamer-plugins-good1.0-dev \
  libpam0g-dev \
  libyuv-dev \
  libvpx-dev \
  libaom-dev \
  libopus-dev \
  nasm \
  yasm \
  pkgconf

# Additional libs: a few optional packages used in rustdesk
sudo apt-get install -y --no-install-recommends \
  libdbus-1-3 \
  libopus0 \
  libvpx6 || true

# Make sure pkg-config can find system .pc files
export PKG_CONFIG_PATH="/usr/lib/x86_64-linux-gnu/pkgconfig:${PKG_CONFIG_PATH:-}"

# If libyuv pc is missing on Ubuntu, install a simple .pc file pointing to system lib
if ! pkg-config --exists libyuv; then
  echo "libyuv pkg-config entry not found. Creating /usr/lib/x86_64-linux-gnu/pkgconfig/libyuv.pc..."
  sudo tee /usr/lib/x86_64-linux-gnu/pkgconfig/libyuv.pc > /dev/null <<'EOF'
prefix=/usr
exec_prefix=${prefix}
libdir=${exec_prefix}/lib/x86_64-linux-gnu
includedir=${prefix}/include

Name: libyuv
Description: libyuv system stub for Ubuntu
Version: 1.0
Libs: -L${libdir} -lyuv
Cflags: -I${includedir}
EOF
  # Ensure pkg-config picks it up
  export PKG_CONFIG_PATH="/usr/lib/x86_64-linux-gnu/pkgconfig:$PKG_CONFIG_PATH"
fi

# Check PKG_CONFIG existence for a few critical libraries
for lib in aom opus vpx yuv; do
  if pkg-config --exists $lib; then
    echo "pkg-config found $lib"
  else
    echo "pkg-config: $lib not found. Build scripts may still pass if libraries are installed but .pc missing. If build fails, install lib${lib}-dev package or provide a .pc entry."
  fi
done

# Ensure rust is installed via rustup
if ! command -v cargo >/dev/null; then
  echo "Rust not found. Installing via rustup (stable)..."
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
  export PATH="$HOME/.cargo/bin:$PATH"
else
  echo "Found Rust: $(rustc --version)"
fi

# Optional: ensure target is added
rustup target add x86_64-unknown-linux-gnu || true

# Limit parallel builds if low memory - recommended to set externally if needed
# export CARGO_BUILD_JOBS=2

# Some build scripts check PKG_CONFIG_ALLOW_SYSTEM_LIBS/FLAGS, set them to allow system libs
export PKG_CONFIG_ALLOW_SYSTEM_LIBS=1
export PKG_CONFIG_ALLOW_SYSTEM_CFLAGS=1

# Ensure Cargo uses linux pkg-config feature (used by scrap to prefer system libs instead of vcpkg)
FEATURES="linux-pkg-config"

# Build `desktop-ws` binary only
# If you prefer release build: add --release
BUILD_TARGET="x86_64-unknown-linux-gnu"

# run cargo build for the specified binary
echo "Starting cargo build for binary 'desktop-ws' (target: $BUILD_TARGET) ..."

# If you want to minimize compiled artifacts (and speed up) you can build only the desktop-ws package:
# cargo build --manifest-path ./Cargo.toml --bin desktop-ws --features $FEATURES --target $BUILD_TARGET --release

# For reproducibility in CI, provide options
mkdir -p target

# Do the build and capture the return status
set -x
cargo build --bin desktop-ws --target "$BUILD_TARGET" --features "$FEATURES" --release || {
  echo "Build failed. Check the output above for errors."
  set +x
  exit 1
}
set +x

BINARY_PATH="./target/$BUILD_TARGET/release/desktop-ws"
if [ -f "$BINARY_PATH" ]; then
  echo "Successfully built desktop-ws: $BINARY_PATH"
  echo "You can run it with:"
  echo "  $BINARY_PATH --help"
else
  echo "Build succeeded (no error code), but binary not found at $BINARY_PATH. Inspect 'cargo build' output above."
fi

# NOTE: This script installs lots of system libraries that the full rustdesk workspace uses.
# If you only want to build minimal PoC or a trimmed workspace, use a smaller `Cargo.toml` or the minimal `desktop_ws/` project.

exit 0
