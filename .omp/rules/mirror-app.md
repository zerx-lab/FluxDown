---
description: NSH 移动端（app/）的桥接契约、事件流、两端外壳规则、与电脑端一致的设置分类，以及它直接引用的 web/src 纯模块
condition: '[\s\S]'
scope: "tool:edit, tool:write"
globs:
  - '**/app/CONTRACT.md'
  - '**/app/src/{bridge,shared}/**'
  - '**/app/src/shell/registry.ts'
  - '**/app/src/features/settings/**'
  - '**/app/src/features/p2p/settings/**'
  - '**/crates/settings/src/view.rs'
  - '**/crates/settings/src/sections/*.rs'
  - '**/app/src/features/task/failure.ts'
  - '**/app/src/features/newtask/linksIn.ts'
  - '**/app/src/features/*/__tests__/*.json'
  - '**/app/android/{app,core,bridge}/src/main/java/**'
  - '**/app/ios/FluxDown/**'
  - '**/app/ios/ShellKit/Sources/**'
  - '**/native/mobile/src/{wire,session,error}.rs'
  - '**/web/src/lib/**'
  - '**/web/src/pages/downloads/{model,dialogs,detail,table}/**'
  - '**/web/src/pages/{rss,webhooks}/**'
  - '**/web/src/pages/settings/sections/account/**'
  - '**/fluxDown/background/resource-policy.ts'
  - '**/fluxDown/utils/{resource-types,hls-playlist}.ts'
  - '**/fluxDown/page/**'
interruptMode: never
---

你正在改动 NSH 移动端（`app/`）的契约面，或它直接引用的 Web 模块。标题是事实源一侧，「→」后必须同回合同步。其他 `mirror-*` 规则里的 `mobile/Android`、`mobile/FluxDown` 是旧工程；`app/` 按本规则走，不照那些条目再抄一份。

## `app/CONTRACT.md`（外壳调用、事件、错误码）

→ TSX `app/src/bridge/{types,native}.ts` 与假主机 `bridge/fake/` ↔ Android `app/android/app/.../<域>/*Domain.kt` ↔ iOS `app/ios/FluxDown/Domains/*Domain.swift`。先改契约，再改这几处。错误 JSON 的形状：`bridge/error.ts` ↔ Android `core/.../bridge/BridgeErrors.kt` ↔ iOS `ShellKit/BridgeFailure.swift`，协议的 `RpcErrorData` 原样透传，外壳不挑字段。

## `native/mobile/src/wire.rs` 的 `WireItem` 与 `session.rs` 里 `invoke` 的会话方法

→ `app/src/bridge/types.ts`、`app/src/store/projection.ts`、`app/src/bridge/fake/core.ts`。改了 UniFFI 导出面要重新生成绑定：iOS 跑 `app/ios/scripts/build-core.sh`（只要绑定时跑 `build-bindings.sh`），Android 由 Gradle 自动生成。

## 两端外壳各实现一份的规则（`app/CONTRACT.md` §3）

→ Android `app/android/core/src/main/java/com/fluxdown/core/` ↔ iOS `app/ios/ShellKit/Sources/ShellKit/`，两边单测用同一组用例：

|规则|Android|iOS|
|---|---|---|
|外部链接解析、合并、免打扰、按扩展名选设备|`capture/`|`CaptureRequest.swift`、`CapturePlan.swift`、`CaptureQueue.swift`|
|完成 / 失败 / 选择通知，重试期间静默，过时撤回|`store/`、`notify/`|`NotificationRules.swift`、`HostProjection.swift`|
|偏好键与默认值|`prefs/`|`DevicePrefs.swift`|
|诊断键名与日志脱敏|`diag/`|`DiagnosticReport.swift`、`LogBundle.swift`|

Kotlin / Swift 不实现界面规则；界面用到的算法只放 TSX。

## 界面与两端外壳各实现一份、共用一份用例的规则

外壳在界面没运行时也要用到它们（发通知、免打扰下载），所以各有一份实现。先改 JSON 用例，再改三处实现；三边的单测都直接读这份 JSON，不复制：

