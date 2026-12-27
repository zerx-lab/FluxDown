#!/usr/bin/env bash
# 检查 iOS 外壳与它的测试能否编译：不编译 Rust、不链接、不启动模拟器，半分钟内出结果。
# 一直做到 SIL 阶段：数据竞争等并发报错和部分编译器崩溃只在那里出现，单纯的类型检查查不出。
# Swift 选项与工程设置一致；改了工程的语言选项要同步改这里。
#
# 用法：app/ios/scripts/typecheck.sh [full|store]    缺省两种都查
# 前置：build-bindings.sh 或 build-core.sh 跑过一次；NSH SDK 缺失时自动下载。
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/path.sh"
IOS="$(cd "$SCRIPT_DIR/.." && pwd)"
case "${1:-all}" in
  all) FLAVORS=(full store) ;;
  full | store) FLAVORS=("$1") ;;
  *) echo "usage: typecheck.sh [full|store]" >&2; exit 64 ;;
esac

BINDINGS="$IOS/CoreBindings/Sources/CoreBindings/fluxdown_mobile.swift"
HEADERS="$IOS/CoreBindings/Artifacts/headers"
[ -f "$BINDINGS" ] && [ -d "$HEADERS" ] \
  || { echo "没有核心绑定，先运行 app/ios/scripts/build-bindings.sh" >&2; exit 1; }
bun "$IOS/../scripts/fetch-sdk.ts" ios

TARGET="arm64-apple-ios26.1-simulator"
SDK="$(xcrun --sdk iphonesimulator --show-sdk-path)"
PLATFORM="$(xcrun --sdk iphonesimulator --show-sdk-platform-path)"
NSH="$IOS/../.sdk/ios/NativeShell.xcframework/ios-arm64-simulator"
swiftc() { xcrun swiftc -sdk "$SDK" -target "$TARGET" -parse-as-library "$@"; }
# 编译一个模块到 SIL 并写出它的接口。参数：模块名、输出目录、源码目录、其余选项。
check() {
  local module="$1" out="$2" sources="$3"
  shift 3
  local files=()
  while IFS= read -r -d '' file; do files+=("$file"); done < <(find "$sources" -name '*.swift' -print0)
  swiftc -wmo -emit-sil -o /dev/null -swift-version 6 -module-name "$module" -enable-testing \
    -emit-module-path "$out/$module.swiftmodule" "$@" "${files[@]}"
}

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

# 绑定有几千行且很少变：按内容缓存。先写临时目录再改名，同时跑几份检查也不会读到半成品。
CACHE="$IOS/build/typecheck/$(cat "$BINDINGS" "$HEADERS"/* "$0" | shasum | cut -d' ' -f1)"
if [ ! -d "$CACHE" ]; then
  mkdir "$WORK/core"
  swiftc -swift-version 5 -suppress-warnings -module-name CoreBindings -I "$HEADERS" \
    -emit-module -emit-module-path "$WORK/core/CoreBindings.swiftmodule" "$BINDINGS"
  mkdir -p "$(dirname "$CACHE")"
  mv -n "$WORK/core" "$CACHE"
fi

check ShellKit "$WORK" "$IOS/ShellKit/Sources"

OPTIONS=(-default-isolation MainActor -I "$WORK" -I "$CACHE" -I "$HEADERS" -F "$NSH")
# 工程开着 SWIFT_APPROACHABLE_CONCURRENCY；其余几项在 Swift 6 模式下本来就生效。
for feature in InferIsolatedConformances NonisolatedNonsendingByDefault MemberImportVisibility; do
  OPTIONS+=(-enable-upcoming-feature "$feature")
done

for flavor in "${FLAVORS[@]}"; do
  FLAGS=(-D DEBUG)
  [ "$flavor" = full ] && FLAGS+=(-D FULL_FLAVOR)
  APP="$WORK/$flavor"
  mkdir "$APP"
  check FluxDown "$APP" "$IOS/FluxDown" "${OPTIONS[@]}" "${FLAGS[@]}"
  check FluxDownTests "$APP" "$IOS/FluxDownTests" "${OPTIONS[@]}" "${FLAGS[@]}" -I "$APP" \
    -F "$PLATFORM/Developer/Library/Frameworks" -plugin-path "$(dirname "$(xcrun -f swiftc)")/../lib/swift/host/plugins/testing"
  echo "typecheck $flavor ok"
done
