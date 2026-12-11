#!/usr/bin/env bash
# Stage RusticDL.app, pack RusticDL-macos-arm64.tar.gz (and, on macOS,
# RusticDL-macos-arm64.dmg via package-macos-dmg.sh), and write SHA256SUMS.macos.
# Expects release binaries in target/release/.
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="${RUSTICDL_ROOT:-$(cd "$script_dir/.." && pwd)}"
install_script="${RUSTICDL_INSTALL_SCRIPT:-$root/scripts/install-macos.sh}"
dist="$root/dist-release"
stage="$dist/macos-stage"
app="$stage/RusticDL.app"
contents="$app/Contents"
macos_dir="$contents/MacOS"
resources="$contents/Resources"

rm -rf "$stage"
mkdir -p "$macos_dir" "$resources/scripts" "$dist"

need() {
  if [ ! -f "$1" ]; then
    echo "Missing $1" >&2
    exit 1
  fi
}

need "$root/target/release/rusticdl"
need "$root/target/release/rusticdl-native-host"
need "$root/target/release/rusticdl-updater"
need "$install_script"
need "$root/scripts/register-native-host.sh"
need "$root/scripts/unregister-native-host.sh"

version="${RUSTICDL_VERSION:-}"
if [ -z "$version" ]; then
  version="$(python3 - "$root/Cargo.toml" <<'PY'
import pathlib, re, sys
text = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
m = re.search(r'(?m)^version\s*=\s*"([^"]+)"', text)
print(m.group(1) if m else "0.0.0")
PY
)"
fi
short_version="${version%%-*}"
min_os="${MACOSX_DEPLOYMENT_TARGET:-12.0}"

cp -f "$root/target/release/rusticdl" "$macos_dir/rusticdl"
cp -f "$root/target/release/rusticdl-native-host" "$macos_dir/rusticdl-native-host"
cp -f "$root/target/release/rusticdl-updater" "$macos_dir/rusticdl-updater"
chmod +x "$macos_dir/rusticdl" "$macos_dir/rusticdl-native-host" "$macos_dir/rusticdl-updater"

cp -f "$install_script" "$stage/install-macos.sh"
cp -f "$root/scripts/register-native-host.sh" "$resources/scripts/register-native-host.sh"
cp -f "$root/scripts/unregister-native-host.sh" "$resources/scripts/unregister-native-host.sh"
chmod +x "$stage/install-macos.sh" "$resources/scripts/"*.sh

cp -f "$root/apps/native-host/manifests/chromium.template.json" "$resources/scripts/chromium.template.json"
cp -f "$root/apps/native-host/manifests/edge.template.json" "$resources/scripts/edge.template.json"
cp -f "$root/apps/native-host/manifests/firefox.template.json" "$resources/scripts/firefox.template.json"
cp -f "$root/apps/extension/chromium-identity.json" "$resources/scripts/chromium-identity.json"

# Generate AppIcon.icns from the bundled brand PNGs when running on macOS.
if command -v iconutil >/dev/null 2>&1; then
  iconset="$stage/AppIcon.iconset"
  mkdir -p "$iconset"
  cp -f "$root/assets/brand/icon-16.png"   "$iconset/icon_16x16.png"
  cp -f "$root/assets/brand/icon-32.png"   "$iconset/icon_16x16@2x.png"
  cp -f "$root/assets/brand/icon-32.png"   "$iconset/icon_32x32.png"
  cp -f "$root/assets/brand/icon-64.png"   "$iconset/icon_32x32@2x.png"
  cp -f "$root/assets/brand/icon-128.png"  "$iconset/icon_128x128.png"
  cp -f "$root/assets/brand/icon-256.png"  "$iconset/icon_128x128@2x.png"
  cp -f "$root/assets/brand/icon-256.png"  "$iconset/icon_256x256.png"
  cp -f "$root/assets/brand/icon-512.png"  "$iconset/icon_256x256@2x.png"
  cp -f "$root/assets/brand/icon-512.png"  "$iconset/icon_512x512.png"
  cp -f "$root/assets/brand/icon-1024.png" "$iconset/icon_512x512@2x.png"
  iconutil -c icns "$iconset" -o "$resources/AppIcon.icns"
  rm -rf "$iconset"
fi

cat > "$contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>RusticDL</string>
  <key>CFBundleDisplayName</key>
  <string>RusticDL</string>
  <key>CFBundleIdentifier</key>
  <string>com.rusticdl.app</string>
  <key>CFBundleExecutable</key>
  <string>rusticdl</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${short_version}</string>
  <key>CFBundleVersion</key>
  <string>${version}</string>
  <key>LSMinimumSystemVersion</key>
  <string>${min_os}</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>LSApplicationCategoryType</key>
  <string>public.app-category.utilities</string>
</dict>
</plist>
EOF

# Ad-hoc sign so Apple Silicon runs the bundle cleanly without linker-signature drift.
if command -v codesign >/dev/null 2>&1; then
  codesign --force --deep --sign - "$app"
fi

# COPYFILE_DISABLE prevents macOS BSD tar from adding ._ AppleDouble entries.
COPYFILE_DISABLE=1 tar -czf "$dist/RusticDL-macos-arm64.tar.gz" -C "$stage" \
  RusticDL.app \
  install-macos.sh

(
  cd "$dist"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum RusticDL-macos-arm64.tar.gz > SHA256SUMS.macos
  else
    shasum -a 256 RusticDL-macos-arm64.tar.gz > SHA256SUMS.macos
  fi
)

echo "Wrote $dist/RusticDL-macos-arm64.tar.gz"

# Drag-to-install DMG next to the tarball (macOS only; RUSTICDL_DMG=0 skips it).
if [ "$(uname -s)" = "Darwin" ] && [ "${RUSTICDL_DMG:-1}" != "0" ]; then
  RUSTICDL_ROOT="$root" bash "$root/scripts/package-macos-dmg.sh" "$app"
fi

echo "Wrote $dist/SHA256SUMS.macos"
cat "$dist/SHA256SUMS.macos"
