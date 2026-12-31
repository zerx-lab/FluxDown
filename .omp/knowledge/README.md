# FluxDown internals · 索引 · 架构图 · 目录树

> 本文件收录 `.omp/RULES.md` 的决定细则与 `AGENTS.md` 的架构附录。用户决定以明确指令为准，代码现状不能自动撤销决定。
> 路径以 `FluxDown/` 为根（cwd=工作区根时前置 `FluxDown/`）。事实层以源码为准，文档给坐标。

---

## 产品定位

> **"Downloads, Supercharged."**（下载，全面加速。）

- **本地优先**：基础下载无需账号。匿名部署事件、BT 防吸血证据和 CDN 加速网络各有独立开关与数据边界，见 `AGENTS.md` §4。
- **平台矩阵**: Windows / macOS / Linux 桌面 = **GPUI**；Android = `mobile/Android`（Kotlin / Compose），iOS = `mobile/FluxDown`（SwiftUI），两端经 `native/mobile` 连接共享核心；headless = `fluxdown-agent --server` + `fluxdownd`（Docker/群晖/QNAP/OpenWrt/Unraid/CasaOS）；另有 CLI（`fluxdown`）、浏览器扩展、用户脚本。
- **可选云能力（FluxCloud）**: 登录账号后跨设备**配置同步**由 agent 承担，各客户端通过 agent 使用（见 `clients.md`）；下载本身永远本地，账号非必需。
- **版本来源**: Rust 发行物按 release tag 注入 `FLUXDOWN_APP_VERSION`，服务/GPUI 读 `fluxdown_protocol::APP_VERSION`；protocol 与引擎本地均回退 `CARGO_PKG_VERSION`，GPUI macOS 打包默认从 `cargo metadata` 的 `fluxdown_ui_app.version` 取值。详见 `ops.md`。

---

## 附录索引

| 文件 | 内容 |
|---|---|
| `README.md`（本文件） | 决定细则、架构全图、顶层目录树 |
| `desktop-notifications.md` | 桌面原生通知、开发包身份、激活与验证边界 |
| `engine.md` | 状态与数据模型、DB 表与字段语义、6 协议、引擎子系统、插件系统、受管组件 |
| `live-recording.md` | 直播录制设计：三协议、控制权、恢复与跨端验收 |
| `hosts-and-api.md` | HTTP API 路由组与鉴权、agent / cli / nmh / updater、headless server env 与路由 |
| `clients.md` | GPUI 桌面、原生 Android/iOS、旧数据与主题兼容、扩展、用户脚本、Web SPA、官网 |
| `ops.md` | 日志系统、发布与 CI、设计文档实现状态 |
| `extension-points.md` | 「要加 X 改哪里」全表 |
| `pitfalls.md` | 踩坑清单：按领域分节的已验证约束（现象 + 代码坐标 / 回归测试）；改某领域前先读对应小节 |

---

## 决定细则

`.omp/RULES.md` 的常驻摘要按下列主题定位。这里保留适用范围、例外和依据，领域附录记录实现。

### 客户端

UI 维护边界：PC 默认指 GPUI（`crates/*` 包 `fluxdown_ui_*` + `native/{agent,daemon,protocol}`）；headless Web SPA `web/` 同走 agent `/rpc`。移动端为 `mobile/Android` 与 `mobile/FluxDown`，经 `native/mobile` 的 UniFFI 共享核心。旧 Flutter 工程及 hub 已退役，不要求维护或恢复；共享 assets、当前客户端的旧数据/主题/升级兼容与官网旧主题编辑器保留。Android 正式发布沿用 `ANDROID_NATIVE_*` 原生签名，不能覆盖旧 Flutter APK。

