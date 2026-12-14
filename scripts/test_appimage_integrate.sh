#!/bin/sh
set -eu

repo=$(CDPATH='' cd -- "$(dirname "$0")/.." && pwd)
integrate=$repo/packaging/linux/appimage-integrate.sh
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT HUP INT TERM

gio_flags=$(pkg-config --cflags --libs gio-unix-2.0)
# shellcheck disable=SC2086
cc -o "$tmp/check-desktop" -x c - $gio_flags <<'EOF'
#include <gio/gdesktopappinfo.h>
#include <sys/wait.h>

static void check_child(GDesktopAppInfo *app, GPid pid, gpointer data)
{
    (void)app;
    unsigned int *count = data;
    int status;
    g_autoptr(GError) error = NULL;

    if (waitpid(pid, &status, 0) != pid)
        g_error("Could not wait for AppImage probe");
    if (!g_spawn_check_wait_status(status, &error))
        g_error("AppImage probe failed: %s", error->message);
    ++*count;
}

int main(int argc, char **argv)
{
    g_assert_cmpint(argc, ==, 2);
    g_autoptr(GKeyFile) desktop = g_key_file_new();
    g_autoptr(GError) error = NULL;
    if (!g_key_file_load_from_file(desktop, argv[1], G_KEY_FILE_NONE, &error))
        g_error("Could not load desktop entry: %s", error->message);

    g_autofree char *exec = g_key_file_get_string(desktop, "Desktop Entry", "Exec", &error);
    if (error != NULL)
        g_error("Invalid Exec value: %s", error->message);
    g_autoptr(GDesktopAppInfo) app = g_desktop_app_info_new_from_keyfile(desktop);
    g_assert_nonnull(app);

    g_autoptr(GList) uris = g_list_append(NULL, "https://example.invalid/a%20b");
    uris = g_list_append(uris, "https://example.invalid/second");
    unsigned int count = 0;
    if (!g_desktop_app_info_launch_uris_as_manager(app, uris, NULL, G_SPAWN_DO_NOT_REAP_CHILD,
                                                   NULL, NULL, check_child, &count, &error))
        g_error("Could not launch desktop entry: %s", error->message);
    g_assert_cmpuint(count, ==, 1);
    return 0;
}
EOF

# Keep shell metacharacters literal in the fixture.
# shellcheck disable=SC2016
appimage_dir=$tmp'/FluxDown=100% "night" \slash $cash `backtick`'
appimage_dir=$appimage_dir$(printf '\t\r')
mkdir -p "$appimage_dir" "$tmp/data"
appimage=$appimage_dir/FluxDown%U.AppImage
cat >"$appimage" <<'EOF'
#!/bin/sh
set -eu
if [ "$0" != "$EXPECTED_APPIMAGE_PATH" ]; then
  printf 'AppImage path mismatch: expected <%s>, got <%s>\n' "$EXPECTED_APPIMAGE_PATH" "$0" >&2
  exit 1
fi
[ "$#" -eq 2 ]
[ "$1" = 'https://example.invalid/a%20b' ]
[ "$2" = 'https://example.invalid/second' ]
EOF
chmod +x "$appimage"
cp "$repo/packaging/linux/com.fluxdown.app.desktop" "$appimage_dir/app.desktop"
printf 'default-icon' >"$appimage_dir/app.png"

XDG_DATA_HOME="$tmp/data" XDG_DATA_DIRS="$tmp/no-system" \
  "$integrate" "$appimage" "$appimage_dir/app.desktop" "$appimage_dir/app.png"

desktop=$tmp/data/applications/com.fluxdown.app.desktop
icon=$tmp/data/icons/hicolor/256x256/apps/com.fluxdown.app.png
EXPECTED_APPIMAGE_PATH=$appimage "$tmp/check-desktop" "$desktop"
grep -Fqx 'X-FluxDown-AppImage=true' "$desktop"
[ "$(cat "$icon")" = default-icon ]

# A later launch refreshes the AppImage path but leaves a user's selected icon intact.
printf 'user-selected-icon' >"$icon"
appimage2=$tmp/moved.AppImage
mv "$appimage" "$appimage2"
XDG_DATA_HOME="$tmp/data" XDG_DATA_DIRS="$tmp/no-system" \
  "$integrate" "$appimage2" "$appimage_dir/app.desktop" "$appimage_dir/app.png"
EXPECTED_APPIMAGE_PATH=$appimage2 "$tmp/check-desktop" "$desktop"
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