|规则|用例|界面|Android|iOS|
|---|---|---|---|---|
|失败原因归类（主机原文、`[net:…]`、`[插件]` 标签都不给用户看）|`features/task/__tests__/failure-cases.json`|`features/task/failure.ts`|`core/.../host/TaskFailure.kt`|`ShellKit/TaskFailureText.swift`|
|从一段文字里取链接（到哪个字符为止、一段几条；`confirm` 标出免打扰也要先确认的）|`features/newtask/__tests__/text-links.json`|`features/newtask/linksIn.ts`|`core/.../capture/ExternalDownload.kt`|`ShellKit/LinkScanner.swift`|

## 订阅源的提供方（`web/src/pages/rss/{provider,sourceForm}.ts`，移动端经 `app/src/shared/rss.ts` 直接引用）

→ 界面在 `app/src/features/plugins/feeds.tsx`，经 `registerFeedProvider` 接入订阅页；带「插件」字样的词条只能留在这里，写进 `features/rss` 会让商店版构建失败。规则改动仍须同步 PC `crates/rss/src/provider.rs`

## 插件界面的外壳部分（`app/CONTRACT.md` §3.13）

→ Android `core/.../plugins/{PluginRules,PluginStore}.kt` + `app/.../plugins/` ↔ iOS `FluxDown/{Core/PluginPackage,Domains/PluginDomain,Controls/PluginSurface}.swift`：路径校验、丢弃的文件名、4 MiB 上限、目录名哈希、能力过滤、「没画出内容的报错 1 秒后算致命」同规则；与 PC、Web 的契约见 `rule://mirror-plugins`

## 设置的分组、分类、次序与文案（`crates/settings/src/view.rs` 的 `build_pages` 与 `sections/*.rs`）
-> `app/src/shell/registry.ts` 的 `SETTINGS_GROUPS`，以及各域的 `registerSettingsPage`（`features/settings/{app,host,services}/index`、`features/p2p/settings.tsx`、`features/browser/library/register.ts`）的 `group` / `parent` / `order`。词条共用 `set*`，改电脑端文案即改移动端；一项设置换了分类，移动端同步移动，表见 `app/DESIGN.md` §9。`features/settings/**/keywords.test.ts` 与 `p2p/settings/__tests__/hostSwitch.test.ts` 核对搜索词与页面条目一一对应。

## `web/src` 的纯模块

→ `app/src/shared/*` 直接转出，不另写一份，所以改 Web 一侧就是改移动端：

- 被转出的文件不得引入 React、DOM 或浏览器全局（NSH 没有），类型从 `lib/rpc/protocol` 导入，不从 `lib/rpc` 导入。
- 改名、改签名或改行为后，除 Web 自己的测试外，在 `app/` 跑 `nsh check` 与用到它的 `nsh test <文件>`。
- 四端共用的新算法先放 `web/src`，再在 shared 加一行具名转出。

## `fluxDown/` 的嗅探模块

→ Android 内置浏览器：

- `background/resource-policy.ts` 的 `computeConfidence` 与 `utils/resource-types.ts` 由 `app/src/shared/sniffing.ts` 转出，决定资源列表里哪些收进「其他」。它们及其依赖不得引入 `browser.*` 或 DOM；改阈值后在 `app/` 跑 `features/browser` 的资源测试。
- 同一文件的签名参数名单（只有签名或有效期不同的地址算一项）：`app/src/features/browser/media/family.ts` 的 `SIGNATURE_PARAM` ↔ Android `core/.../browser/PageResources.kt`。
- `page/{hooks,dom-scan,media-tracker}.ts`、`rules/engine.ts` 与规则快照由 `app/scripts/build-sniffer.ts` 打成网页脚本 `sniffer.js` 注入。它们只能用网页自己的 API（没有 `browser.*`），与扩展后台的消息格式变化时同步 `app/scripts/sniffer/` 与 Android `core/.../browser/PageReport.kt`。
- `background/page-scripts/{runtime-core,wire}.ts` 打成 `page-script.js`，`{bridge,ids,model}.ts` 经 `app/src/shared/pageScripts.ts` 转出：`fluxdown` 对象、校验、大小与限流两处同一份，改动后跑 `bun test app/scripts/sniffer` 与 `app` 的 `features/browser/scripts` 测试。匹配网站由手机自己判断（`app/scripts/sniffer/match-pattern.ts`），语义以 Chrome match pattern 为准。
- `rules/{validate,apply}.ts` 经 `app/src/shared/sniffRules.ts` 转出，规则合并、吊销与防回滚两处同一份。
