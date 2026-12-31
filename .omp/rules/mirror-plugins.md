---
description: 插件 manifest / 视图协议 / 贡献点授权 / 市场排序 / 嗅探规则层 / 页面脚本 / 扩展规则改动须同步 SDK、Web、扩展与外部仓
condition: '[\s\S]'
scope: "tool:edit, tool:write"
globs:
  - '**/native/engine/src/plugin/**'
  - '**/packages/plugin-sdk/**'
  - '**/native/protocol/src/plugin_view/**'
  - '**/native/protocol/src/version.rs'
  - '**/native/engine-protocol/src/**'
  - '**/native/protocol/tests/fixtures/plugin_view_apply.json'
  - '**/web/src/lib/rpc/protocol/{pluginView,plugin}.ts'
  - '**/crates/plugin_ui/src/**'
  - '**/packages/plugin-ui/**'
  - '**/web/src/pages/plugins/**'
  - '**/app/src/features/plugins/**'
  - '**/app/src/shared/plugin*.ts'
  - '**/app/android/**/plugins/**'
  - '**/app/ios/**/Plugin*.swift'
  - '**/crates/extensions/src/market.rs'
  - '**/crates/extensions/tests/fixtures/**'
  - '**/web/src/pages/settings/sections/extensions/**'
  - '**/native/agent/src/nmh.rs'
  - '**/fluxDown/rules/**'
  - '**/fluxDown/background/{host,rule-sync,rules-store}.ts'
  - '**/scripts/sniff-rules/**'
  - '**/native/agent/src/sniff_rules/**'
  - '**/fluxDown/background/page-scripts/**'
  - '**/fluxDown/utils/nmh-dedicated.ts'
  - '**/website-v2/src/content/docs/*/plugins/**'
interruptMode: never
---

你正在改动插件系统与扩展规则的一侧。下列条目里，标题是事实源一侧、「→」后是必须同回合同步的镜像端：改任一侧都要把另一侧过一遍；有共享夹具的先改夹具用例，再改两侧实现，两侧测试都要跑（`/verify` 第 3 步）。只改了一侧就交付 = 不完整。

## 插件 manifest 规则（`native/engine/src/plugin/manifest.rs`：`main` / `contributes` / 权限 / `risk()` / `network_hosts()` / sniffRules 内容）与安装限制（`install.rs` / `market.rs`）

→ 先改跨实现夹具 `native/engine/src/plugin/fixtures/manifest_cases.json`；SDK `packages/plugin-sdk/src/manifest.ts` 逐条对齐（`manifest.test.ts` 共用夹具；包内容检查只加在 `validatePackage`、审核摘要只加在 `reviewOf`），发布 SDK（`plugin-sdk-v*` tag）后插件索引仓 `sync-validator` 工作流自动同步 `vendor/fluxdown-plugin-manifest.mjs`（索引仓禁止手改，CI 校验与 npm 发布物逐字节一致）；官网 `website-v2/src/content/docs/{en,zh}/plugins/{manifest,permissions}.md`

## 插件版本门槛与市场选版（`native/protocol/src/version.rs`：三段比较、`UNRELEASED_APP_VERSION` 放行、取装得上的最新版）

→ 引擎同值实现 `native/engine/src/plugin/semver.rs`（引擎不依赖 protocol，由 `native/engine-protocol` 的对照测试锁住）↔ Web `web/src/pages/settings/sections/extensions/logic.ts::supportsMinAppVersion`；GPUI `crates/extensions/src/market.rs`、agent 云同步与专属插件目录直接用 protocol 实现；官网 `plugins/manifest.md` 的 `minAppVersion` 一节

## 插件视图协议（`native/protocol/src/plugin_view/`：`normalize_view` / `diff_view` / `apply_view_ops`；节点表 `plugin_view_schema.json`、色调 `plugin_view_tones.json`）

→ Web `web/src/lib/rpc/protocol/pluginView.ts::applyViewOps` 与 Rust 共用 `native/protocol/tests/fixtures/plugin_view_apply.json`；渲染只有一份 `packages/plugin-ui/src/portable/`（色调表 `tones.ts` 由测试对照 JSON），改后重跑 `bun packages/plugin-ui/scripts/build-desktop.ts` 更新 PC 内置产物；SDK `bun run gen` 重新生成 `src/types/view.d.ts`（CI `gen:check` 守漂移）；宿主 JS API（`quickjs_host.rs::HOST_PRELUDE`）↔ SDK `src/types/flux.d.ts`；桌面 `fluxdown` 模块 ↔ `cargo run -p fluxdown_ui_plugin_ui --example gen_plugin_typings` → `packages/plugin-sdk/types/desktop.d.ts`

## 插件界面宿主契约（`packages/plugin-ui/src/protocol.ts`：参数、事件、`fluxdown.*` / `portable.*` 调用）

