#!/usr/bin/env bash
# Build dist-release/RusticDL-macos-arm64.dmg (drag-to-install) from a staged
# RusticDL.app and append its line to SHA256SUMS.macos. macOS only.
# Called by package-macos.sh. dmgbuild and its two dependencies come from a
# hash-pinned requirements file, installed into a throwaway venv.
# RUSTICDL_VERIFY_DMG=1 runs verify-dmg.sh afterwards (default on in GitHub
# Actions; set RUSTICDL_VERIFY_DMG=0 to skip).
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="${RUSTICDL_ROOT:-$(cd "$script_dir/.." && pwd)}"
app="${1:?usage: package-macos-dmg.sh <path to RusticDL.app>}"
dist="$root/dist-release"
dmg_name="RusticDL-macos-arm64.dmg"
dmg="$dist/$dmg_name"
requirements="$root/scripts/dmg/requirements.txt"
settings="$root/scripts/dmg/settings.py"
background="$root/assets/dmg/background.png"

for f in "$requirements" "$settings" "$background" "$root/assets/dmg/background@2x.png" \
  "$app/Contents/Resources/AppIcon.icns"; do
  if [ ! -f "$f" ]; then
    echo "Missing $f" >&2
    exit 1
  fi
done
for tool in hdiutil diskutil tiffutil SetFile GetFileInfo; do
  command -v "$tool" >/dev/null 2>&1 || { echo "Missing tool: $tool" >&2; exit 1; }
done

python=""
for candidate in python3.13 python3.12 python3.11 python3; do
  if command -v "$candidate" >/dev/null 2>&1 &&
    "$candidate" -c 'import sys; sys.exit(sys.version_info < (3, 11))'; then
    python="$candidate"
    break
  fi
done
if [ -z "$python" ]; then
  echo "dmgbuild needs Python 3.11 or newer" >&2
  exit 1
fi

work="$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/rusticdl-dmg.XXXXXX")"
trap 'rm -rf "$work"' EXIT
venv="$work/venv"

echo "DMG_ENV macos=$(sw_vers -productVersion) python=$("$python" -c 'import platform; print(platform.python_version())')"
"$python" -m venv "$venv"
"$venv/bin/python" -m pip install --quiet --disable-pip-version-check --no-cache-dir \
  --require-hashes --only-binary=:all: -r "$requirements"
"$venv/bin/python" -m pip freeze --all | grep -iE '^(dmgbuild|ds[-_]store|mac[-_]alias)=='

rm -f "$dmg"
"$venv/bin/dmgbuild" -s "$settings" -D "app=$app" -D "background=$background" RusticDL "$dmg"

(
  cd "$dist"
  # Idempotent: drop any earlier line for the DMG before appending.
  if [ -f SHA256SUMS.macos ]; then
    awk -v n="$dmg_name" '$2 != n' SHA256SUMS.macos > SHA256SUMS.macos.tmp
    mv SHA256SUMS.macos.tmp SHA256SUMS.macos
  fi
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$dmg_name" >> SHA256SUMS.macos
  else
    shasum -a 256 "$dmg_name" >> SHA256SUMS.macos
  fi
)
echo "Wrote $dmg"

verify="${RUSTICDL_VERIFY_DMG:-}"
if [ -z "$verify" ] && [ "${GITHUB_ACTIONS:-}" = "true" ]; then
  verify=1
fi
if [ "$verify" = "1" ]; then
  DMG_PYTHON="$venv/bin/python" bash "$root/scripts/verify-dmg.sh" "$dmg" \
    "$dist/RusticDL-macos-arm64.tar.gz"
fi
