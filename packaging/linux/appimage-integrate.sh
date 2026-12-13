#!/bin/sh
set -eu

appimage=${1:-}
desktop_template=${2:-}
icon_source=${3:-}
[ -n "$appimage" ] && [ -f "$appimage" ] || exit 0
[ -f "$desktop_template" ] && [ -f "$icon_source" ] || exit 1

case "$appimage" in
  /*) ;;
  *) echo "FluxDown: AppImage path must be absolute" >&2; exit 1 ;;
esac
case "$appimage" in
  *'
'*) echo "FluxDown: AppImage path cannot contain a newline" >&2; exit 1 ;;
esac

data_home=${XDG_DATA_HOME:-}
case "$data_home" in
  /*) ;;
  *)
    [ -n "${HOME:-}" ] || exit 0
    data_home=$HOME/.local/share
    ;;
esac

id=com.fluxdown.app
desktop_dir=$data_home/applications
desktop_file=$desktop_dir/$id.desktop
icon_dir=$data_home/icons/hicolor/256x256/apps
icon_file=$icon_dir/$id.png

if [ -e "$desktop_file" ] || [ -L "$desktop_file" ]; then
  grep -Fqx 'X-FluxDown-AppImage=true' "$desktop_file" || exit 0
else
  data_dirs=${XDG_DATA_DIRS:-/usr/local/share:/usr/share}
  old_ifs=$IFS
  IFS=:
  set -f
  for data_dir in $data_dirs; do
    if [ -f "$data_dir/applications/$id.desktop" ]; then
      IFS=$old_ifs
      set +f
      exit 0
    fi
  done
  IFS=$old_ifs
  set +f
fi

mkdir -p "$desktop_dir" "$icon_dir"
desktop_tmp=$desktop_file.tmp.$$
icon_tmp=$icon_file.tmp.$$
trap 'rm -f "$desktop_tmp" "$icon_tmp"' EXIT HUP INT TERM

if [ ! -e "$icon_file" ] && [ ! -L "$icon_file" ]; then
  cp "$icon_source" "$icon_tmp"
  chmod 0644 "$icon_tmp"
  mv -f "$icon_tmp" "$icon_file"
  touch "$data_home/icons/hicolor"
fi

APPIMAGE_PATH=$appimage awk '
  function exec_value(path,    i, c, value) {
    value = "\""
    for (i = 1; i <= length(path); i++) {
      c = substr(path, i, 1)
      if (c == "%") {
        value = value "%%"
      } else {
        if (c == "\\" || c == "\"" || c == "`" || c == "$")
          value = value "\\"
        value = value c
      }
    }
    return value "\" %U"
  }
  /^Exec=/ {
    print "Exec=" exec_value(ENVIRON["APPIMAGE_PATH"])
    found_exec = 1
    next
  }
  /^X-FluxDown-AppImage=true$/ { next }
  { print }
  END {
    if (!found_exec)
      exit 1
    print "X-FluxDown-AppImage=true"
  }
' "$desktop_template" >"$desktop_tmp"
chmod 0644 "$desktop_tmp"

if ! cmp -s "$desktop_tmp" "$desktop_file"; then
  mv -f "$desktop_tmp" "$desktop_file"
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$desktop_dir" >/dev/null 2>&1 || {
      echo "FluxDown: could not refresh the desktop application database" >&2
    }
  fi
else
  rm -f "$desktop_tmp"
fi
