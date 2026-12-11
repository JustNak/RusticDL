#!/usr/bin/env bash
# Verify a built RusticDL DMG on macOS: mount it read-only, check the
# Applications link, volume icon, background and Finder layout (.DS_Store),
# codesign the app inside, then hdiutil verify, size and sha256.
# usage: DMG_PYTHON=<python with ds_store + mac_alias> verify-dmg.sh <dmg>
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
dmg="${1:?usage: verify-dmg.sh <dmg>}"
python="${DMG_PYTHON:-python3}"

mnt="$(mktemp -d "${TMPDIR:-/tmp}/rusticdl-dmg-mnt.XXXXXX")"
attached=0
cleanup() {
  if [ "$attached" = 1 ]; then
    hdiutil detach "$mnt" -quiet || hdiutil detach "$mnt" -force -quiet || true
  fi
  rmdir "$mnt" 2>/dev/null || true
}
trap cleanup EXIT

fail() {
  echo "DMG_VERIFY_FAIL $*" >&2
  exit 1
}

echo "DMG_VERIFY dmg=$(basename "$dmg")"
format="$(hdiutil imageinfo "$dmg" | awk -F': ' '/^Format:/ {print $2; exit}')"
echo "DMG_FORMAT $format"
[ "$format" = "UDZO" ] || fail "format=$format want=UDZO"

hdiutil attach "$dmg" -readonly -nobrowse -noautoopen -mountpoint "$mnt" -quiet
attached=1
echo "DMG_ATTACHED"
ls -la "$mnt"

app="$mnt/RusticDL.app"
[ -d "$app" ] || fail "missing RusticDL.app"
[ -L "$mnt/Applications" ] || fail "Applications is not a symlink"
link="$(readlink "$mnt/Applications")"
[ "$link" = "/Applications" ] || fail "Applications -> $link"
echo "DMG_OK applications_symlink -> $link"

[ -f "$mnt/.VolumeIcon.icns" ] || fail "missing .VolumeIcon.icns"
cmp -s "$mnt/.VolumeIcon.icns" "$app/Contents/Resources/AppIcon.icns" ||
  fail ".VolumeIcon.icns differs from AppIcon.icns"
echo "DMG_OK volume_icon = AppIcon.icns ($(shasum -a 256 "$mnt/.VolumeIcon.icns" | awk '{print $1}'))"
if command -v GetFileInfo >/dev/null 2>&1; then
  custom="$(GetFileInfo -aC "$mnt")"
  [ "$custom" = "1" ] || fail "custom icon flag on volume = $custom"
  echo "DMG_OK volume_custom_icon_flag=1"
fi

[ -f "$mnt/.background.tiff" ] || fail "missing .background.tiff"
echo "DMG_OK background .background.tiff"
tiffutil -info "$mnt/.background.tiff" | grep -iE 'directory|width|length|resolution' || true

"$python" "$script_dir/dmg/check_dsstore.py" "$mnt"

codesign --verify --deep --strict --verbose=2 "$app"
echo "DMG_OK codesign_verify_deep_strict"

hdiutil detach "$mnt" -quiet
attached=0
echo "DMG_DETACHED"

if hdiutil verify "$dmg"; then
  echo "DMG_OK hdiutil_verify"
else
  fail "hdiutil verify"
fi

echo "DMG_SIZE bytes=$(stat -f%z "$dmg")"
echo "DMG_SHA256 $(shasum -a 256 "$dmg" | awk '{print $1}')"
echo "DMG_VERIFY_OK"
