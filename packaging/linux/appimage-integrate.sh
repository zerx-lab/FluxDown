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

replace_desktop=false
if [ -e "$desktop_file" ] || [ -L "$desktop_file" ]; then
  grep -Fqx 'X-FluxDown-AppImage=true' "$desktop_file" || exit 0
  replace_desktop=true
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

# Return false if another process already installed the destination.
publish_new() {
  if mv -nT "$1" "$2"; then
    [ ! -e "$1" ]
  elif [ -e "$2" ] || [ -L "$2" ]; then
    return 1
  else
    exit 1
  fi
}

desktop_tmp=
icon_tmp=
trap 'rm -f "$desktop_tmp" "$icon_tmp"' EXIT
trap 'exit 1' HUP INT TERM

mkdir -p "$desktop_dir"
desktop_tmp=$(mktemp "$desktop_file.tmp.XXXXXXXXXX")

LC_ALL=C APPIMAGE_PATH=$appimage awk '
  function exec_value(path,    i, c, value) {
    value = "\""
    for (i = 1; i <= length(path); i++) {
      c = substr(path, i, 1)
      # Escape the quoted Exec argument, then escape its backslashes for the key file.
      if (c == "\\")
        value = value "\\\\\\\\"
      else if (c == "\"" || c == "`" || c == "$")
        value = value "\\\\" c
      else if (c == "\t")
        value = value "\\t"
      else if (c == "\r")
        value = value "\\r"
      else if (c == "%")
        value = value "%%"
      else
        value = value c
    }
    return value "\""
  }
  /^Exec=/ {
    path = ENVIRON["APPIMAGE_PATH"]
    # GLib checks argv[0] before expanding %%. Exec also forbids "=" in argv[0].
    # nice with a zero adjustment forwards the path and URLs without changing priority.
    prefix = path ~ /[%=]/ ? "nice -n 0 " : ""
    print "Exec=" prefix exec_value(path) " %U"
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

if [ ! -e "$icon_file" ] && [ ! -L "$icon_file" ]; then
  mkdir -p "$icon_dir"
  icon_tmp=$(mktemp "$icon_file.tmp.XXXXXXXXXX")
  cp "$icon_source" "$icon_tmp"
  chmod 0644 "$icon_tmp"
  if publish_new "$icon_tmp" "$icon_file"; then
    touch "$data_home/icons/hicolor"
  fi
fi

cmp -s "$desktop_tmp" "$desktop_file" && exit 0
if "$replace_desktop"; then
  mv -fT "$desktop_tmp" "$desktop_file"
elif ! publish_new "$desktop_tmp" "$desktop_file"; then
  exit 0
fi

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$desktop_dir" >/dev/null 2>&1 || {
    echo "FluxDown: could not refresh the desktop application database" >&2
  }
fi
