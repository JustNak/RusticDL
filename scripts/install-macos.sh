#!/usr/bin/env bash
# Per-user macOS install: copy RusticDL.app to ~/Applications (or RUSTICDL_APP_DIR)
# and register the browser native messaging host (no sudo required).
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [ -d "$script_dir/RusticDL.app" ]; then
  app_src="$script_dir/RusticDL.app"
elif [ -d "$script_dir/../RusticDL.app" ]; then
  app_src="$(cd "$script_dir/.." && pwd)/RusticDL.app"
else
  echo "Could not find RusticDL.app next to install-macos.sh." >&2
  echo "Extract RusticDL-macos-arm64.tar.gz and run ./install-macos.sh from that folder." >&2
  exit 1
fi

app_dir="${RUSTICDL_APP_DIR:-$HOME/Applications}"
app_dest="$app_dir/RusticDL.app"

mkdir -p "$app_dir"
rm -rf "$app_dest"

if command -v ditto >/dev/null 2>&1; then
  ditto "$app_src" "$app_dest"
else
  cp -R "$app_src" "$app_dest"
fi

chmod +x "$app_dest/Contents/MacOS/rusticdl" \
  "$app_dest/Contents/MacOS/rusticdl-native-host" \
  "$app_dest/Contents/MacOS/rusticdl-updater" 2>/dev/null || true

if command -v xattr >/dev/null 2>&1; then
  xattr -dr com.apple.quarantine "$app_dest" 2>/dev/null || true
fi

register_script="$app_dest/Contents/Resources/scripts/register-native-host.sh"
if [ -x "$register_script" ] && [ -f "$app_dest/Contents/MacOS/rusticdl-native-host" ]; then
  "$register_script" \
    --host-binary "$app_dest/Contents/MacOS/rusticdl-native-host" \
    --desktop-binary "$app_dest/Contents/MacOS/rusticdl" \
    --quiet
fi

echo "Installed RusticDL to $app_dest"
echo "  Launch: open \"$app_dest\""
echo
echo "Load the browser extension separately (see docs/browser-extension.md)."
echo "In-app updates replace $app_dest automatically."