移动端：用户 2026-12-24 决定用 NSH 重写，工程放 `app/`，界面用 TSX，核心仍是 `native/mobile`。界面与交互是全新设计（`app/DESIGN.md`），取代同日较早的「共用 iOS 设计」决定；`mobile/FluxDown` 与 `mobile/Android` 只作功能参考。Android 独有功能和交互必须保留。iOS 的玻璃效果必须是原生组件与原生交互（用户 2026-12-24 晚）：导航层用 NSH 提供的系统组件（`UINavigationBar`、`UITabBar`、`UIMenu`、page sheet、可交互的 `UIGlassEffect`），页面两端共用，分工见 `app/DESIGN.md` §2.5。插件部分在 Android 与 iOS 完整版实现（用户 2026-12-28 要求 SDK 一份代码全端适配）；iOS 商店版不含 P2P 与插件的约束不变。分层与桥接协议见 `app/CONTRACT.md`。切换发布前，`mobile/` 仍是线上版本，修复照常进行。Android 内置浏览器：用户 2026-12-24 决定做，排在页面重写之后，取代 #31 里「不做」的建议；决定只涉及 Android；用户 2026-12-26 要求任何内容都能下载，并能设为默认浏览器、有单独的桌面入口；方案见 `app/DESIGN.md` §16 与 `app/CONTRACT.md` §3.11。

### 下载侧栏

GPUI 下载页侧栏：「状态」文件夹（全部/下载中/已完成/做种中/失败/已暂停；「做种中」对齐 qBittorrent Seeding 过滤器，用户 2026-10-22 决定新增，做种任务同时计入「已完成」）仅「全部」内嵌分类子项，其余状态不显示分类或展开箭头（用户 2026-11-11 决定）；**不做独立的「分类」分区**（用户 2026-09-09 明确决定）；分类的新建/编辑走「全部」内分类子项的右键菜单。

### 下载源

大陆访客的官网下载与应用内更新优先走 CNB（`cnb.cool/zerx-lab/FluxDown` 的 Release 附件），缺文件或下载失败时回落 dl-cn（OSS），再到 GitHub；稳定版与 rc 发版后自动同步到 CNB（用户 2026-12-23 决定，取代「官网大陆走 dl-cn」）。非大陆访客仍走 GitHub。细则见 `ops.md` CNB 镜像条。

123 云盘直链只给 ≥ 0.6.0 的应用内更新（UA `fluxdown-agent|android/<版本>`，空 UA 不给），官网浏览器下载不走 123（用户 2026-10-25 决定）；大陆更新器先试 CNB，再试 123。

### 会员下载

会员下载豁免（用户 2026-11-29 决定）：FluxCloud 套餐能力 `downloadUnlimited` 为真的账号，官网下载与应用内更新不受 dl-cn 每 IP 配额 / 全站每日预算与 123 签发配额限制、也不计入；准入、更新清单资产限制与网段绑定照旧。细则见 `ops.md` 会员下载豁免条。

### BT 防吸血

BT 防吸血（用户 2026-10-31 决定）：允许把命中规则的 BT 对端违规证据上报 FluxCloud（遥测例外之一，另一项为 CDN 加速网络；独立开关、默认关、UI 显式同意、仅登录用户，不含文件名 / 路径 / 种子名，私有种子不报）；检测规则上线默认「仅观察」，用户逐条开启执行；私有种子默认不检测；云名单 = 现有社区数据（BTN-Collected-Rules，CC BY 4.0 署名，FluxCloud 定时同步）+ 自建证据共识名单（新条目须管理员批准）合成一份 ed25519 签名文档，客户端验签。落点见 `.omp/knowledge/ops.md` 防吸血条。

### 名字规则

BT 防吸血名字规则（用户 2026-11-12 决定）：按客户端名 / Peer ID 的规则是「默认仅观察」的唯一例外，默认直接执行，可封禁；迅雷做种时一律封、下载时只放行 0.0.1.9；本机规则随设置同步。伪造名字的交给云端 IP 名单，不做设备指纹。细则见 `ops.md` 防吸血条。

### 站点代理

