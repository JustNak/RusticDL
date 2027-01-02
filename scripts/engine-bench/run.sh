#!/usr/bin/env bash
# Build and run the end-to-end engine benchmark against any checkout.
#
#   scripts/engine-bench/run.sh build <checkout> [out-dir]   (default: new mktemp dir)
#   scripts/engine-bench/run.sh compare <before-bin> <after-bin> [scenario,...]
#   <out-dir>/target/release/engine-bench [scenario,...] [runs]
#
# `compare` interleaves before/after per scenario and prints a markdown table.
# Set BENCH_RAW=<file> to keep the per-run results.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

build() {
  local repo out
  repo="$(cd "$1" && pwd)"
  umask 077
  if [ -z "${2:-}" ]; then
    out="$(mktemp -d "${TMPDIR:-/tmp}/engine-bench.XXXXXX")"
  else
    out="$2"
    # Cargo trusts whatever config and lock file it finds here, so only a
    # new or empty private directory of this user is accepted.
    if [ ! -e "$out" ] && [ ! -L "$out" ]; then
      mkdir -m 700 "$out"
    fi
    if [ -L "$out" ] || [ ! -d "$out" ] || [ ! -O "$out" ] \
      || [ -n "$(find "$out" -prune \( -perm -010 -o -perm -001 -o -perm -020 -o -perm -002 -o -perm -040 -o -perm -004 \) -print)" ] \
      || [ -n "$(ls -A "$out")" ]; then
      echo "refusing $out: need a new or empty directory you own with mode 0700" >&2
      exit 1
    fi
  fi
  out="$(cd "$out" && pwd)"
  mkdir "$out/.cargo"
  cp "$repo/.cargo/config.toml" "$out/.cargo/"
  cp "$repo/Cargo.lock" "$out/Cargo.lock"
  cat >"$out/Cargo.toml" <<'T'
[package]
name = "engine_bench"
version = "0.4.0"
edition = "2021"
publish = false
[lib]
path = "lib.rs"
[[bin]]
name = "engine-bench"
path = "main.rs"
[dependencies]
async-trait = "0.1"
dirs = "6"
futures-util = "0.3"
open = "5"
percent-encoding = "2"
reqwest = { version = "0.12", default-features = false, features = ["stream", "rustls-tls", "http2", "http3", "json"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
sha2 = "0.10"
tokio = { version = "1", features = ["rt-multi-thread", "macros", "fs", "io-util", "io-std", "net", "sync", "time"] }
url = "2"
uuid = { version = "1", features = ["v4"] }
[target.'cfg(unix)'.dependencies]
libc = "0.2"
[profile.release]
debug = 0
codegen-units = 16
[workspace]
T
  echo 'fn main() { println!("cargo:rustc-env=RUSTICDL_VERSION=0.4.0"); }' >"$out/build.rs"
  cat >"$out/lib.rs" <<T
#![allow(warnings)]
#[path = "$repo/src/branding.rs"] pub mod branding;
#[path = "$repo/src/download/mod.rs"] pub mod download;
#[path = "$repo/src/extension_settings.rs"] pub mod extension_settings;
#[path = "$repo/src/persistence.rs"] pub mod persistence;
#[path = "$repo/src/settings/mod.rs"] pub mod settings;
#[path = "$repo/src/updater/mod.rs"] pub mod updater;
T
  echo "use engine_bench as engine; include!(\"$HERE/bench.rs\");" >"$out/main.rs"
  (cd "$out" && cargo build --release)
  echo "$out/target/release/engine-bench"
}

compare() {
  local before="$1" after="$2" list="${3:-}"
  local raw="${BENCH_RAW:-$(mktemp)}"
  : >"$raw"
  [ -n "$list" ] || list="$("$after" --list | paste -sd, -)"
  IFS=',' read -ra names <<<"$list"
  for name in "${names[@]}"; do
    "$before" "$name" | sed 's/^/before\t/' | tee -a "$raw" >&2
    "$after" "$name" | sed 's/^/after\t/' | tee -a "$raw" >&2
  done
  python3 "$HERE/report.py" "$raw"
}

cmd="${1:-}"
shift || true
case "$cmd" in
  build) build "$@" ;;
  compare) compare "$@" ;;
  *) sed -n '2,9p' "$0"; exit 2 ;;
esac
