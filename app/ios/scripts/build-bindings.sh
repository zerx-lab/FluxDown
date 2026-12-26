#!/usr/bin/env bash
# 由 Rust 源码（crate `fluxdown_mobile`）生成 Swift 绑定与 C 头，不编译 iOS 静态库。
# typecheck.sh 只需要这一步；要构建应用请用 build-core.sh（它会先调本脚本）。
#
# 用法：app/ios/scripts/build-bindings.sh
# 产物（不入库）：
#   CoreBindings/Sources/CoreBindings/fluxdown_mobile.swift
#   CoreBindings/Artifacts/headers/{fluxdown_mobileFFI.h,module.modulemap}
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/path.sh"
KIT="$(cd "$SCRIPT_DIR/../CoreBindings" && pwd)"
CRATE="fluxdown_mobile"

cd "$SCRIPT_DIR/../../.."
echo "==> uniffi-bindgen (swift)"
# 从宿主机 debug 库的 proc-macro 元数据生成：同一份源码校验和一致，release 库会 strip 掉元数据。
cargo build -p "$CRATE" --lib
TARGET_DIR="$(cargo metadata --format-version 1 --no-deps | /usr/bin/python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
GEN_DIR="$(mktemp -d)"
trap 'rm -rf "$GEN_DIR"' EXIT
cargo run -q -p "$CRATE" --features bindgen --bin uniffi-bindgen -- \
  generate --library "$TARGET_DIR/debug/lib$CRATE.dylib" --language swift --no-format --out-dir "$GEN_DIR"

# 内容没变就不动文件，Xcode 不必重编绑定。
place() {
  [ -f "$2" ] && cmp -s "$1" "$2" && return
  mkdir -p "$(dirname "$2")"
  mv "$1" "$2"
}
place "$GEN_DIR/${CRATE}FFI.h" "$KIT/Artifacts/headers/${CRATE}FFI.h"
place "$GEN_DIR/${CRATE}FFI.modulemap" "$KIT/Artifacts/headers/module.modulemap"
place "$GEN_DIR/$CRATE.swift" "$KIT/Sources/CoreBindings/$CRATE.swift"
