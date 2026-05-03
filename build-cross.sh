#!/usr/bin/env bash
# Cross-compile the silent-spawn launcher binary from Linux/macOS for Windows x64.
#
# Prerequisites:
#   - rustup installed (https://rustup.rs/)
#   - mingw-w64 installed (provides the x86_64-w64-mingw32-gcc linker for the
#     x86_64-pc-windows-gnu Rust target).
#
#     macOS:    brew install mingw-w64
#     Debian:   sudo apt install mingw-w64
#     Arch:     sudo pacman -S mingw-w64-gcc
#
# Output: bin/win32-x64/silent-spawn.exe

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$SCRIPT_DIR"

echo "[silent-spawn build] repo root: $REPO_ROOT"

# Verify mingw-w64 linker is on PATH.
if ! command -v x86_64-w64-mingw32-gcc >/dev/null 2>&1; then
    cat <<'EOF' >&2
[silent-spawn build] ERROR: x86_64-w64-mingw32-gcc not found on PATH.

The Rust x86_64-pc-windows-gnu target needs the mingw-w64 cross-linker.
Install it first:

  macOS:    brew install mingw-w64
  Debian:   sudo apt install mingw-w64
  Arch:     sudo pacman -S mingw-w64-gcc

Then re-run this script.
EOF
    exit 1
fi

echo "[silent-spawn build] ensuring x86_64-pc-windows-gnu target is installed..."
rustup target add x86_64-pc-windows-gnu

echo "[silent-spawn build] running cargo build --release ..."
cargo build --release --target x86_64-pc-windows-gnu --manifest-path "$REPO_ROOT/Cargo.toml"

BUILT_EXE="$REPO_ROOT/target/x86_64-pc-windows-gnu/release/silent-spawn.exe"
if [ ! -f "$BUILT_EXE" ]; then
    echo "[silent-spawn build] ERROR: build succeeded but expected output not found: $BUILT_EXE" >&2
    exit 1
fi

DEST_DIR="$REPO_ROOT/bin/win32-x64"
mkdir -p "$DEST_DIR"
DEST_EXE="$DEST_DIR/silent-spawn.exe"
cp -f "$BUILT_EXE" "$DEST_EXE"

SIZE=$(wc -c < "$DEST_EXE")
SIZE_KB=$(( SIZE / 1024 ))
echo ""
echo "[silent-spawn build] OK. Wrote $DEST_EXE (${SIZE_KB} KB)"
echo "[silent-spawn build] Verify subsystem on a Windows machine:"
echo "    dumpbin /headers $DEST_EXE | findstr SUBSYSTEM    (expect: WINDOWS)"