站点代理规则（用户 2026-10-28 决定）：四种代理模式下都生效、首条命中；只有代理「跟随全局」的任务 / 订阅看规则；规则默认只存设备本地，用户可在同步范围里开启云同步，`custom` 出口地址中的账号密码不上云（用户 2026-11-30 决定）。插件请求（含开发模式插件、插件订阅、登录）同样遵循规则与 Auto 换路，解析与下载同出口（用户 2026-10-29 决定）。细则见 engine.md `proxy_rules.rs` 与 `plugin/call_egress.rs` 条。

### 插件国际化

插件国际化（用户 2026-11-15 决定）：客户端安装／加载不强制要求国际化；插件市场首次发布与版本更新必须满足国际化准入，已有版本不追溯。历史豁免按可信发布基线的 identity/version/contentHash 判定，不接受作者自报旧版本。

### 插件界面

插件界面（用户 2026-12-28 决定）：默认使用 NSH，取代 PC 与 Web 原先各自渲染的插件专用界面层；同一份 `bundle.js` 须在 PC、Web、Android 与 iOS 完整版直接可用，触屏与窄屏差异由 SDK 控件内部处理，不为手机另出包；旧版插件（可移植视图、GPUI Shell 桌面脚本）必须继续可用。兼容层以 gpui-shell 源码支持的接口为准，不以现有插件用到的为限；做不到的行为逐条登记，不静默忽略。实现见 `clients.md`「插件界面」。

### 内置浏览器

内置浏览器（用户 2026-12-31 决定）：移动端内置浏览器补齐浏览器扩展的能力（资源嗅探、云端与插件规则、批量抓取链接、视频下载按钮、插件页面脚本），范围只有 Android 完整版，iOS 不做。系统 WebView 不能装扩展，页面脚本因此获准作为「只经浏览器 `userScripts` API 执行」的唯一例外：用 `androidx.webkit` 的 `JavaScriptExecutionWorld` 每插件一个隔离环境注入，其余约束不变——每个插件首次启用须在这台手机上确认，不存源码副本，`fluxdown` 能力与扩展相同，不用 `eval`。系统 WebView 不支持隔离环境时不运行，不退回到网页自己的环境。

### 静默更新

静默自动更新（用户 2026-11-15 决定，#326）：默认关、设备本地显式开启；仅全部桌面窗口关闭、无下载 / 做种活动且无需提权时自动安装并重启后台服务，不主动开窗。Android 仍须系统确认，系统包授权不绕过。

### Windows 签名

2026-12-23：稳定版与 rc 的 Windows 产物都用 SignPath Foundation 证书签名，采用「GitHub `signpath-release` 环境人工审批 → 脚本调 SignPath API 批准」。SignPath 条款要求每次发布人工批准，用户知悉以 API 代点可能不被认可、证书可能被撤销，仍决定采用。人工审批不得移除，agent 不得代批。实现见 `ops.md` 构建矩阵，操作见 `release` skill。

### AI 助手

AI 助手对话（用户 2026-11-28 决定）：用户主动提问时发给 FluxCloud / 模型服务商的问题、图片与本机只读工具结果（任务名、`~` 路径、去凭据地址、脱敏设置 / 日志）不属于遥测，官网隐私政策披露；写入或连接用户指定地址 / 第三方的工具须确认，`fd_list_components` 这类查自有固定端点的只读工具免确认；MCP 工具不强制只读，由后台管理员负责；每次提问由当前客户端声明可用本机工具。

### CDN 加速

CDN 加速网络（用户 2026-11-30 决定，遥测红线第二个例外）：config `cdn_crowd_enabled` 默认开、设备本地、设置可关；直连 HTTPS（无代理、未忽略 TLS）下载上报 `(host, 节点 IP, connect_ms, 吞吐, ok, IP 来源标签, 路径角色 sys/node/hint)`（路径角色用户 2026-12-03 批准，供 FluxCloud 统计加速收益），不含 URL path/query/文件名/账号；查推荐节点会把域名发给 FluxCloud（未登录可查，上报须登录）；关闭即停采样 / 上报 / 查询并清空待上报数据；官网隐私政策 `#cdn-network` 披露。

