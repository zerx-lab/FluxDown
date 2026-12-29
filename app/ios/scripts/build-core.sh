#!/usr/bin/env bash
# 构建 iOS 用的 Rust 核心（crate `fluxdown_mobile`）与 Swift 绑定，并备好 NSH SDK。之后工程即可用 Xcode 构建。
#   CoreBindings/Artifacts/fluxdown_mobileFFI.xcframework   静态库（真机 arm64 + 模拟器 arm64）+ C 头
#   CoreBindings/Sources/CoreBindings/fluxdown_mobile.swift  UniFFI 绑定（见 build-bindings.sh）
# 都是构建产物（已 gitignore），改了 native/ 下任何 Rust 源码后重跑本脚本，再回 Xcode 构建。
#
# 用法：app/ios/scripts/build-core.sh [--release] [--flavor store|full] [--cloud-url URL] [--run]
#   --release        发布 / 性能测试用；默认 debug（编译快，引擎 BT 数据面 crate 仍按 profile.dev.package 开 O3）。
#   --flavor         full（默认，侧载 / 开发）= 引擎含 BitTorrent、eD2K 与插件（iOS 目标追加 --features plugins）；
#                    store（App Store / TestFlight）= iOS 目标追加 --no-default-features，编译期剔除 P2P
#                    与外部组件（fluxdown_mobile 的 `p2p`、`components`，默认开启），插件（`plugins`，默认关闭）也不带。
#                    产物旁写 CoreBindings/Artifacts/flavor 标记；store 的 App 另需 xcodebuild 传 FLUX_FLAVOR_CONDITIONS=（置空）。
#   --cloud-url URL  FluxCloud 地址，编译期写入核心（等价于导出 FLUXCLOUD_BASE_URL；参数优先）。
#                    都未提供时核心回退到 http://127.0.0.1:8720（本机 FluxCloud 开发服务），脚本会提示。
#   --run            核心构建完后顺带构建 App，安装并重启到模拟器，没有已启动的就自动启动一台 iPhone（无需再回 Xcode 点运行）；flavor 与 App 一致。
# 可选 FLUXDOWN_APP_VERSION：编译期产品版本，缺省由核心取仓库版本。
set -euo pipefail

PROFILE_FLAG=""
PROFILE_DIR="debug"
RUN_APP=0
FLAVOR="full"
while [ $# -gt 0 ]; do
  case "$1" in
    --release) PROFILE_FLAG="--release"; PROFILE_DIR="release" ;;
    --run) RUN_APP=1 ;;
    --flavor)
      [ $# -ge 2 ] || { echo "--flavor needs a value (store|full)" >&2; exit 64; }
      FLAVOR="$2"
      shift
      ;;
    --flavor=*) FLAVOR="${1#--flavor=}" ;;
    --cloud-url)
      [ $# -ge 2 ] || { echo "--cloud-url needs a value" >&2; exit 64; }
      export FLUXCLOUD_BASE_URL="$2"
      shift
      ;;
    --cloud-url=*) export FLUXCLOUD_BASE_URL="${1#--cloud-url=}" ;;
    *) echo "unknown argument: $1 (expected --release, --flavor store|full, --cloud-url URL, --run)" >&2; exit 64 ;;
  esac
  shift
done
case "$FLAVOR" in
  full) CARGO_FLAVOR_ARGS=(--features plugins); XCODE_FLAVOR_ARGS=() ;;
  store) CARGO_FLAVOR_ARGS=(--no-default-features); XCODE_FLAVOR_ARGS=("FLUX_FLAVOR_CONDITIONS=") ;;
  *) echo "--flavor must be store or full (got '$FLAVOR')" >&2; exit 64 ;;
esac

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/path.sh"
IOS_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
REPO_ROOT="$(cd "$IOS_ROOT/../.." && pwd)"
ARTIFACTS="$IOS_ROOT/CoreBindings/Artifacts"
CRATE="fluxdown_mobile"
XCFRAMEWORK="$ARTIFACTS/${CRATE}FFI.xcframework"

# 与 Xcode 工程的最低部署版本一致，避免链接期 "built for newer iOS" 警告。
export IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-26.1}"

# agent 用 option_env!("FLUXCLOUD_BASE_URL") 读取：空串会被当成「已设置」写进二进制，必须清掉。
# 变量变化时 cargo 按 env-dep 自动重编 fluxdown_agent，无需 clean。
if [ -n "${FLUXCLOUD_BASE_URL:-}" ]; then
  echo "==> FluxCloud: $FLUXCLOUD_BASE_URL"
else
  unset FLUXCLOUD_BASE_URL
  echo "==> FluxCloud: http://127.0.0.1:8720 (default; pass --cloud-url URL for a real server)"
fi

