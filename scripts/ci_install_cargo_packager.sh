#!/usr/bin/env bash
# Install cargo-packager 0.11.8 unless a cached binary is already on PATH.
set -euo pipefail
if command -v cargo-packager >/dev/null 2>&1; then
  echo "cargo-packager already on PATH"
  cargo-packager --version
  exit 0
fi
cargo install cargo-packager --locked --version 0.11.8