→ PC `crates/plugin_ui/src/nsh/{calls,mod}.rs` ↔ Web `web/src/pages/plugins/nsh/{bridge,capabilities}.ts`（手机经 `app/src/shared/pluginView.ts` 直接引用）：权限检查、跳转目标、外部链接协议、能力授予（如 `audio`）、审计动作名三端同规则；新增调用名要同时加进 Android `app/plugins/PluginComponent.kt` 与 iOS `Controls/PluginSurface.swift` 的已知名单，否则手机上直接被拒；两端外壳的包校验（路径、丢弃的文件名、能力过滤）逐条相同，见 `app/CONTRACT.md` §3.13；应用侧 `packages/plugin-ui/src/app/`（随 SDK 以 `fluxdown-plugin-sdk/nsh` 发布）与兼容层 `src/gpui/fluxdown.ts`。NSH 版本四处同步：根 `Cargo.toml` 的 `nsh-*`、`app/scripts/fetch-sdk.ts`、`.github/actions/setup-nsh`、`docker/server.Dockerfile`。根 `Cargo.toml` 升级时，`nsh-js` 锁定的 `quickjs-jit` 版本要与 gpui-kit fork、引擎、`third_party/quickjs-jit-runtime` 对齐（见 `rule://workspace-patches`）

## 插件脚本抛出的原因（`native/daemon/src/plugin_host_rpc.rs::host_error`：错误码 `invalidArgument` + `pluginDetail.scriptError`；超时、内存超限是 `internal`，不算脚本抛出）

-> 只有前者把原文显示给用户：Web 与移动端 `web/src/lib/rpc/error.ts` 的 `RpcError.scriptMessage`、GPUI `crates/extensions/src/lib.rs::error_text` 与 `crates/app/src/plugin_contributions.rs::command_failed`、SDK `packages/plugin-ui/src/app/index.tsx::scriptError`

## GPUI Shell 兼容层（升级 gpui-shell 时）

→ 重跑 `cargo run -p fluxdown_ui_plugin_ui --example gen_gpui_styles` 与 `packages/plugin-ui/scripts/gen-surface.ts`、`gen-icons.ts`，`nsh test tests/gpui/surface.test.tsx` 列出的新接口在 `src/gpui/components/` 实现，做不到的登记进该组 `support.ts`

## 插件贡献点与授权判定（`crates/plugin_ui/src/contrib.rs::Contributions::from_plugins`、`crates/extensions/src/market.rs::{risk_of, consent_matches, consent_flow}`）

→ Web `web/src/pages/plugins/contributions.ts`（同纳入条件、活动栏 id `plugin:<identity>:<view>` 同 GPUI 并进 `chromeCatalog.ts`）+ `web/src/pages/settings/sections/extensions/logic.ts::{riskOf, consentMatches, postInstallConsent}`，Rust 与 TS 共用 `crates/extensions/tests/fixtures/consent_cases.json`；引擎 `PluginManifest::risk()` 是同一规则的服务端事实源

## 插件市场排序 / 收藏筛选（`crates/extensions/src/market.rs::{MarketSort, arrange_market}`；收藏数据经 agent `agent.pluginFavorite.{list,set}` 读写 FluxCloud `/api/v1/plugins/favorites*`）

→ `web/src/pages/settings/sections/extensions/logic.ts::arrangeMarket` 逐条对齐，Rust 与 TS 共用 `crates/extensions/tests/fixtures/market_sort_cases.json`（改规则先改用例）；DTO `PluginFavorites*` ↔ `web/src/lib/rpc/protocol/agent.ts`

## 私有扩展商店（FluxCloud `/api/v1/private-plugins*`；`native/protocol` 的 `agent.privatePlugin.{list,install}` / `daemon.plugin.{installPrivate,revokePrivate}`、`MarketEntryDto.{channel,expiresAt}`、`PluginDto.source`、`PrivatePlugin*Dto`；设计稿 `docs/private-plugin-store-design.md`）

→ `web/src/lib/rpc/protocol/{agent,plugin,method}.ts` + `methods/agent.ts::privatePlugin` 手写镜像；GPUI `crates/extensions/src/{controller,market}.rs`、`pages/plugins.rs`（「专属插件」分区）↔ Web `web/src/pages/settings/sections/extensions/{PrivateSection,MarketSection,logic}.tsx|ts` 同一行为：未登录 = 登录提示、已登录无条目 = 整区隐藏、加载 / 错误 = 标题 + 条 + 重试；安装 / 更新走与公开市场同一套 consent（`consent_cases.json`），区别只在调用 `agent.privatePlugin.install`；`source === "private"` 的已装插件不得显示 / 使用公开市场的更新、撤回信息（`market_action` / `installed_version_yanked` ↔ `logic.ts` 对应函数，两侧测试同步）。引擎侧来源标记 `plugin.<identity>.source = private`（`PluginManager::{install_private_checked,is_private_source,apply_private_revocations}`、`market::install_private_package`）：`MarketClient::install_entry` 拒绝私有来源、`apply_market_revocations` 跳过私有来源；`daemon.plugin.{installPrivate,revokePrivate}` 为 agent 专用（Gateway `internal_daemon_method` 拒绝透传）；`revokePrivate` 的可选 `scope`（`PluginRevokePrivateParams.scope`，缺省 = 旧云端 = 只增不清）对应云端 `GET /private-plugins` 的 `scope`，仅在 agent ↔ daemon 之间流动，Web TS 镜像无需同步；下载票据路径由 `fluxdown_logfile::SANITIZE_PATTERNS` 脱敏