# 插件的 quickjs-jit 没有 iOS 的预生成绑定，编译时由 bindgen 生成：用 Xcode 自带的 libclang，并按目标指给它 SDK
# （离开 Xcode 时它找不到系统头文件）。
if [ "$FLAVOR" = full ]; then
  DEVELOPER="$(xcode-select -p)"
  DEVICE_SDK="$(xcrun --sdk iphoneos --show-sdk-path)"
  SIMULATOR_SDK="$(xcrun --sdk iphonesimulator --show-sdk-path)"
  export LIBCLANG_PATH="$DEVELOPER/Toolchains/XcodeDefault.xctoolchain/usr/lib"
  export BINDGEN_EXTRA_CLANG_ARGS_aarch64_apple_ios="-isysroot \"$DEVICE_SDK\""
  export BINDGEN_EXTRA_CLANG_ARGS_aarch64_apple_ios_sim="-isysroot \"$SIMULATOR_SDK\""
fi

cd "$REPO_ROOT"
bun app/scripts/fetch-sdk.ts ios
TARGET_DIR="$(cargo metadata --format-version 1 --no-deps | /usr/bin/python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"

echo "==> cargo build ($PROFILE_DIR, flavor $FLAVOR) for iOS device + simulator"
for target in aarch64-apple-ios aarch64-apple-ios-sim; do
  cargo build -p "$CRATE" --lib --target "$target" $PROFILE_FLAG ${CARGO_FLAVOR_ARGS[@]+"${CARGO_FLAVOR_ARGS[@]}"}
done

# UniFFI 导出面两种 flavor 一致，绑定始终由宿主机默认 features 生成。
"$SCRIPT_DIR/build-bindings.sh"

echo "==> xcframework"
rm -f "$ARTIFACTS/flavor" # 构建中途失败不留下与产物不符的标记
rm -rf "$XCFRAMEWORK"
xcodebuild -create-xcframework \
  -library "$TARGET_DIR/aarch64-apple-ios/$PROFILE_DIR/lib$CRATE.a" -headers "$ARTIFACTS/headers" \
  -library "$TARGET_DIR/aarch64-apple-ios-sim/$PROFILE_DIR/lib$CRATE.a" -headers "$ARTIFACTS/headers" \
  -output "$XCFRAMEWORK" >/dev/null

# flavor 标记：Xcode 构建阶段与打包脚本（testflight.sh / sideload.sh，含 --skip-core）据此发现装错的核心。
printf '%s\n' "$FLAVOR" > "$ARTIFACTS/flavor"
echo "==> done: $XCFRAMEWORK ($PROFILE_DIR, flavor $FLAVOR)"

[ "$RUN_APP" = 1 ] || exit 0

# ── 构建 App 并刷新到模拟器：优先用已启动的，没有则启动一台 iPhone ──
# 不带 -derivedDataPath：与 Xcode 共用同一份 DerivedData，之后在 Xcode 里增量构建不会重来。
UDID="$(xcrun simctl list devices available -j | /usr/bin/python3 -c '
import json, sys
devices = [d for runtime, found in json.load(sys.stdin)["devices"].items() if ".iOS-" in runtime for d in found]
booted = [d for d in devices if d.get("state") == "Booted"]
iphones = [d for d in devices if d["name"].startswith("iPhone")]
print(booted[0]["udid"] if booted else iphones[-1]["udid"] if iphones else "")')"
if [ -z "$UDID" ]; then
  echo "no available iPhone simulator; add one in Xcode > Settings > Components" >&2
  exit 1
fi
# -b：未启动则启动，并等到系统就绪；已启动时立即返回。
xcrun simctl bootstatus "$UDID" -b
# 显示设备画面：Xcode 27 起是 DeviceHub，之前是 Simulator。打不开窗口不影响安装。
open -a DeviceHub 2>/dev/null || open -a Simulator 2>/dev/null \
  || echo "warning: cannot open DeviceHub or Simulator; the simulator runs without a window" >&2
CONFIG="Debug"
[ "$PROFILE_DIR" = "release" ] && CONFIG="Release"

echo "==> xcodebuild FluxDown ($CONFIG) for simulator $UDID"
cd "$IOS_ROOT"
xcodebuild build -quiet -project FluxDown.xcodeproj -scheme FluxDown -configuration "$CONFIG" \
  -destination "id=$UDID" ${XCODE_FLAVOR_ARGS[@]+"${XCODE_FLAVOR_ARGS[@]}"}
SETTINGS="$(xcodebuild -showBuildSettings -project FluxDown.xcodeproj -scheme FluxDown -configuration "$CONFIG" \
  -destination "id=$UDID" ${XCODE_FLAVOR_ARGS[@]+"${XCODE_FLAVOR_ARGS[@]}"} 2>/dev/null)"
setting() { printf '%s\n' "$SETTINGS" | awk -F' = ' -v key="$1" '$1 ~ "^ +" key "$" { print $2; exit }'; }
APP="$(setting TARGET_BUILD_DIR)/$(setting WRAPPER_NAME)"
BUNDLE_ID="$(setting PRODUCT_BUNDLE_IDENTIFIER)"

echo "==> install + relaunch $BUNDLE_ID"
xcrun simctl terminate "$UDID" "$BUNDLE_ID" >/dev/null 2>&1 || true # 未在运行时 terminate 失败属正常
xcrun simctl install "$UDID" "$APP"
xcrun simctl launch "$UDID" "$BUNDLE_ID" >/dev/null
echo "==> launched on simulator"
