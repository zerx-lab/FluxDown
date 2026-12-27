# 由同目录脚本 source：Xcode 与 IDE 启动的 shell 不带 cargo、bun、nsh 的安装目录。
export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$HOME/.bun/bin:$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"
