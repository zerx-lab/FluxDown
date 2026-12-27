#!/usr/bin/env bash
# 检查 NSH 与核心两个静态库能否同处一个可执行文件。两者各带一份 Rust 标准库和若干同名 C 库。
# 升级 NSH、升级 rustc 或改动核心的链接方式后运行；不需要启动模拟器设备。
#
# 用法：app/ios/scripts/check-runtimes.sh
# 前置：build-core.sh 跑过一次；装有 iOS 模拟器运行时。
#
# 1. 外部符号：两边都导出的名字。链接器只挡强定义的重名，弱定义会悄悄合并成一份，所以逐个列出。
# 2. panic 展开：两边各触发一次 panic，必须由各自的捕获点接住。展开表合并出错时表现为进程直接中止。
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/path.sh"
IOS="$(cd "$SCRIPT_DIR/.." && pwd)"
bun "$IOS/../scripts/fetch-sdk.ts" ios

NSH="$IOS/../.sdk/ios/NativeShell.xcframework/ios-arm64-simulator"
CORE="$IOS/CoreBindings/Artifacts/fluxdown_mobileFFI.xcframework/ios-arm64-simulator/libfluxdown_mobile.a"
[ -f "$CORE" ] || { echo "没有核心静态库，先运行 app/ios/scripts/build-core.sh" >&2; exit 1; }

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

echo "==> 外部符号"
# 空的占位符号，zstd 用它避免空目标文件；合并成一份没有影响。
ALLOWED='^_g_ZSTD_threading_useless_symbol$'
# 归档里有不含符号的目标文件，nm 会为此返回 1；是否读到内容由下面的非空判断把关。
exported() { { xcrun nm -gUj "$1" 2>/dev/null || true; } | awk '/^_/' | LC_ALL=C sort -u; }
exported "$NSH/NativeShell.framework/NativeShell" > "$WORK/nsh"
exported "$CORE" > "$WORK/core"
[ -s "$WORK/nsh" ] && [ -s "$WORK/core" ] || { echo "读不到静态库的符号表" >&2; exit 1; }
SHARED="$(LC_ALL=C comm -12 "$WORK/nsh" "$WORK/core" | awk -v allowed="$ALLOWED" '$0 !~ allowed')"
if [ -n "$SHARED" ]; then
  printf '两个静态库都导出了这些符号，运行时只会留下一份：\n%s\n' "$SHARED" >&2
  exit 1
fi
echo "没有冲突"

echo "==> panic 展开"
xcrun -sdk iphonesimulator clang -target arm64-apple-ios26.1-simulator -fexceptions -O1 \
  -c "$SCRIPT_DIR/check-runtimes.c" -o "$WORK/probe.o"
# 与应用一样从 Swift 引用 NSH，它需要的系统库才会自动链接。核心需要的系统库与 CoreBindings/Package.swift 一致。
printf 'import NativeShell\npublic let interface: Any.Type = NshAppView.self\n' > "$WORK/interface.swift"
xcrun -sdk iphonesimulator swiftc -target arm64-apple-ios26.1-simulator -parse-as-library \
  "$WORK/interface.swift" "$WORK/probe.o" "$CORE" -F "$NSH" \
  -framework Security -framework SystemConfiguration -framework CoreFoundation -lresolv \
  -o "$WORK/probe"

# NSH 不提供触发 panic 的接口，只能按符号找到它的捕获点与 panic 入口。它的符号都是局部的（nm 记作 t）。
address() {
  local found
  found="$(xcrun nm "$WORK/probe" | awk -v name="$1" '$2 == "t" && $3 ~ name { print $1 }')"
  [ "$(printf '%s' "$found" | awk 'END { print NR }')" = 1 ] \
    || { echo "在 NSH 里找不到唯一的 $1，升级后内部名称变了，请更新本脚本" >&2; exit 1; }
  echo "0x$found"
}
RUN_TASK="$(address '8nsh_core11main_threadNtB[0-9a-zA-Z]*_14MainThreadTask3run$')"
BEGIN_PANIC="$(address '3std9panicking11begin_panicReEB[0-9a-zA-Z]*_$')"

DEVICE="$(xcrun simctl list devices available -j | /usr/bin/python3 -c '
import json, sys
devices = [d["udid"] for runtime, found in json.load(sys.stdin)["devices"].items() if ".iOS-" in runtime for d in found]
print(devices[-1] if devices else "")')"
[ -n "$DEVICE" ] || { echo "没有可用的 iOS 模拟器设备" >&2; exit 1; }
# -s：独立进程，不启动设备。
xcrun simctl spawn -s "$DEVICE" "$WORK/probe" "$RUN_TASK" "$BEGIN_PANIC"
