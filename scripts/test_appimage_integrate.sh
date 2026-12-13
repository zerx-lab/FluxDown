#!/bin/sh
set -eu

repo=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
integrate=$repo/packaging/linux/appimage-integrate.sh
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT HUP INT TERM

appimage_dir="$tmp/FluxDown 100% \"night\""
mkdir -p "$appimage_dir" "$tmp/data"
appimage=$appimage_dir/FluxDown.AppImage
touch "$appimage"
cp "$repo/packaging/linux/com.fluxdown.app.desktop" "$appimage_dir/app.desktop"
printf 'default-icon' >"$appimage_dir/app.png"

XDG_DATA_HOME="$tmp/data" XDG_DATA_DIRS="$tmp/no-system" \
  "$integrate" "$appimage" "$appimage_dir/app.desktop" "$appimage_dir/app.png"

desktop=$tmp/data/applications/com.fluxdown.app.desktop
icon=$tmp/data/icons/hicolor/256x256/apps/com.fluxdown.app.png
escaped_appimage=$(printf '%s' "$appimage" | sed 's/\\/\\\\/g; s/"/\\"/g; s/`/\\`/g; s/\$/\\$/g; s/%/%%/g')
grep -Fqx "Exec=\"$escaped_appimage\" %U" "$desktop"
grep -Fqx 'X-FluxDown-AppImage=true' "$desktop"
[ "$(cat "$icon")" = default-icon ]

# A later launch refreshes the AppImage path but leaves a user's selected icon intact.
printf 'user-selected-icon' >"$icon"
appimage2=$tmp/moved.AppImage
touch "$appimage2"
XDG_DATA_HOME="$tmp/data" XDG_DATA_DIRS="$tmp/no-system" \
  "$integrate" "$appimage2" "$appimage_dir/app.desktop" "$appimage_dir/app.png"
grep -Fqx "Exec=\"$appimage2\" %U" "$desktop"
[ "$(cat "$icon")" = user-selected-icon ]

# Never replace a desktop entry that wasn't created by this integration.
printf '[Desktop Entry]\nName=User Entry\n' >"$desktop"
appimage3=$tmp/another.AppImage
touch "$appimage3"
XDG_DATA_HOME="$tmp/data" XDG_DATA_DIRS="$tmp/no-system" \
  "$integrate" "$appimage3" "$appimage_dir/app.desktop" "$appimage_dir/app.png"
grep -Fqx 'Name=User Entry' "$desktop"

# Do not add a user launcher when a system package already owns this desktop ID.
mkdir -p "$tmp/system/applications"
cp "$repo/packaging/linux/com.fluxdown.app.desktop" "$tmp/system/applications/com.fluxdown.app.desktop"
appimage4=$tmp/system-installed.AppImage
touch "$appimage4"
XDG_DATA_HOME="$tmp/empty-data" XDG_DATA_DIRS="$tmp/system" \
  "$integrate" "$appimage4" "$appimage_dir/app.desktop" "$appimage_dir/app.png"
[ ! -e "$tmp/empty-data/applications/com.fluxdown.app.desktop" ]

echo "AppImage desktop integration checks passed"