### 社区加速

社区加速（FluxLink，用户 2026-12-29 决定）：
- 「加速我的下载」由 FluxCloud 按账号权益（会员 `p2pAcceleration`，或共享换取，换取倍率 `exchangePercent` 后台可调）决定，用户不能自行开关，首次使用也不弹说明；「帮助其他用户」默认关，按账号保存同意，换账号后默认关，不参加云同步。
- 只做直连，不部署中继。不知道用户的上行带宽，因此不按百分比限速：上传自动让路，另有默认总速 2 MB/s、每日 10 GB 的上限。
- 查询把公开下载的地址、大小与 ETag 发给 FluxCloud。私有地址、带凭据或疑似一次性的地址、经代理的下载不查询也不上报；上报的文件名取自源站地址，不用本机文件名。
- 贡献按 UTC+8 自然月统计，每月 1 日重新计，账户页显示本月与上月。
- 上传速度与每日上传量只由用户决定（可选不限），FluxCloud 不下发上限；它仍可设暂停条件、时段与会话数，以及多快才算「正在共享」。
- 社区数据与源站不一致时（含人工核验过的文件）丢弃社区数据、改从源站下完，并上报 FluxCloud；同一记录被足够多账号报告后自动冻结（`mismatchFreezeAccounts`，后台可调）。
- 用到社区的下载与每次对端连接都上报结果，用来改进调度；官网隐私政策 `#community` 已披露，改上报内容须同改它。
- 客户端暂不提供举报入口（用户 2026-12-31 决定）。
- 账户卡片与开启确认框只用简短的专业说明，不逐条列防御性解释（用户 2026-12-31 决定）；完整披露放隐私政策，卡片保留链接。状态「已启用 / 未启用」指账号有没有加速资格，不代表当前网络能否打洞。

实现见 `hosts-and-api.md` 社区加速条。

### 主题市场

主题市场（用户 2026-11-30 决定）：主题集中由 FluxCloud 管控，取代 GitHub 仓 `fluxdown-themes`（旧主题经后台一次性导入）；客户端分享先待审、管理员批准后才公开；浏览 / 安装免登录，分享须登录；本次客户端 UI 只做 GPUI。细则见 `clients.md` 云端主题市场条。

### 嗅探规则

嗅探规则云端管控（用户 2026-12-01 决定）：官方 / 社区规则与吊销列表统一由 FluxCloud 管理并经 HTTPS 下发（桌面端按 sequence 防回滚），GitHub 仓 `fluxdown-sniff-rules` 直接归档（不做镜像、不保留登记仓库 / Issue 通道）；用户从扩展本地规则经已登录桌面端分享，自动检查不过直接拒、通过后管理员批准才进社区包，管理员可下架 / 吊销并留审计；不设分类，按站点自动归组；云端检查器由扩展规则源码打包、FluxCloud 内嵌 QuickJS 执行。细则见 `ops.md` 嗅探规则条。

### 云同步

云同步 v2（用户 2026-11-30 决定，2026-12-04 修订）：凭据（密码、Cookie、Token、带令牌地址、签名密钥）默认不上云，换机后补填；集合（RSS / Webhook / 插件配置）可在同步范围里逐集合开启「同时同步凭据」（设备本地、默认关、开启前 UI 风险确认：明文存 FluxCloud），开启的设备上传、其他设备收到直接应用，关闭即清除云端副本；插件从其他设备同步时自动安装、跟随卸载（卸载保留云端配置），本机授权仍须本机确认；代理设置默认只在本机、用户可开启。细则见 `hosts-and-api.md` 配置同步 v2 条。

### Rust 安全

