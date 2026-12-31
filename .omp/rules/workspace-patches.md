---
description: 根 Cargo.toml 的 GPUI / gpui-kit / quickjs-jit 版本对齐、[patch.crates-io]（librqbit 系）与 release profile 的编译期陷阱
condition: '[\s\S]'
scope: "tool:edit, tool:write"
globs:
  - '**/Cargo.toml'
  - '**/Cargo.lock'
  - '**/third_party/**'
interruptMode: never
---

你正在改 Cargo 清单 / 锁文件 / 第三方补丁。以下补丁与配置牵一发动全身，升级或删改前逐条核对：

- **QuickJS = Longbridge `quickjs-jit`**：gpui-shell 依赖 crates.io `quickjs-jit`（rquickjs API，`=` 精确版本）；engine 以 `rquickjs = { package = "quickjs-jit", … }` 引用同一版本，全工作区一份 VM。升级 gpui-kit 时 engine 的 `quickjs-jit` 跟到 gpui-shell 的同一版本，并重跑 `cargo nextest run -p fluxdown_engine --features plugins,components plugin`。engine 侧禁止叠加 `rust-alloc`/`allocator`（会让 `set_memory_limit` 静默失效）；必带 `parallel`（`AsyncRuntime`/`AsyncContext` 的 Send/Sync 依赖它）。gpui-shell 的 LLRT crypto 对 `rsa` 预发布版敏感，`Cargo.lock` 中 `rsa` / `pkcs1` 须与 gpui-kit 该发布版锁文件同版本（`cargo update -p rsa --precise …`）。
- **NSH 与 gpui-shell 锁定的 `quickjs-jit` 版本必须一致**，否则同进程启动失败（两边都是 `=` 精确版本；上游 gpui-kit 发布版落后时，从其 main 摘取升级提交到 fork）。桌面端与引擎侧 crate 在同一次 cargo 调用里构建，feature 会合并（引擎给 `quickjs-jit` 开 `parallel`，需要 `nsh-js` ≥0.12.0）。
- **syntect 正则后端会合并成 onig**：`nsh-base` 的 `highlight` 给 syntect 开 `regex-onig`，其 `ParseState` 不是 `Send`；gpui-component 1.2.0 起在后台线程分片高亮，因此编译不过。fork 提交「highlighter: Parse syntect slices on the foreground」改为在前台按 4ms 分片解析。升级 gpui-kit 时先去掉该提交试编译，上游修好再丢弃。
- **GPUI 核心 = gpui-fast（crates.io 发布版）**：`gpui` / `gpui_platform` 以 `package = "gpui-fast{,-platform}"` 引用。`gpui-base`、`gpui-component`、`gpui-kit-assets` 与 `gpui-shell` 取同一发布版，全部关闭默认 feature 并开启 `gpui-fast`，避免同时启用默认的 `gpui-pre` 后端。升级时 gpui-fast 照抄该 gpui-kit 发布 tag 的 `Cargo.toml` 中 `gpui-fast` 版本。只认已发布的 release，不钉 main commit。gpui-shell 版本变化（含补丁版）会改变插件桌面类型目录：同回合重跑 `cargo run -p fluxdown_ui_plugin_ui --example gen_plugin_typings -- packages/plugin-sdk/types/desktop.d.ts`，否则 CI「plugin desktop typings drift」失败。渲染语义见 `.omp/knowledge/clients.md`「GPUI 核心 = gpui-fast」。
- **gpui-kit 补丁 = git fork 提交**：`gpui-base` / `gpui-component` / `gpui-component-macros` / `gpui-kit-assets` / `gpui-shell` / `gpui-fps` 在 `[patch.crates-io]` 指向 `zerx-lab/gpui-kit` 分支 `fluxdown/v<版本>` 的同一 `rev`(上游 tag + 每个补丁一个提交;fork 内路径依赖会解析到同一 git 源,所以用到的 Kit 包必须同 rev,否则同名包出现两份)。升级:在新 tag 上建 `fluxdown/v<新版本>`、cherry-pick 仍需要的提交(上游已合入的丢弃)、推送后改 `rev` 并 `cargo fetch`。fork 分支被 `Cargo.lock` 引用,不得删除或强推。tag 祖先不在 fork main 时,先 `gh api -X POST repos/zerx-lab/gpui-kit/git/refs` 以 tag 提交建分支再推(OAuth 无 `workflow` 权限不能推新的 workflow 文件)。按页滚轮换算自 1.1.0 起已上游化。
- **其余补丁副本 = crates.io 原样 + `third_party/patches/<crate>/*.patch`**(gpui-fast-windows / -macos、nix、quickjs-jit-runtime;gpui-fast 发布时把仓库包名 `gpui_platform_*` 改成 `gpui-fast-*`,git 依赖拿不到发布名,只能用副本)。副本在根 `.gitattributes` 标 `-diff linguist-generated`:diff 只看补丁文件;新增 / 移除补丁副本时同步该列表。CI 用 `python3 scripts/vendor-patches.py check <crate>` 逐字节比对。修改副本后执行 `refresh <crate>`（更新最后一个补丁）或 `refresh <crate> --new NNNN-name "标题"`；升级用 `sync <crate> <新版本>`，冲突按提示解决后 `continue <工作目录>`。Windows 浮动窗口单次抬升在 `gpui-fast-windows`（Shell 原生拖拽、按页滚轮输入单位与 `ScrollDelta::Pages` 已随 0.1.23 上游化）。上游发布对应修复后移除补丁。
- **iOS 依赖 `third_party/librqbit-dualstack-sockets`**：上游 0.7.0 在 iOS 上不编译（Apple 平台只放行 macOS 的按索引绑定）。删除补丁前先确认上游已修，并重跑 `mobile/FluxDown/scripts/build-core.sh`。
- **`libc` 钉 `=0.2.192`（`native/engine/Cargo.toml` 与 `native/daemon/Cargo.toml` 两处同版本，全工作区经此统一）**：引擎 `disk_space.rs` 直接用 `libc::statfs`。此前钉 0.2.189（0.2.190 起 Apple 路由 / in6 符号收窄到仅 macOS，当时 iOS 目标上依赖这些符号的传递依赖编译失败）；引入 NSH 后 `nsh-js` 要求 `getrandom >= 0.4.4`，后者要求 `libc >= 0.2.190`（cargo 解析计入全部目标平台），不能退回。当前依赖图在 0.2.192 下 iOS full / store 均通过 `cargo check`。不要随手 `cargo update`；升降前过 CI `ios-core`（`cargo check -p fluxdown_mobile --lib --target aarch64-apple-ios`，含 `--no-default-features`）。
- **`profile.release` 不设 `panic="abort"`**：`download_manager` 靠 `catch_unwind` 恢复 task panic。
- 新增 crate / path 依赖 / `[patch]` 路径后跑 `python3 .github/scripts/check_ci_paths.py`。