## 插件作者反馈（`website-v2/src/pages/api/feedback.ts`、`website-v2/src/lib/plugin-feedback.ts`）

→ GPUI `crates/extensions/src/components/plugin_feedback.rs` / `crates/app/src/agent_client.rs` ↔ Web `web/src/pages/settings/sections/extensions/PluginFeedbackDialog.tsx` ↔ Android `PluginFeedbackSheet.kt` / `PluginFeedbackApi.kt` ↔ iOS `PluginFeedbackSheet.swift` / `PluginFeedbackHTTP.swift`。同步预查询披露（打开时 GET 发送插件标识；GPUI 不使用应用内代理设置）、公开提交与 409 重新确认、不可用时的通用反馈回退、标题和描述限制以及默认不附带诊断。移动端连接远端主机时不得将手机平台作为插件宿主平台上报。主动提交的反馈不属于后台遥测；部署变量 `PLUGIN_FEEDBACK_APP_ID`、`PLUGIN_FEEDBACK_PRIVATE_KEY_BASE64` 见 `website-v2/README.md`。

## 插件嗅探规则层（`native/engine/src/plugin/sniff_pack.rs`：id 改写、sequence 只增、`epoch` 随序号持久化并在数据库重置后改变、聚合体积 ≤ 512 KiB、规则文件按 mtime 缓存；agent `nmh.rs` 的 `sniff_rules.{plugin,pluginSequence,pluginEpoch,deferred}` / `capabilities.{pluginRulesSequence,pluginRulesEpoch}`，`have.pluginEpoch` 与 daemon 不同则无视 `have.plugin`，应答超 900 KiB 时后面的文档置 null 并列入 `deferred`；`PluginSniffRulesDto` 同步 `web/src/lib/rpc/protocol/plugin.ts`）

→ 扩展 `fluxDown/rules/{schema,validate}.ts`（`plugin` 层：`TIER_RANK` local < official < plugin < community < builtin、community 全部限制 + 禁 request headers）与 `background/{host,rule-sync,rules-store}.ts`（同 epoch 内低序号视为回滚拒收、epoch 变化整体替换 / 清空 plugin 层、`deferred` 补取；`ruleSyncEnabled` 关闭时只发 `pluginOnly` 请求）

## 插件页面脚本（`native/engine/src/plugin/page_scripts.rs`：门槛同嗅探规则层、索引含每条 sha256、`plugin.page_scripts.{sequence,hash,epoch}`；agent `nmh.rs` 的 `page_scripts` / `page_script_source` / `plugin_invoke` 与 `capabilities.{pageScriptsSequence,pageScriptsEpoch}`；`PluginPageScript*Dto`）

→ 扩展 `fluxDown/background/page-scripts/*`（注册模型：每插件 `worldId` = `fd.<identity 的 @ 换成 .>`、isolated 为「启动数据 + `page-script-runtime.js` + 源码」三段、main 无桥；令牌认证来源插件）与运行时 `background/page-scripts/runtime-core.ts` 的 `fluxdown` 桥 ↔ SDK `packages/plugin-sdk/types/page.d.ts` ↔ 官网 `plugins/page-scripts-guide.md`（en/zh）逐项一致，桥能力只加不改；`plugin_invoke` 必须走每插件专用 NMH 端口（`utils/nmh-dedicated.ts`；中继与 agent 连接都是一问一答串行）

## 扩展规则校验 / 求值（`fluxDown/rules/{schema,validate,engine,glob,url}.ts` 与 `builtin.json`；社区规则产出地址 / mirror 站点范围约束）与云端审核检查器（`scripts/sniff-rules/cloud-checker.ts`）

→ FluxCloud 内嵌检查器 `server/crates/server/assets/sniff-rules/checker.js`：改动扩展规则源（含 `builtin.json` 与 `official.json` 快照，`seed` 之后同样要重跑）或检查器入口后 `bun scripts/sniff-rules/sync-cloud.ts checker --cloud <FluxCloud 仓库>` 重新生成并随 FluxCloud 发布（`--check` 校验漂移；FluxCloud 无 CI，交付前手动跑），否则云端自动审核与扩展判定不一致。检查器 op（`info` / `review` / `pack`）与检查码 ↔ FluxCloud `sniff_checker.rs`（QuickJS 宿主，注入 `URL`；无 DOM，选择器只做括号 / 引号配平检查，浏览器端 `validatePack` 仍可能剔除单条）/ `sniff_rules/` ↔ 扩展分享对话框按同一组 code 本地化。站点专属规则只进 FluxCloud 后台「嗅探规则 → 官方规则」；官方包发布后 `sync-cloud.ts seed` 刷新扩展快照 `fluxDown/rules/official.json`（勿手改）。社区 id `community.<作者命名空间>.<本地名>` 由 FluxCloud 分配。