Rust 默认安全：`unsafe`（块 / fn / impl / extern / 属性）仅限经审查、std 与现有直接依赖无**语义等价**安全替代的平台边界；必须 cfg + SAFETY + 最小范围 + 健全的安全接口 + RAII/线程归属，禁止 unsafe Send/Sync。不得为去 unsafe 破坏预分配、并发写、大卷空间或错误语义；`native/{api,protocol,nmh,mobile}` 与 `scripts/desktop-dev` 的项目源码保持零 unsafe（宏展开/依赖另审：UniFFI 生成胶水为独立审计边界）。`native/daemon` 仅允许 `native/daemon/src/directory_check.rs` 在 Windows 用 `GetFileInformationByHandleEx(FileIdInfo)`（不支持的卷回退 `GetFileInformationByHandle`）核对已确认目录的身份，以及与 agent 共用的 `native/windows_acl.rs` 收紧私有文件权限；`crates/*` 唯一例外仍为 `crates/app/src/app_icon.rs` 的 macOS `setApplicationIconImage(Some)` 单个调用（用户 2026-10-30 决定）。细则见 `rule://no-unsafe-in-rust`。

---

## 设计约定

随功能合入的边界说明；除注明「用户决定」的条目外，都不是用户决定。调整时同步实现与文档。

### BT 子文件

