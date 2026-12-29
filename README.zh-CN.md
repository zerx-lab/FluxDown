<div align="center">

<img src="assets/logo/fluxdown_logo.png" alt="FluxDown Logo" width="128" />

# FluxDown

### 下载，全面加速。

*极速多协议下载管理器 —— 免费开源的 IDM 替代品。*

[![Latest Release](https://img.shields.io/github/v/release/zerx-lab/FluxDown?style=flat-square&color=06b6d4&label=release)](https://github.com/zerx-lab/FluxDown/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/zerx-lab/FluxDown/total?style=flat-square&color=22c55e)](https://github.com/zerx-lab/FluxDown/releases)
[![License: AGPL-3.0](https://img.shields.io/badge/license-AGPL--3.0-blue?style=flat-square)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux%20%7C%20NAS%20%7C%20Android-8b5cf6?style=flat-square)](#安装)
[![Rust](https://img.shields.io/badge/engine-Rust-f74c00?style=flat-square&logo=rust)](native/engine)
[![GPUI](https://img.shields.io/badge/desktop-GPUI-f74c00?style=flat-square&logo=rust)](crates/app)
[![Android](https://img.shields.io/badge/mobile-Kotlin%20%2B%20Swift-02569B?style=flat-square)](mobile)
[![MCP Server](https://glama.ai/mcp/servers/zerx-lab/FluxDown/badges/score.svg)](https://glama.ai/mcp/servers/zerx-lab/FluxDown)

[![Awesome Rust](https://img.shields.io/badge/Awesome-Rust-orange?logo=rust&style=flat-square)](https://github.com/rust-unofficial/awesome-rust#utilities)
[![Awesome Windows](https://img.shields.io/badge/Awesome-Windows-0078D4?style=flat-square)](https://github.com/thechampagne/awesome-windows#utilities)
[![Awesome Free Apps](https://img.shields.io/badge/Awesome-Free%20Apps-22c55e?style=flat-square)](https://github.com/Axorax/awesome-free-apps#download-managers)
[![Android FOSS](https://img.shields.io/badge/Android-FOSS-3DDC84?style=flat-square&logo=android&logoColor=white)](https://github.com/offa/android-foss#-downloader--manager)
[![Open Source Android](https://img.shields.io/badge/Open%20Source-Android%20Apps-3DDC84?style=flat-square&logo=android&logoColor=white)](https://github.com/pcqpcq/open-source-android-apps/blob/master/categories/tools.md)
[![Portainer](https://img.shields.io/badge/Portainer-Template-13BEF9?style=flat-square&logo=portainer&logoColor=white)](https://portainer-templates.as93.net/fluxdown)
[![Unraid CA](https://img.shields.io/badge/Unraid-CA-F15A2C?style=flat-square)](https://github.com/selfhosters/unRAID-CA-templates/blob/master/templates/fluxdown.xml)
[![Chinese Indie Dev](https://img.shields.io/badge/Chinese%20Indie-Dev-ef4444?style=flat-square)](https://github.com/1c7/chinese-independent-developer)
[![Indexed on TensorBlock MCP Index](https://mcp-index.tensorblock.co/v1/servers/github-zerx-lab-fluxdown-85b3eb26/badge.svg)](https://www.tensorblock.co/mcp/servers/github-zerx-lab-fluxdown-85b3eb26)

[**官网**](https://fluxdown.com) · [**下载**](https://fluxdown.com/#download) · [**更新日志**](https://fluxdown.com/changelog) · [**常见问题**](https://fluxdown.com/faq) · [**反馈**](https://fluxdown.com/feedback)

[English](README.md) | **简体中文** | [日本語](README.ja.md)

</div>

---

## 亮点

- **动态下载加速** —— Rust + Tokio 引擎，自适应分段与慢速分段接管
- **多协议支持** —— HTTP/HTTPS、FTP、BitTorrent、eD2K、HLS 与 DASH 流媒体
- **一套引擎，多种客户端** —— 原生 GPUI 桌面、Kotlin Android 与 SwiftUI iOS 应用、React Web 管理界面与 CLI
- **浏览器集成** —— Chrome / Edge / Firefox 扩展，三层下载拦截引擎，另有用户脚本
- **AI 智能体就绪** —— 内置 MCP（Model Context Protocol）服务器，Claude、Cursor 等 AI 客户端可直接管理下载
- **自动化与远程管理** —— RSS 订阅、定时队列、Webhook、插件，以及可选的 FluxCloud 设备协同
- **本地优先** —— 免费开源、无广告，本地下载无需账号，续传状态默认保存在本地

桌面端或 Web 端可按「剧集名称」折叠下载任务，不移动文件。支持 `剧名.S01E100`、`剧名第05话` 等命名；末尾的 ` - 05` 也可识别无扩展名、视频、常见字幕和 `.nfo` 文件。支持 `v2`、`END`、`[1080p]` 等发布后缀。字幕可以保留正片扩展名、语言和用途标记，例如 `剧名 - 05.mkv.zh_CN.forced.srt`。已有任务组和种子合集保留原来的结构。

桌面端新建单个本机下载时，可开启「按名称使用子文件夹」，在当前保存位置下复用或创建目录。能识别为剧集时用剧名，其他下载用文件名或磁力链接中的名称。目录匹配遵循文件系统的大小写规则：`Show` 和 `show` 在视图里属于同一组，但在区分大小写的存储上可能是两个目录。手动输入或浏览选择的目录优先。

桌面端 RSS 首次抓取只收录历史。「下载全部可下载条目」确认后，将当前搜索结果中的新条目和首次收录的历史条目入队。可下载条目变化后，需要查看新结果并重新确认。

## 功能特性

| 特性 | 说明 |
|---|---|
| **Rust 驱动引擎** | 桌面、移动端、服务器与独立 CLI 宿主共用 Rust + Tokio 引擎，不依赖 UI 或 FFI |
| **智能分段** | 运行时动态拆分分段，空闲 worker 接管慢速分段 |
| **多协议** | HTTP/HTTPS、FTP、BitTorrent（DHT/UPnP/磁力）、eD2K（服务器 + Kad DHT 找源、MD4 校验）、HLS（AES 解密）、DASH 专属引擎 |
| **BT HTTP 源** | 在桌面或 Web 界面右键种子任务，添加 BEP 19 来源：单文件使用 HTTP(S) 文件直链，多文件使用保留种子原始目录和文件路径的镜像根地址。服务器须支持 HTTP 范围请求。地址随任务保存。 |
| **队列与速度控制** | 命名队列、定时调度与 Token bucket 全局限速 |
| **持久化与续传** | 默认使用 SQLite（WAL 模式），服务器可使用 PostgreSQL；从已持久化的状态恢复下载 |
| **浏览器集成** | 下载拦截、流媒体资源嗅探、Alt+Click 绕过、右键发送与连接诊断 |
| **桌面与 Web 界面** | GPUI 桌面与 React Web 管理，深浅主题、自定义主题、任务详情与分段可视化；桌面托盘支持关闭界面后继续提供服务 |
| **批量导出 TXT** | 在下载列表多选或全选，或在新建下载的链接批次与解析出的文件清单中，选择「导出任务信息（.txt）」。支持桌面、Web、Android 和 iOS；解析后的插件清单仅在桌面、Web 和 iOS 完整版提供。 |
| **RSS 与自动化** | 订阅过滤、无人值守下载、JavaScript 插件、受管 FFmpeg/yt-dlp 组件与任务事件 Webhook |
| **远程设备** | 可选的 FluxCloud 账户、设置同步与远程任务管理，以及局域网设备配对和直连 |
| **API 与 CLI** | REST/OpenAPI、aria2 兼容 JSON-RPC、含 15 个工具的 MCP，以及用于脚本或独立下载的 CLI |

下载列表可同时导出选中的当前主机任务与 FluxCloud 远程任务，也支持仅导出远程任务。
FluxCloud 远程任务的来源设备开启「包含下载地址」后，导出文件才包含这些任务的链接。

导出文件为 UTF-8 文本，依次为名称、链接、字节大小三列，列之间用制表符分隔。表头跟随应用当前界面语言（中文为 `名称`、`链接`、`大小（字节）`），解析时请按列位置而非表头文字。分列后从左到右一次性将 `\\`、`\t`、`\r`、`\n` 还原为反斜杠、制表符、回车和换行。未知值留空；插件清单不提供单个文件的直链。桌面和 Web 的剪贴板操作另会为忽略前导空白后以公式标记或引号开头的文本加单引号前缀，TXT 文件不加此前缀。

新建下载批次会导出 eD2k 文件链接中声明的字节数，有效的空文件显示为 `0`；大小未知时留空。

插件清单仅导出已勾选的文件，包括被当前搜索或筛选隐藏的勾选项。名称列使用文件相对路径；支持选择规格时，大小按所选规格计算。

**隐私说明：** 本地下载不需要 FluxCloud 账号，云功能按需使用。匿名安装和每日活跃统计受 `analytics_enabled` 设置控制，可关闭，不采集下载或任务信息。CDN 加速网络（`cdn_crowd_enabled`，默认开启）会匿名共享直连 HTTPS 下载的节点测速数据（域名、CDN 节点 IP、速度，绝不含链接路径、文件名或账号信息），可在 设置 → 下载 → 连接 中关闭，详见[隐私政策](https://fluxdown.com/zh/privacy/#cdn-network)；本项目并非零遥测应用。

## FluxDown vs. IDM

| | FluxDown | IDM |
|---|:---:|:---:|
| 价格 | **免费开源** | $24.95 + 续费 |
| 开源 | 是（AGPL-3.0） | 否 |
| 平台 | Windows / macOS / Linux / NAS / Android | 仅 Windows |
| BitTorrent 与磁力链 | 支持 | 不支持 |
| eD2K / eMule 链接 | 支持 | 不支持 |
| HLS / DASH 流媒体 | 支持 | 部分支持 |
| 动态分段 | 支持 | 支持 |
| 浏览器扩展 | Chrome / Edge / Firefox | 支持 |
| 广告 | **无** | — |

## 安装

从 [**GitHub Releases**](https://github.com/zerx-lab/FluxDown/releases/latest) 或 [**fluxdown.com**](https://fluxdown.com/#download) 获取最新版本：

| 平台 | 安装包 |
|---|---|
| **Windows**（x64 / ARM64） | `setup.exe` 安装程序 · 便携版 `.zip` |
| **macOS**（Intel / Apple Silicon） | `.dmg` · 便携版 `.tar.gz` |
| **Linux**（x64） | `.AppImage` · `.deb` · Arch `.pkg.tar.zst` · 便携版 `.tar.gz` |
| **Android**（arm64-v8a / armeabi-v7a / x86_64） | 分架构 `.apk` · 通用 `.apk` |
| **NAS / 服务器**（headless，x64 / ARM64） | [Docker](https://ghcr.io/zerx-lab/fluxdown-server) · 群晖 DSM 6/7 `.spk` · QNAP `.qpkg` · OpenWrt `.apk`（25.12 起）/ `.ipk` · Unraid CA 模板 · CasaOS / ZimaOS 应用商店 |

### 浏览器扩展

安装扩展后，FluxDown 会自动接管浏览器下载：

[<img src="https://img.shields.io/badge/Chrome-Web%20Store-4285F4?style=for-the-badge&logo=googlechrome&logoColor=white" alt="Chrome Web Store" />](https://chromewebstore.google.com/detail/fluxdown/meleenglfggcmcajknpeeeiobnpfmahc)
[<img src="https://img.shields.io/badge/Edge-Add--ons-0078D4?style=for-the-badge&logo=microsoftedge&logoColor=white" alt="Edge Add-ons" />](https://microsoftedge.microsoft.com/addons/detail/fluxdown/nglkkjbogjghekbhhcnccnpfedjbdhhd)
[<img src="https://img.shields.io/badge/Firefox-Add--ons-FF7139?style=for-the-badge&logo=firefoxbrowser&logoColor=white" alt="Firefox Add-ons" />](https://addons.mozilla.org/zh-CN/firefox/addon/fluxdown)

扩展通过 Native Messaging 连接桌面 agent。另有 [Tampermonkey 用户脚本](userscript/) 可用。

### NAS / 服务器

当前无头服务使用 **`fluxdown-agent --server` + `fluxdownd`**，内嵌 Web 管理界面。Docker 镜像仍沿用 `ghcr.io/zerx-lab/fluxdown-server` 名称。

克隆仓库后，可使用自带的 [Compose 配置](docker/docker-compose.yml)：

```shell
docker compose -f docker/docker-compose.yml up -d
```

打开 `http://<服务器>:17800/`，完成首次运行向导：先输入一次性初始化口令，再设置访问密钥。Docker 部署可在 `docker logs <容器>` 或数据卷里的 `agent/setup-bootstrap` 读取口令；群晖、飞牛 fnOS 与 QNAP 套件会把 `FluxDown-setup-code.txt` 放在下载（Public）共享文件夹，OpenWrt 在 LuCI 中显示。密钥须为 8–128 个 ASCII 可见字符，同时包含字母和数字。请先在可信网络完成初始化，再对外开放服务；远程访问应使用 HTTPS 反向代理。

**浏览器扩展：** 查看远程进度和删除任务需要宿主启用管理 API。既有 Docker 部署若仍能接管下载但无法列出任务，请打开服务器 Web 界面，在「设置 → API 服务」中启用「管理 API」，然后在扩展中重新测试连接。使用反向代理时，请确认它转发 `/api/v1/` 下的请求。「仅远程」模式直接显示服务器任务；「桌面优先」模式下，在任务面板中选择「远程服务器」。删除任务不会删除已下载的文件。

**iOS：** 在 FluxDown 的「设备」页选择「添加主机」，先把模式切换到「访问密钥」（默认是「局域网配对」），再输入服务器地址和访问密钥。切换到该主机后，可在「下载」页新建任务、查看进度或删除任务。

- server 模式默认监听 `[::]:17800`（IPv4 + IPv6，无 IPv6 时退回 `0.0.0.0`），可通过 `FLUXDOWN_BIND` 修改。
- 无人值守部署可通过部署环境或密钥管理器提供 `FLUXDOWN_TOKEN`，不要将真实密钥写进提交的文件。它仅在尚未设置密钥时初始化生效。
- 持久化 `/data`（数据库、日志、访问密钥）与 `/root/Downloads`（下载文件）。自带 Compose 配置使用命名数据卷，下载目录映射到宿主机的 `docker/downloads/`。
- 若下载盘需要休眠，建议把 `/data` 放在 SSD 或缓存池。
- 原生部署须将 `fluxdown-agent` 与 `fluxdownd` 放在同一目录。

## CLI 与 HTTP API

`fluxdown` CLI 默认通过 HTTP API 连接正在运行的桌面端或服务器。桌面端需先在「设置 → API 服务」启用管理 API。通过 `FLUXDOWN_TOKEN` 提供访问密钥，通过 `FLUXDOWN_URL` 或 `--url` 选择远程服务器。

```shell
fluxdown ping
fluxdown add "https://example.com/file.zip"
fluxdown --json list

# 独立模式：直接内嵌引擎，不连接服务
fluxdown add --local "https://example.com/file.zip"
```

独立模式不能与正在运行的引擎共用数据目录，须先停止使用该目录的服务。

| 接口 | 端点 | 用途 |
|---|---|---|
| REST 管理 API | `/api/v1/*` | 任务、队列、RSS 等管理操作 |
| OpenAPI | `/api/v1/openapi.json` | 机器可读的 API 规范 |
| aria2 兼容 JSON-RPC | `/jsonrpc`（HTTP / WebSocket） | 接入 aria2 兼容客户端 |
| MCP | `/mcp` | AI 智能体工具 |
| 官方 UI 协议 | `/rpc`（WebSocket） | GPUI/Web 网关，与 aria2 API 不同 |

桌面端默认监听 `127.0.0.1:17800`，管理 API 与 MCP 需手动开启；server 模式默认启用两者，并要求访问密钥。REST 契约见 [OpenAPI 规范](website-v2/public/openapi.json)。

## MCP 服务器（Model Context Protocol）

FluxDown 内置 **MCP 服务器**，AI 智能体（Claude Desktop、Cursor、Cline 等）可通过 [Model Context Protocol](https://modelcontextprotocol.io) 管理下载。实现无状态 **Streamable HTTP** 子集（`POST /mcp` 上的 JSON-RPC 2.0），复用同一 API 端口，无需单独的 MCP 进程。

- **端点**：桌面默认配置为 `http://127.0.0.1:17800/mcp`；无头部署请使用服务器地址
- **鉴权**：Bearer token（`Authorization: Bearer <token>` 或 `X-FluxDown-Token`），与管理 API 共用
- **开启方式**：设置 → API 服务 → 打开 *MCP 端点*（自动生成 token）；headless 服务器默认开启

### 工具（15 个）

| 工具 | 说明 |
|---|---|
| `download_add` | 新建下载任务（HTTP/HTTPS、FTP、磁力、BitTorrent） |
| `download_list` | 列出任务（含进度/速度/状态），可按状态过滤 |
| `download_get` | 查询任务和待处理的选择请求 `pendingSelection`，没有请求时该字段为 `null` |
| `download_selection_list` | 列出待处理的选择请求，可按 `taskId` 筛选 |
| `download_selection_resolve` | 提交 `taskId`、`requestId` 和所选索引。HLS 和媒体版本用 `optionIndex`，BT 用 `fileIndices`（省略或传 `[]` 表示全选） |
| `download_pause` / `download_resume` | 暂停 / 恢复单个任务 |
| `download_pause_all` / `download_resume_all` | 暂停 / 恢复全部任务 |
| `download_remove` | 删除任务，可选同时删除磁盘文件 |
| `download_verify` | 将已完成文件的哈希与预期值比较 |
| `queue_list` | 列出命名队列及其配置 |
| `rss_list` | 列出 RSS 订阅及其配置与运行态 |
| `rss_add` | 新增 RSS 订阅并开始定期抓取 |
| `rss_remove` | 删除 RSS 订阅及其已收集条目 |

无人值守时，在 `download_add` 中设置 `autoSelect: true`，即可跳过弹窗，自动选择全部 BT 文件、带宽最高的 HLS 画质和插件默认项。该参数默认为 `false`。只有桌面端、Web 界面或托盘订阅了选择请求时，才会出现待处理请求。无人订阅时，FluxDown 会立即采用默认值。

### 客户端配置

```json
{
  "mcpServers": {
    "fluxdown": {
      "url": "http://127.0.0.1:17800/mcp",
      "headers": { "Authorization": "Bearer <your-token>" }
    }
  }
}
```

MCP 层实现在 [`native/api/src/mcp.rs`](native/api/src/mcp.rs)，与 REST 管理 API、aria2 兼容 JSON-RPC 共用同一个 `ApiHost` trait。

## 架构

**一套 Rust 下载引擎，多个宿主与客户端。** 桌面链路为 `fluxdown-desktop → fluxdown-agent → fluxdownd`；无头部署复用 agent 与 daemon，提供 React Web 管理界面。原生 Android/iOS 经 UniFFI（`native/mobile`）接入，本机下载复用进程内 agent + daemon，远端主机走 `/rpc`。

```mermaid
flowchart TD
    UI["GPUI 桌面"] -->|"WebSocket /rpc"| AGENT["fluxdown-agent — UI 网关与桌面外壳"]
    WEB["React Web 界面"] -->|"WebSocket /rpc"| AGENT
    EXT["浏览器扩展 (WXT)"] -->|Native Messaging| NMH["fluxdown_nmh"]
    NMH --> AGENT
    CLI["fluxdown CLI"] -->|"HTTP API"| AGENT
    AGENT -->|"带鉴权的 JSON-RPC"| DAEMON["fluxdownd — 下载核心"]
    DAEMON --> ENGINE["fluxdown_engine"]
    MOBILE["原生 Android / iOS"] -->|"UniFFI"| CORE["fluxdown_mobile"]
    CORE -->|"进程内或远端"| AGENT
    LOCAL["fluxdown add --local"] --> ENGINE
    ENGINE --> PROTOCOLS["HTTP/HTTPS, FTP, BitTorrent, eD2K, HLS, DASH"]
    ENGINE --> DB[("SQLite / PostgreSQL")]
```

- **daemon 拥有下载事实：** 引擎、下载数据库、队列、RSS、插件与 Webhook。
- **agent 负责外部集成：** UI 网关、FluxCloud 账户与同步、设备协同、浏览器捕获、桌面托盘与生命周期管理。
- **共用协议契约：** `native/protocol` 定义传输无关的 DTO、方法与事件；`native/api` 通过 `ApiHost` 提供 REST、aria2 与 MCP，不依赖引擎。
- **引擎独立：** 通过 `EventSink` 与 `HostSelection` 对接宿主。同一数据目录只允许一个引擎写入；图中展示可选宿主，并非多个宿主同时写同一数据库。

| 层 | 技术栈 | 目录 |
|---|---|---|
| 桌面 UI | Rust + GPUI；应用组装与功能 crate | [`crates/`](crates)、[`crates/app/`](crates/app) |
| agent / daemon | UI 网关与无头宿主 / 下载核心 | [`native/agent/`](native/agent)、[`native/daemon/`](native/daemon) |
| 共用协议 / HTTP API | JSON-RPC DTO / REST、aria2、MCP 适配 | [`native/protocol/`](native/protocol)、[`native/api/`](native/api) |
| 下载引擎 | Rust + Tokio，不依赖 UI 或 FFI | [`native/engine/`](native/engine) |
| 移动 UI / 桥接 | Kotlin + Jetpack Compose / SwiftUI + UniFFI | [`mobile/Android/`](mobile/Android)、[`mobile/FluxDown/`](mobile/FluxDown)、[`native/mobile/`](native/mobile) |
| Web 管理界面 | React + TypeScript + Vite | [`web/`](web) |
| CLI | HTTP 客户端或内嵌引擎 | [`native/cli/`](native/cli) |
| 浏览器集成 | WXT + TypeScript、Native Messaging、用户脚本 | [`fluxDown/`](fluxDown)、[`native/nmh/`](native/nmh)、[`userscript/`](userscript) |
| 官网 | Astro + React | [`website-v2/`](website-v2) |

## 从源码构建

首先安装 [Rust 工具链](https://www.rust-lang.org/tools/install) 与平台原生构建工具（Windows 使用 MSVC，macOS 使用 Xcode 命令行工具）。Linux 桌面构建还需要图形、音频与托盘开发库，维护中的 Ubuntu 依赖列表见 [CI 配置](.github/workflows/ci.yml)。Web UI 需要 [Bun](https://bun.sh)，以及 `PATH` 中的 [NSH CLI](https://github.com/longbridge/nsh/releases/tag/v0.11.0)（版本必须是 0.11.0，用于构建插件界面运行时）；在 Windows 上构建桌面端还需要 [LLVM](https://llvm.org)（提供 `libclang`）。Android 使用 Android Studio 的 JBR、Android SDK/NDK 与 `cargo-ndk`，iOS 使用 Xcode。

```shell
# 克隆开发分支（main = 日常开发，stable = 稳定版本）
git clone -b main https://github.com/zerx-lab/FluxDown.git
cd FluxDown
```

### 桌面端（GPUI）

```shell
# 构建桌面 UI、agent、daemon 与浏览器中继并启动
cargo desktop-dev

# 仅构建（macOS 还会组装并签名开发用 .app）
cargo desktop-dev --build-only
```

启动器会复用已运行的桌面或服务实例，不会强制重启。验证运行中代码的修改前，请退出 UI 并停止对应服务。

### 无头服务器与 Web UI

```shell
# 必须先构建 Web UI，再构建 agent
cd web
bun install --frozen-lockfile
bun run build
cd ..

cargo build -p fluxdown_daemon
cargo run -p fluxdown_agent --features web-ui -- --server
```

`web-ui` feature 会在编译期把 `web/dist` 内嵌到 agent 二进制。修改前端后须重新构建 Web UI，再重新编译 agent；也可通过 `FLUXDOWN_WEBROOT` 改为托管磁盘目录。

前端开发时，保持服务器运行，在另一终端执行 `cd web && bun run dev`：Vite 监听 5173 端口，将后端请求代理到 17800。

### CLI

```shell
cargo build -p fluxdown_cli
cargo run -p fluxdown_cli -- ping
```

### 原生移动端

Android 工程在 `mobile/Android`，iOS 工程在 `mobile/FluxDown`；共同使用 `native/mobile` 的 Rust 核心与 `assets/i18n` 共享翻译。

```shell
# Android：JAVA_HOME 指向 Android Studio 自带 JBR
(cd mobile/Android && ./gradlew :core:testDebugUnitTest :bridge:testDebugUnitTest :app:assembleDebug)
# iOS：从仓库根目录执行
mobile/FluxDown/scripts/build-core.sh
(cd mobile/FluxDown && xcodebuild build -project FluxDown.xcodeproj -scheme FluxDown -destination 'generic/platform=iOS Simulator')
```

Android 正式发布使用原生工程的 `ANDROID_NATIVE_*` 签名，**不能覆盖安装旧 Flutter APK**；卸载旧应用前请先备份需要的数据。旧 Flutter SDK、Rinf 与 hub 不再是构建依赖。共享 assets、PC/Web 现有旧数据与主题升级兼容、官网旧主题编辑器继续保留。

<details>
<summary><b>运行测试</b></summary>

```shell
cargo test -p fluxdown_engine        # 引擎测试
cargo test -p fluxdown_api           # HTTP / aria2 / MCP 契约
cargo test -p fluxdown_agent         # 网关 / 服务器
cargo test -p fluxdown_cli           # CLI
cd web && bun test && cd ..          # Web UI
cargo test -p fluxdown_mobile        # 原生移动端共享核心
```

</details>

## 参与贡献与社区

- **Bug 反馈 / 功能建议** —— [GitHub Issues](https://github.com/zerx-lab/FluxDown/issues) 或[官网反馈页](https://fluxdown.com/feedback)
- **QQ 群** —— [832143651](https://fluxdown.com/qq-group)

欢迎提交 Pull Request！请从 `main` 拉分支并把 PR 提到 `main` —— `main` 是开发分支，`stable` 只承载稳定版本（由维护者从 `main` 合并前进）。提交前请确保通过：

```shell
cargo fmt --check
cargo clippy --workspace --exclude fluxdown_ui_app --exclude fluxdown_ui_plugin_ui --all-targets -- -D warnings
cargo clippy -p fluxdown_ui_app -p fluxdown_ui_plugin_ui --all-targets -- -D warnings
```

完整流程见 [CONTRIBUTING.md](CONTRIBUTING.md)。

## 感谢收录

<a href="https://www.ghxi.com"><img src="https://img.lovestu.com/uploads/2019/12/2020logo.png" alt="果核剥壳" height="40"></a>

- 感谢 [果核剥壳](https://www.ghxi.com) 收录 FluxDown。
- 推荐 [果核看图](https://pic.ghxi.com)：果核出品的看图软件。

## 许可证

基于 [GNU Affero General Public License v3.0](LICENSE) 分发。

<div align="center">

**如果 FluxDown 帮你省下了时间，欢迎点个 Star —— 让更多人发现这个项目。**

Made by [zerx-lab](https://github.com/zerx-lab)

</div>
