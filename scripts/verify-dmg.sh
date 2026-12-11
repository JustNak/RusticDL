#!/usr/bin/env bash
# Verify a built RusticDL DMG on macOS: mount it read-only, check the
# Applications link, volume icon, background and Finder layout (.DS_Store),
# volume name, codesign the app inside and that it is the same app as the
# tarball's, then hdiutil verify, size and sha256. Also logs evidence about
# .DS_Store contents, owners and xattrs.
# usage: DMG_PYTHON=<python with ds_store + mac_alias> verify-dmg.sh <dmg> [tarball]
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
dmg="${1:?usage: verify-dmg.sh <dmg>}"
tarball="${2:-$(dirname "$dmg")/RusticDL-macos-arm64.tar.gz}"
python="${DMG_PYTHON:-python3}"
in_actions=0
[ "${GITHUB_ACTIONS:-}" = "true" ] && in_actions=1

mnt="$(mktemp -d "${TMPDIR:-/tmp}/rusticdl-dmg-mnt.XXXXXX")"
attached=0
tar_tmp=""
cleanup() {
  if [ -n "$tar_tmp" ]; then
    rm -rf "$tar_tmp"
  fi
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

# Evidence only (owners and xattrs inside the image).
echo "DMG_EVIDENCE ls -le@ (mount root)"
ls -le@ "$mnt" || echo "DMG_EVIDENCE ls -le@ unavailable"
echo "DMG_EVIDENCE xattr -lr (mount, recursive)"
xattr -lr "$mnt" 2>&1 | sed "s|$mnt|<mnt>|g" || echo "DMG_EVIDENCE xattr unavailable"

# Volume name.
volume="$(diskutil info "$mnt" | awk -F': *' '/Volume Name:/ {print $2; exit}' | sed 's/[[:space:]]*$//')"
[ "$volume" = "RusticDL" ] || fail "volume name='$volume' want='RusticDL'"
echo "DMG_OK volume_name=$volume"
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
elif [ "$in_actions" = 1 ]; then
  fail "GetFileInfo is missing on this GitHub Actions runner"
else
  echo "DMG_SKIP volume_custom_icon_flag (GetFileInfo missing)"
fi

[ -f "$mnt/.background.tiff" ] || fail "missing .background.tiff"
echo "DMG_OK background .background.tiff"
tiff_info="$(tiffutil -info "$mnt/.background.tiff")"
printf '%s\n' "$tiff_info" | grep -iE 'directory|width|length|resolution' || true
# Exactly two representations: 660x400 (1x) and 1320x800 (@2x).
reps="$(printf '%s\n' "$tiff_info" | awk '
  /Image Width:/ { w = $3 }
  /Image Length:/ { print w "x" $6 }' | sort)"
want="$(printf '1320x800\n660x400')"
[ "$reps" = "$want" ] ||
  fail "background TIFF representations=[$(echo $reps)] want=[1320x800 660x400]"
echo "DMG_OK background_representations=660x400,1320x800"

"$python" "$script_dir/dmg/check_dsstore.py" "$mnt"

# Evidence: raw .DS_Store strings, searched for build-host paths and the
# runner username. A leaked absolute path fails the build.
ds="$mnt/.DS_Store"
[ -f "$ds" ] || fail "missing .DS_Store"
echo "DMG_EVIDENCE .DS_Store bytes=$(wc -c < "$ds" | tr -d ' ')"
ds_strings="$("$python" -c '
import re, sys
data = open(sys.argv[1], "rb").read()
out = set()
for m in re.finditer(rb"[\x20-\x7e]{4,}", data):
    out.add(m.group().decode("ascii"))
for enc in ("utf-16-be", "utf-16-le"):
    text = data.decode(enc, errors="ignore")
    for m in re.finditer(r"[\x20-\x7e]{4,}", text):
        out.add(m.group())
print("\n".join(sorted(out)))
' "$ds")"
echo "DMG_EVIDENCE .DS_Store strings:"
printf '%s\n' "$ds_strings" | sed 's/^/  | /'
leaks="$(printf '%s\n' "$ds_strings" | grep -E '/Users/|/home/|/private/|/var/folders|/tmp/|runner' || true)"
user_name="${USER:-$(id -un 2>/dev/null || true)}"
if [ -n "$user_name" ] && [ "$user_name" != root ]; then
  leaks="$leaks$(printf '%s\n' "$ds_strings" | grep -F -- "$user_name" || true)"
fi
if [ -n "${HOME:-}" ]; then
  leaks="$leaks$(printf '%s\n' "$ds_strings" | grep -F -- "$HOME" || true)"
fi
if [ -n "$leaks" ]; then
  printf '%s\n' "$leaks" | sed 's/^/DMG_EVIDENCE leak: /'
  fail ".DS_Store contains a build-host path or user name"
fi
echo "DMG_EVIDENCE dsstore_no_host_paths (searched /Users/ /home/ /private/ /var/folders /tmp/ runner user=$user_name)"

codesign --verify --deep --strict --verbose=2 "$app"
echo "DMG_OK codesign_verify_deep_strict"

# The app inside the DMG must be the app inside the tarball.
[ -f "$tarball" ] || fail "missing tarball $tarball"
tar_tmp="$(mktemp -d "${TMPDIR:-/tmp}/rusticdl-dmg-tar.XXXXXX")"
tar -xzf "$tarball" -C "$tar_tmp" RusticDL.app
# Compare Info.plist and every file under Contents/MacOS (names and sha256).
app_files() { (cd "$1/Contents" && { echo Info.plist; find MacOS -type f; } | LC_ALL=C sort | xargs shasum -a 256); }
dmg_files="$(app_files "$app")"
tar_files="$(app_files "$tar_tmp/RusticDL.app")"
[ -n "$dmg_files" ] && [ "$dmg_files" = "$tar_files" ] ||
  fail "app differs from the tarball's app (Info.plist or Contents/MacOS)"
dmg_bin="$(shasum -a 256 "$app/Contents/MacOS/rusticdl" | awk '{print $1}')"
echo "DMG_OK same_app_as_tarball files=$(printf '%s\n' "$dmg_files" | wc -l | tr -d ' ') main_binary_sha256=$dmg_bin"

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