[2026-12-20 维护者确认](https://github.com/zerx-lab/FluxDown/pull/1468#pullrequestreview-6428095750)：交互预选和共享目录投递共用同一设备上的免费规则，默认关闭，不同步。规则按最终后缀和最小 MiB 筛选，字幕例外不越过排除项。交互多文件可手选，零命中空选、取消暂停，不超时全选。BT 投递须显式启用且规则开启，单文件同样筛选；零命中或决定时规则失效、变化均记录拒绝，只有显式重试才重取规则。已确认的选择不随规则改变。RSS 仍全选，HTTP 的 `.torrent` 直链仍下载文件。升级前备份；旧引擎不理解待决状态，降级须停机还原备份。

### 目录投递

独立 macOS/Linux daemon 只读投递目录和固定输出目录由宿主环境授权，控制端不得新增路径。可信写者有主机内网访问能力。原件与 `.ready` SHA-256 各自原子改名发布，不删原件。监听正常时不轮询；监听或目录不可用时重试，间隔从 30 秒翻倍到 10 分钟，恢复或手动复扫后重新计。每个输出目标按完整 URL 或种子身份与建单同事务永久去重，失败单独重试。BT 规则及回退约束见「BT 子文件」。GPUI/Web 本地免费，不新增同步或遥测，移动宿主不启用。部署见 `website-v2/src/content/docs/zh/headless-server/setup.md`。

### 统一订阅

订阅扩展限 macOS 桌面及 Linux 服务端 Web，其余暂缓。粘贴地址自动识别，网页未发现订阅要说明原因；实际下载失败复用下载诊断。子目录递归用复选框，默认关闭。同一地址或种子不重复建任务；文件内容去重沿用普通下载已有的内容复用，不另建索引。新建远程目录时输入账号密码，连接测试可选，未测或失败也能保存；SFTP 首次及换钥须确认指纹后才发密码。导入导出放在订阅菜单，先预览、跳过重复项，不导出凭据或授权。分类复用设备规则，显式目录和授权输出不改写。

## 顶层架构

**一个引擎，多个宿主，多个客户端。** 所有下载逻辑集中在 `fluxdown_engine`（`native/engine`，零 UI/FFI 依赖），经引擎的 `EventSink` / `HostSelection` 与 API 层的 `ApiHost` 解耦：

| Trait | 定义位置 | 方向 | 职责 |
|---|---|---|---|
| `EventSink` | `engine/src/events.rs` | 引擎→宿主 | 进度/分段拆分/队列变化/组变化等事件推送 |
| `HostSelection` | `engine/src/selection.rs` | 引擎→宿主（请求决策） | HLS 画质 / BT 文件 / 插件 variant 选择 / 「文件已存在」询问（tristate：用户选/超时默认/无 selector 短路；`can_prompt()` 决定是否为询问让槽挂起） |
| `ApiHost` | `native/api/src/service.rs` | 客户端→引擎（HTTP 契约） | REST/aria2/MCP 的能力面；必需方法 + 可默认降级方法 |

```mermaid
flowchart TB
  subgraph clients[客户端]
    gpui[GPUI 桌面]
    mobile[原生 Android / iOS]
    ext[浏览器扩展 WXT]
    us[用户脚本 Tampermonkey]
    web[Web SPA React]
    cli[CLI fluxdown]
    aria[aria2/MCP 客户端]
  end
  api[fluxdown_api<br/>ApiHost 契约 + HTTP 面]
  nmh[fluxdown_nmh<br/>浏览器中继]
  agent[fluxdown-agent<br/>桌面 Gateway / headless --server]
  daemon[fluxdownd<br/>纯下载核心 actor]
  mobilecore[fluxdown_mobile<br/>UniFFI]
  eng[fluxdown_engine<br/>协议/分段/DB/队列/组/插件]
  gpui -->|/rpc| agent
  web -->|/rpc| agent
  ext --> nmh
  nmh -->|按用户隔离的 IPC| agent
  us --> api
  aria --> api
  api -->|AgentApiHost| agent
  agent -->|JSON-RPC| daemon
  daemon --> eng
  mobile -->|UniFFI| mobilecore
  mobilecore -->|进程内或远端| agent
  cli -->|A 模式 HTTP| api
  cli -->|B 模式 --local 内嵌| eng
```

**要点**：
- `fluxdown_api` 只依赖 `&dyn ApiHost`，不碰引擎——同一套 HTTP 面（脚本接管 + aria2 JSON-RPC（POST 与 WS）+ MCP + `/api/v1` 管理 + OpenAPI）可服务任意宿主。
- 生产链路：GPUI 桌面与 headless 共用 agent + daemon（`AgentApiHost` 将 HTTP 操作转发给 daemon；daemon 的 `actor.rs` 独占引擎）；原生 Android/iOS 经 `native/mobile` 复用进程内 agent + daemon 或远端 `/rpc`。宿主只驱动 `Engine::next` / `handle` / `stop`，不接管引擎内部通道。
- 客户端捕获汇入 agent 的同一捕获/确认队列：扩展经 NMH IPC，用户脚本经 `:17800/download`，桌面经 `/rpc` 提交；不是所有前端都经过 HTTP `/download`。
- **并发模型**: current_thread tokio actor 串行化写；每个下载 spawn 独立 task + CancellationToken；插件 resolve 永不阻塞 actor（off-actor spawn + 通道回流）。

### 桌面与 headless 本机服务边界（已用于发行链路）

```mermaid
flowchart TB
  subgraph ui[官方与第三方客户端]
    gpui[GPUI Desktop]
    web[React Web SPA]
    third[第三方客户端]
  end
  agent[fluxdown-agent<br/>账户/同步/设备/UI Gateway]
  daemon[fluxdownd<br/>纯下载管理核心]
  protocol[fluxdown_protocol<br/>传输无关 wire / 版本握手]
  cloud[FluxCloud]
  engine[fluxdown_engine]
  gpui --> agent
  web --> agent
  third --> agent
  third -. 纯下载客户端可直连 .-> daemon
  agent -->|JSON-RPC| daemon
  agent --> cloud
  daemon --> engine
  protocol -. shared contract .-> agent
  protocol -. shared contract .-> daemon
  protocol -. shared contract .-> ui
```

- `native/daemon` 是 aria2c 式纯下载核心：下载任务、下载设置、RSS、插件和下载事件归它；账户与云同步永不进入该边界。
- `native/agent` 是可选但常驻的官方客户端后端：独占 FluxCloud Token、配置同步、设备协同和远程任务状态机；官方 UI 默认只连接 agent。
- `native/protocol` 是 daemon、agent 与 GPUI / React Web SPA 等客户端共享的 wire 层，服务角色、握手、JSON-RPC 方法/事件与 DTO 都以实际协议目录为准，不为 UI 建立第二套 DTO。
- `native/link`（`fluxdown_link`）是局域网直连（L1）协议本体：身份、配对（SAS）、mDNS 发现、直连传输、地址解析（`http(s)://host[:port][/base]`），持久化经 `LinkStorage` trait 注入，agent 使用自身状态文件。不依赖引擎、数据库或 UI。
- 当前发行路径：PC = GPUI → agent + daemon，headless / NAS 同用 agent + daemon；原生移动端经 `native/mobile` 复用同一服务边界。Android 正式发布用 `ANDROID_NATIVE_*` 签名，不能覆盖旧 Flutter APK；共享 assets 与当前客户端的旧数据/主题兼容保留。

---

## 仓库结构（顶层坐标）

```
FluxDown/
├── mobile/
│   ├── Android/       Kotlin / Compose 原生 Android（Flux Lumen）
│   └── FluxDown/      SwiftUI 原生 iOS（Liquid Glass）与 FluxKit
├── assets/             GPUI / Web / 原生移动端共享资源（不随旧 Flutter 工程删除）
├── crates/             已发布 GPUI PC 客户端（同一 Rust workspace，见 `clients.md`「GPUI PC 客户端」）
│   ├── i18n/           构建期发现并嵌入共享 `assets/i18n/*.json`
│   ├── theme/          完整 gpui-base semantic token + shadcn neutral + 运行时投影
│   ├── components/     基于 gpui-base 行为原语的主题化应用组件
│   ├── shell/          窗口、顶层导航、locale/theme 状态
│   └── app/            `fluxdown-desktop` 薄二进制入口
├── native/             Rust workspace 引擎/宿主层（根 members=`native/*` + `crates/*`）
│   ├── engine/         `fluxdown_engine`：下载引擎（零 FFI）——核心，见 `engine.md`「下载引擎」
│   ├── api/            `fluxdown_api`：ApiHost 契约 + HTTP 面（零引擎依赖）——见 `hosts-and-api.md`「HTTP API」
│   ├── protocol/       `fluxdown_protocol`：daemon / agent / 客户端共享的传输无关协议基线
│   ├── daemon/         `fluxdown_daemon`：桌面/headless 的纯下载常驻核心
│   ├── agent/          `fluxdown_agent`：桌面/headless 的云功能与官方 UI Gateway
│   ├── link/           `fluxdown_link`：局域网直连 L1 协议（配对 / mDNS / 直连传输），由 agent 承载
│   ├── mobile/         `fluxdown_mobile`：原生移动端 UniFFI 核心（进程内 daemon + agent 嵌入 / 远端 `/rpc`）——见 `clients.md`「原生移动端」
│   ├── cli/            `fluxdown_cli`：二进制 `fluxdown`——见 `hosts-and-api.md`「宿主与客户端 crate」
│   └── nmh/            Native Messaging Host 中继二进制
├── web/                Web SPA（React 19 + TanStack + Tailwind v4，bun）——见 `clients.md`「Web SPA」
├── website-v2/         官网（Astro SSR + 内容集文档系统，根路径部署）——见 `clients.md`「官网」
├── fluxDown/           WXT 浏览器扩展（Chrome/Firefox MV3）——见 `clients.md`「浏览器扩展与用户脚本」
├── userscript/         Tampermonkey 用户脚本（扩展替代）——见 `clients.md`「浏览器扩展与用户脚本」
├── examples/plugins/   插件示例（.fxplug 源）
├── packaging/          NAS 包脚本（synology/qnap/openwrt/fnos）——见 `hosts-and-api.md`「Headless 服务器」
├── promotion/          分发模板（unraid/casaos/awesome-selfhosted/mcp）
├── docker/             server.Dockerfile + docker-compose.yml
├── installer/windows/  Inno Setup
├── bucket/             Scoop manifest
├── docs/               设计文档（实现状态见 `ops.md`「设计文档实现状态」）
└── .github/workflows/   ci.yml 主干门禁 + release.yml 组件发布——见 `ops.md`「发布与 CI」
```
