#!/usr/bin/env bash
# 统信 UOS / deepin 应用商店 deb：按商店打包规范重排 GPUI 客户端，随正式版发布为
# FluxDown-<ver>-uos-{x64,arm64}.deb。保留 uos 前缀，避免官网和应用内更新误选商店包。
#
# 与官方 deb（scripts/package_gpui_linux.sh）的差异：
# - 包名 = appid `com.fluxdown.app`，文件全部在 /opt/apps/com.fluxdown.app/{info,entries,files}，
#   不写 /usr；entries 由 DDE 链接到系统菜单 / 图标目录，因此没有 maintainer 脚本。
# - 四个二进制同在 files/bin（desktop / agent 按 current_exe 找兄弟程序）。
# - 安装根不在 /opt/fluxdown 且包名不是 fluxdown：agent 判为第三方系统包，应用内更新只提示
#   经应用商店更新（native/agent/src/update/install/detect.rs）。
# - xz 压缩：商店解析器不认 zstd（dpkg 1.21+ 在 Ubuntu 上的默认）。
#
# 用法：VERSION=0.6.9 BIN_DIR=target/release OUT_DIR=build/installer \
#       packaging/uos/build_deb.sh
# 依赖：dpkg-deb、od。默认按本机架构打包，交叉构建时显式指定 DEB_ARCH。
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
VERSION=${VERSION:?VERSION required}
BIN_DIR=${BIN_DIR:?BIN_DIR required}
OUT_DIR=${OUT_DIR:-"$REPO/build/installer"}
APPID=com.fluxdown.app
BINS=(fluxdown-desktop fluxdown-agent fluxdownd fluxdown_nmh)
ICON_SVG="$REPO/assets/logo/fluxdown_logo.svg"

# info 的 version 只允许纯数字点分段，且须与 control 的 Version 一致：预发布版不能上架。
if [[ ! $VERSION =~ ^[0-9]+(\.[0-9]+){2,3}$ ]]; then
  echo "VERSION must be a stable numeric version (got '$VERSION')" >&2
  exit 1
fi

DEB_ARCH=${DEB_ARCH:-$(dpkg --print-architecture)}
# ELF64 little-endian 的 e_machine（偏移 18），避免把不同架构的兄弟进程混进同一包。
case "$DEB_ARCH" in
  amd64) suffix=x64; machine=3e00 ;;
  arm64) suffix=arm64; machine=b700 ;;
  *) echo "Unsupported UOS architecture: $DEB_ARCH" >&2; exit 1 ;;
esac

mkdir -p "$OUT_DIR"
OUT_DIR=$(cd "$OUT_DIR" && pwd)
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

ROOT="$WORK/root"
APP="$ROOT/opt/apps/$APPID"
mkdir -p "$ROOT/DEBIAN" "$APP/files/bin" "$APP/entries/applications" \
  "$APP/entries/icons/hicolor/scalable/apps"

for bin in "${BINS[@]}"; do
  header=$(od -An -v -tx1 -N20 "$BIN_DIR/$bin" | tr -d '[:space:]')
  if [[ $header != 7f454c460201* || ${header:36:4} != "$machine" ]]; then
    echo "$bin is not a $DEB_ARCH ELF64 binary" >&2
    exit 1
  fi
  install -m 0755 "$BIN_DIR/$bin" "$APP/files/bin/$bin"
done
install -m 0644 "$ICON_SVG" "$APP/entries/icons/hicolor/scalable/apps/$APPID.svg"

# Exec 须为绝对路径；文件名须与 appid 一致（agent 用 xdg-mime default com.fluxdown.app.desktop 注册关联）。
cat >"$APP/entries/applications/$APPID.desktop" <<EOF
[Desktop Entry]
Name=FluxDown
Name[zh_CN]=FluxDown
GenericName=Download Manager
GenericName[zh_CN]=下载管理器
Comment=Free IDM-alternative download manager
Comment[zh_CN]=免费的多协议下载管理器
Exec=/opt/apps/$APPID/files/bin/fluxdown-desktop %U
Icon=$APPID
Type=Application
Terminal=false
Categories=Network;FileTransfer;
MimeType=application/x-bittorrent;x-scheme-handler/magnet;x-scheme-handler/fluxdown;x-scheme-handler/ed2k;
Keywords=download;manager;idm;torrent;magnet;ed2k;
Keywords[zh_CN]=下载;下载器;种子;磁力;
StartupWMClass=$APPID
StartupNotify=true
EOF

cat >"$APP/info" <<EOF
{
  "appid": "$APPID",
  "name": "FluxDown",
  "version": "$VERSION",
  "arch": ["$DEB_ARCH"],
  "permissions": {
    "autostart": true,
    "notification": true,
    "trayicon": true,
    "clipboard": true,
    "account": false,
    "bluetooth": false,
    "camera": false,
    "audio_record": false,
    "installed_apps": false
  }
}
EOF

INSTALLED_KB=$(du -sk "$ROOT/opt" | awk '{print $1}')
cat >"$ROOT/DEBIAN/control" <<EOF
Package: $APPID
Version: $VERSION
Architecture: $DEB_ARCH
Maintainer: FluxDown Team <contact@fluxdown.app>
Homepage: https://fluxdown.com
Section: net
Priority: optional
Installed-Size: ${INSTALLED_KB}
Depends: libc6 (>= 2.35), libgtk-3-0 | libgtk-3-0t64, libayatana-appindicator3-1, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libx11-xcb1, libvulkan1, libfontconfig1, libfreetype6, libasound2 | libasound2t64, libdbus-1-3, libxdo3
Recommends: xdg-utils, mesa-vulkan-drivers
Conflicts: fluxdown
Description: Free IDM-alternative download manager
 FluxDown is a Rust-powered, open-source download manager.
 Supports HTTP/HTTPS/FTP, BitTorrent magnetic links, and HLS/DASH streaming
 with multi-threaded acceleration and seamless browser integration.
EOF

DEB_OUT="$OUT_DIR/FluxDown-${VERSION}-uos-${suffix}.deb"
dpkg-deb -Zxz --build --root-owner-group "$ROOT" "$DEB_OUT"
ls -la "$DEB_OUT"
