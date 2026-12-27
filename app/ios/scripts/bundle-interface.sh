#!/usr/bin/env bash
# Xcode 构建阶段「Bundle Interface」：把 TSX 界面与外壳自己的文案放进应用包。Xcode 随后才签名。
#   <App>.app/nsh/            app/scripts/build-ui.ts 的产物，由 NshHost 载入
#   <App>.app/shell-strings/  shell-strings.ts 的产物，由 ShellTexts 读取
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/../../.."
source app/ios/scripts/path.sh
command -v bun >/dev/null || { echo "error: 找不到 bun，安装方法见 https://bun.sh" >&2; exit 1; }

case " ${FLUX_FLAVOR_CONDITIONS:-} " in
  *" FULL_FLAVOR "*) FLAVOR=full ;;
  *) FLAVOR=store ;;
esac

# 应用与核心必须是同一种 flavor。开发时只提醒；Release 直接失败，避免商店包带上 P2P 核心。
CORE_FLAVOR="$(cat app/ios/CoreBindings/Artifacts/flavor 2>/dev/null || true)"
if [ "$CORE_FLAVOR" != "$FLAVOR" ]; then
  MESSAGE="核心是 ${CORE_FLAVOR:-未知} 版，应用是 $FLAVOR 版；请运行 app/ios/scripts/build-core.sh --flavor $FLAVOR"
  [ "$CONFIGURATION" = Release ] && { echo "error: $MESSAGE" >&2; exit 1; }
  echo "warning: $MESSAGE"
fi

RESOURCES="$TARGET_BUILD_DIR/$UNLOCALIZED_RESOURCES_FOLDER_PATH"
bun app/scripts/build-ui.ts --flavor "$FLAVOR" --out "$RESOURCES/nsh"
bun app/ios/scripts/shell-strings.ts --flavor "$FLAVOR" --out "$RESOURCES/shell-strings"
