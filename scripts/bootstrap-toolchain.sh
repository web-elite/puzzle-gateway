#!/usr/bin/env bash
# Bootstraps a user-local Rust toolchain (rustup, x86_64-pc-windows-gnu host)
# plus a portable MinGW-w64 linker so the project can be compiled on a Windows
# machine that has no MSVC C++ build tools installed.
#
# This script installs nothing system-wide and needs no administrator rights.
# Remove later with: rustup self uninstall  (and delete the temp mingw dir).
set -uo pipefail

LOG_DIR="${TMPDIR:-/tmp}/pg-toolchain"
mkdir -p "$LOG_DIR"
cd "$LOG_DIR" || exit 1

step() { echo "[$(date +%H:%M:%S)] $*"; }

step "workspace: $LOG_DIR"

if [ ! -x "$LOG_DIR/mingw/mingw64/bin/gcc.exe" ]; then
  step "downloading rustup-init (gnu host)"
  curl -fsSL --retry 3 -o rustup-init.exe \
    https://static.rust-lang.org/rustup/dist/x86_64-pc-windows-gnu/rustup-init.exe || {
    echo "FAILED: rustup-init download"; exit 2; }

  step "resolving latest winlibs mingw release"
  curl -fsSL --retry 3 -o rel.json \
    https://api.github.com/repos/brechtsanders/winlibs_mingw/releases/latest || {
    echo "FAILED: winlibs release metadata"; exit 3; }
  ASSET=$(grep -o 'https://[^"]*x86_64-posix-seh[^"]*\.zip' rel.json | head -1)
  if [ -z "$ASSET" ]; then echo "FAILED: no mingw asset found"; exit 4; fi
  step "downloading $ASSET"
  curl -fsSL --retry 3 -o mingw.zip "$ASSET" || { echo "FAILED: mingw download"; exit 5; }

  step "extracting mingw"
  mkdir -p mingw
  if [ -x /c/Windows/System32/tar.exe ]; then
    /c/Windows/System32/tar.exe -xf mingw.zip -C mingw || { echo "FAILED: extract"; exit 6; }
  else
    powershell.exe -NoProfile -ExecutionPolicy Bypass -Command \
      "Expand-Archive -LiteralPath (Join-Path (Get-Location) 'mingw.zip') -DestinationPath (Join-Path (Get-Location) 'mingw') -Force" \
      || { echo "FAILED: extract"; exit 6; }
  fi
fi

if [ ! -x "$HOME/.cargo/bin/cargo.exe" ]; then
  step "installing rust stable (x86_64-pc-windows-gnu, minimal profile)"
  "$LOG_DIR/rustup-init.exe" -y --no-modify-path \
    --default-host x86_64-pc-windows-gnu \
    --default-toolchain stable \
    --profile minimal || { echo "FAILED: rustup init"; exit 7; }
fi

cat > "$LOG_DIR/env.sh" <<EOF
export MINGW_DIR="$LOG_DIR/mingw/mingw64"
export PATH="\$MINGW_DIR/bin:\$HOME/.cargo/bin:\$PATH"
EOF

export PATH="$LOG_DIR/mingw/mingw64/bin:$HOME/.cargo/bin:$PATH"
step "gcc:    $(gcc --version 2>&1 | head -1)"
step "rustc:  $(rustc --version 2>&1)"
step "cargo:  $(cargo --version 2>&1)"
step "DONE"
