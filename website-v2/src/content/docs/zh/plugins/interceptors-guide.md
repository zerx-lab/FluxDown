---
title: 拦截器指南
description: 读取并修改运行中的下载——改写请求、设置连接数、选择流媒体画质、过滤分片、在完成前处理文件并决定是否重试。
section: plugins
order: 4.5
sourceHash: "02de9209d86d"
---

拦截器让插件能够“深入”引擎的任务流水线。[事件钩子](/docs/zh/plugins/hooks-guide/)只能在事后做出反应，而拦截器可以看到引擎持有的任务信息，并在引擎使用之前修改它：请求（URL、method、body、请求头、Cookie、Referer、User-Agent、按站点请求头）、连接数、流媒体画质、单个分片、已下载完成的文件，以及失败任务是否重试。

manifest 字段见 [Manifest 参考](/docs/zh/plugins/manifest/#interceptors)；所需权限是 `intercept`（较高风险，见[权限](/docs/zh/plugins/permissions/)）。

## 声明并编写插件

```json
{
  "identity": "acme@demo-intercept",
  "name": "Demo Interceptor",
  "version": "1.0.0",
  "permissions": ["intercept"],
  "interceptors": {
    "entry": "intercept.js",
    "stages": ["prepare", "segments"],
    "match": { "urls": ["https://example.com/*"] }
  }
}
```

入口脚本定义**一个**全局函数 `intercept(ctx)`。插件订阅的每个阶段，FluxDown 都会调用它一次；按 `ctx.stage` 分支处理即可。返回 `null` / `undefined` 表示不做改动，否则返回该阶段的结果对象。所有字段名均为 camelCase，每次调用都在全新的脚本上下文中运行。

```js
globalThis.intercept = function (ctx) {
  if (ctx.stage === "prepare") {
    return { userAgent: "Demo/1", setHeaders: { "X-Demo": "on" }, segments: 4 };
  }
  if (ctx.stage === "segments") {
    return { drop: ctx.segments.filter((s) => s.tags.some((t) => t.startsWith("#EXT-X-CUE-OUT"))).map((s) => s.id) };
  }
  return null;
};
```

使用 TypeScript SDK 时用 `defineInterceptors`，它会替你安装入口，并为每个阶段的上下文与结果提供类型：

```ts
import { defineInterceptors } from "fluxdown-plugin-sdk/runtime";

defineInterceptors({
  prepare: (ctx) => ({ setHeaders: { "X-Demo": "on" } }),
  segments: (ctx) => ({ drop: ctx.segments.filter((s) => s.duration === 0).map((s) => s.id) }),
});
```

## 拦截哪些任务、什么顺序

已启用、持有 `intercept` 权限，且 `match.urls` 命中任务原始 URL 或 resolver 改写后 URL 的插件会拦截该任务。多个插件同时命中时按 identity 升序执行，后者看到前者改写后的结果。`ctx.task` 始终包含 `id`、`url`（本次运行的 URL）、`sourceUrl`（持久化的 URL）、`fileName`、`saveDir`、`protocol`（`http`、`ftp`、`hls`、`dash`）、`trackPair` 与 `isResume`。BitTorrent 与 eD2K 任务不会被拦截。

调用抛错、超时或返回非法值时由 `onFailure` 决定：`continue` 在任务活动日志（类型**插件**）里记一条说明并跳过该插件；`fail` 则让任务失败。

## 阶段

| 阶段 | 何时 | 返回 |
|---|---|---|
| `prepare` | 构造请求之前——每次运行都会执行：首次启动、重试、继续、重启续传；元数据探测之前也会执行。 | `RequestPatch` |
| `probed` | HTTP / FTP 探测之后、规划分段之前。上下文额外含 `probe`（`totalBytes`、`supportsRange`、`fileName`、`contentType`、`etag`、`lastModified`）。 | `{ segments?, maxConnections?, fail? }` |
| `refresh` | 运行中请求被 401 / 403 / 410 拒绝。上下文：`request`（被拒请求的身份，`url` 为实际地址）、`status`、`refreshCount`。处于下载热路径：`timeoutMs` 上限 5 秒。 | `RefreshPatch`：`url`、`cookies`、`referrer`、`userAgent`、`setHeaders`、`removeHeaders`、`originHeaders` |
| `selectVariant` | HLS 主清单或 DASH 的 representation（`variants[]`，含带宽、尺寸、编码）。 | `{ select?: 序号 }` |
| `selectPeriod` | 含多个 Period 的 DASH MPD（`periods[]`、`manifestText`）。只下载被选中的 Period。 | `{ select?: 序号 }` |
| `segments` | 点播清单 / MPD，每条轨道一次（`track` 为 `video` 或 `audio`）。 | `{ drop?: id[], rewrite?: {id, uri}[] }` |
| `liveSegments` | 直播清单的每次刷新（`timeoutMs` 上限 2 秒）。 | `{ drop?: id[], rewrite?: {id, uri}[] }` |
| `remux` | 仅 HLS / DASH：全部媒体字节落盘之后、引擎自行合并 / 转封装之前。上下文含 `saveDir`、`video`、`audio`、`sourceFormat`、`fileName`、`totalBytes`、`ffmpegAvailable`、`scratchDir`、`output`（见[`remux` 阶段](#remux-阶段)）。 | `{ fail?, output?, fileName?, container?, format?, ffmpegArgs? }` |
| `finalize` | 下载完成之后、任务标记为完成之前（除 BT / eD2K 外的所有协议）。任务此时保持“下载中 100%”。上下文含 `filePath`、`fileName`、`saveDir`、`totalBytes`、`audioPath`。 | `{ fail?, replaceWith? }` |
| `failed` | 任务失败之后（上下文含 `errorMessage`、`httpStatus`、`autoRetryCount`）。 | `{ retry?: { delayMs? } }` |

说明：

- `segments` / `liveSegments` 收到 `format`、`track`、`playlistUrl`、`manifestText`（清单或 MPD 原文，上限 4 MiB；超出时为 `""` 且 `manifestTextOmitted` 为 `true`）以及 `segments[]`。每项含 `id`（HLS 为绝对 media sequence；DASH 为媒体分片中从 0 起的序号，不含 init）、`uri`、`duration`、`byteRange`、`discontinuity`、`title`、`programDateTime`、`dateRange`、`tags`（引擎未识别的标签原文）、`key`、`map`，DASH 模板分片还有 `number` / `time`。
- 多个插件丢弃的 id 取并集；后续插件只看到尚未被丢弃的分片。未知 id，或会清空全部分片的丢弃，对该插件而言是错误。丢弃分片会使已有的续传失效：下载会干净地重新开始。直播中被丢弃的分片不会在下一轮重新规划。
- `rewrite` 替换分片地址（例如逐片签名的 URL）。相对地址按 `playlistUrl` 解析，最终必须是 http(s)。后续插件看到的是改写后的地址。同一插件的 `drop` 与 `rewrite` 要么一起采纳，要么都不采纳（未知 id 或非法地址视为错误）；被丢弃分片的改写会被舍弃。
- `selectVariant` / `selectPeriod`：第一个返回合法序号的插件胜出；越界序号视为错误。
- `probed.fail` 与 `finalize.fail` 无论 `onFailure` 如何设置，都会让任务失败。
- `finalize.replaceWith` 是保存目录内一个已存在的文件名；旧文件会被删除，任务改指向新文件。若任务在 `finalize` 期间被暂停或取消，则按原文件完成。
- `remux.fail` 同样总会让任务失败。`remux` 的其余规则见[`remux` 阶段](#remux-阶段)。
- `failed.retry.delayMs` 被钳制到 `0..=300000`。重试走正常的继续路径，因此 `prepare` 会再次运行。

## `remux` 阶段

`remux` 针对 HLS 与 DASH 任务（点播与直播录制定稿；DASH 包括 MPD 以及音视频轨对），在全部媒体字节落盘之后、FluxDown 自己合并 / 转封装之前运行。HTTP 与 FTP 任务不会触发它——这类任务请用 `finalize`。每次任务跑到收尾都会调用，续传后再次完成也一样。

没有插件时，容器由下载设置里的全局**视频流输出格式**决定（`auto`、`mp4`、`mkv`、`original`，默认 MP4）。`remux` 插件可以按任务覆盖这个设置，也可以自己产出成品文件。

上下文（除 `stage`、`task` 外）：

| 字段 | 含义 |
|---|---|
| `saveDir` | `flux.ffmpeg`、`flux.ffprobe` 和声明式 `ffmpegArgs` 的独立工作目录（绝对路径），其参数只能用相对路径。任务的下载目录是 `task.saveDir`。 |
| `video` | 调用媒体工具时暂存的视频（或唯一）轨文件，相对 `saveDir`。 |
| `audio` | 调用媒体工具时暂存的独立音轨文件，相对 `saveDir`；没有则为 `null`。 |
| `sourceFormat` | 按文件头嗅探出的 `video` 真实容器：`ts`、`mp4`、`webm`、`mkv` 或 `unknown`。 |
| `fileName` | FluxDown 改容器之前的最终文件名（HLS 如 `movie.ts`，DASH 如 `movie.mp4`）。 |
| `totalBytes` | 视频加音频落盘的字节数。 |
| `ffmpegAvailable` | 宿主 ffmpeg 是否可供 FluxDown 自己封装使用。 |
| `scratchDir` | 相对 `saveDir` 的空目录，调用前创建，阶段结束（成功、失败或取消）后整体删除。把中间文件与成品写在这里。 |
| `output` | 当前方案 `{ container, format, ffmpegArgs }`：全局设置，再叠加前面插件的声明式覆盖。`container` 是 `auto` / `mp4` / `mkv` / `original`，或显式扩展名（如 `webm`、`mov`、`m4a`、`mp3`）；`format` 是显式扩展名对应的 ffmpeg 复用器（`null` 表示按扩展名推断）；`ffmpegArgs` 在没有插件设置自定义参数时为 `null`。 |

返回值（缺省字段会被忽略；`null` / `undefined` 表示不改动）：

| 字段 | 规则 |
|---|---|
| `fail` | 以该消息让任务失败，不受 `onFailure` 影响。 |
| `output` | 相对 `saveDir`：插件在 `scratchDir` 内或工作区根目录直接生成的成品，必须是普通文件。FluxDown 按“不覆盖”语义占用最终文件名并把它改名过去，同时删除原始轨道。 |
| `fileName` | 仅配合 `output`：最终文件名（不含路径分隔符、控制字符，也不能是 `.` / `..`）。缺省为 `ctx.fileName` 的主干加 `output` 的扩展名。 |
| `container` | 声明式：覆盖 `output.container`。 |
| `format` | 声明式：ffmpeg 复用器名（`[a-z0-9_]{1,32}`）。`container` 是 FluxDown 不认识的扩展名时必填。 |
| `ffmpegArgs` | 声明式：替换 FluxDown 默认的 `-map … -c copy`。FluxDown 在独立工作区执行 `ffmpeg -y -i <video> [-i <audio>] <ffmpegArgs> -f <format> <临时输出>`，只定稿这份临时输出。流选择与编解码完全由你的参数决定，所以可以转码。最多 512 项，规则与 `flux.ffmpeg` 相同（禁网络协议、绝对路径、`..`、`tee`、从文件读取选项）。需要 `ffmpeg` 权限，否则该字段被拒绝（按 `onFailure` 处理）。没有墙钟上限，只有暂停或删除任务才会取消它。 |

认识的扩展名与复用器：`mp4`→`mp4`、`m4v`→`mp4`、`mov`→`mov`、`m4a`→`ipod`、`3gp`→`3gp`、`mkv`→`matroska`、`mka`→`matroska`、`webm`→`webm`、`ts`→`mpegts`、`flv`→`flv`、`avi`→`avi`、`mp3`→`mp3`、`aac`→`adts`、`ogg`→`ogg`、`opus`→`opus`、`flac`→`flac`、`wav`→`wav`。扩展名为 `[a-z0-9]{1,8}`，不区分大小写。

规则：

- 多个插件按 identity 升序依次调用。后一个插件看到的 `ctx.output` 已叠加前面插件的声明式覆盖。**第一个返回 `output` 的插件**胜出，之后的插件不再调用。
- 自定义 `ffmpegArgs` 或显式容器封装失败时，会在活动日志里记一条，并退回全局设置对应的方案。
- 不合法的 `output`（如暂存的输入轨道、路径不安全或不是普通文件）按 `onFailure` 处理。
- 带 `ffmpeg` 或 `ytdlp` 权限的插件，在 `remux` 与 `finalize` 一样使用外部工具长预算（墙钟约 30 分钟）；其他插件按 `interceptors.timeoutMs`。
- `flux.ffmpeg` / `flux.ffprobe`（需 `ffmpeg` 权限）在 `ctx.saveDir` 内工作；`flux.task.recordArtifact` 仍登记 `ctx.task.saveDir` 中的文件。
- `remux` 期间暂停或删除任务会中止插件调用并杀掉它的 ffmpeg 进程。原始轨道保留供下次续传，独立工作目录会被删除。

## `RequestPatch`

由 `prepare` 返回，也可作为 [resolver](/docs/zh/plugins/api-reference/) 返回值的 `request` 字段（结构相同）。

| 字段 | 规则 |
|---|---|
| `url` | 最多 8 KiB，有效 URL，**同主机**，且**协议分类不得更改**（HTTP 保持为 HTTP，HLS 保持为 HLS……）。对于跨站重写，请使用解析器。 |
| `method` | 仅限 HTTP 任务；不区分大小写；`OPTIONS` 被拒绝。 |
| `body` / `clearBody` | 仅限 HTTP 任务。`body` 是 `{kind:"formData",fields}`、`{kind:"urlencoded",raw}` 或 `{kind:"raw",bytesB64,contentType?}`；`clearBody: true` 会将其移除。 |
| `cookies` | 替换 cookie 字符串，并丢弃任何 `Cookie` 头。 |
| `referrer` | 为空，或一个 http(s) URL。固定 Referer，使引擎自身的 Referer 推断功能不再修改它。 |
| `userAgent` | 非空，不含控制字符。固定 User-Agent：引擎的反机器人 UA 切换、探测拒绝适配和机器人挑战规避功能将不再更改它。 |
| `setHeaders` / `removeHeaders` | 名称不区分大小写。引擎管理的头字段（如 `Range`、`Host`、`Content-Length`）无法设置。设置或移除 `User-Agent` / `Referer` 会将其固定。 |
| `originHeaders` | `[{origin, headers}]` — 仅应用于站点 (`scheme://host[:port]`) 等于 `origin` 的请求的额外标头，例如用于分段主机。最多 32 条规则；按源合并。 |
| `segments` | `0..=512`; **覆盖本次运行的用户线程数**（0 = 自动）。 |
| `maxConnections` | `1..=512`；一个始终生效的硬性上限。 |
| `maxRangeBytes` | 仅限 HTTP 任务；以字节为单位的整数，`>= 65536`（64 KiB）。对任务的**每个**数据请求的`Range`跨度进行限制，适用于拒绝大范围请求的直连链接（例如，超过每请求 ~5 MiB 时返回 403 的云盘 CDN — 将其设置为等于或低于该限制，如 `4 * 1024 * 1024`）。分段工作进程以不超过此大小的窗口请求各自份额，并复用连接；单流下载和回退下载仅发送不超过此大小的有界`Range`请求（绝不会发出普通的 GET 或无限制的`bytes=N-`）；启用`ephemeral`后，首次连接还会携带一个`Range`。它需要已知的文件大小（`totalBytes`，或探测结果）以及支持`Range`的服务器——否则无法应用。元数据探测（`HEAD`、`Range: bytes=0-0`）不受影响。FTP / HLS / DASH 任务不支持此功能。 |
| `ephemeral` | 仅限 HTTP 任务。与解析器结果中的含义相同：本次运行跳过元数据探测，因此不会为此消耗一次性凭据。 |
| `totalBytes` / `rangeSupported` | 仅限 HTTP，且仅与 `ephemeral: true` 一起使用。`totalBytes`（> 0）是用于替代探测的大小；`rangeSupported` 表示服务器是否已知接受范围请求（首次运行时默认为 `false`）。 |
| `fileName` | 不允许使用路径分隔符或控制字符，也不能是 `.` / `..`。**仅在首次运行时生效**，下载开始前；后续运行会忽略此设置并予以记录。 |

所有字段通用的规则：

- **FTP** 任务只接受 `url`、`segments`、`maxConnections` 与 `fileName`；请求头、Cookie、method、body 类字段会被拒绝。
- 补丁是**原子**的：任一字段非法则整份补丁被拒绝，任务保持不变。`onFailure: "continue"` 时该插件被跳过并记一条说明。
- 代理地址与“忽略 TLS 错误”可在 `ctx.request`（`proxyUrl`、`ignoreTlsErrors`）里看到，但只读。
- `ctx.request.userAgent` 是请求实际发送的 User-Agent，依次取：该来源的 `originHeaders` 里的 User-Agent、任务请求头里的 User-Agent；任务 User-Agent 未显式指定时，再取**站点请求头**里为同一来源设置的 User-Agent；插件未移除 `User-Agent` 时，再取第一条命中的**站点用户代理规则**；都没有时取解析后的任务 / 队列 / 全局 UA，均未设置则为内置的 `FluxDown/<版本>`。
- 活动日志只记录*改了哪些东西*（字段名、文件名），绝不记录请求头的值、Cookie 或请求体。

## 一次性鉴权

按凭据类型选择做法：

| 凭据类型 | 做法 |
|---|---|
| 时间窗口内可用 | 在 `prepare` 设置请求头 / Cookie / URL 参数即可，无需其他处理。 |
| 首次请求即作废 | `prepare` 返回凭据并带 `ephemeral: true`（已知时附带 `totalBytes` / `rangeSupported`），避免探测把它用掉。 |
| 下载中途过期 | 订阅 `refresh`：请求被 401 / 403 / 410 拒绝时插件返回新凭据，引擎对该请求重发一次。 |
| 每个请求一个令牌 | `prepare` 用 `ephemeral: true`，并在每次被拒时由 `refresh` 换新；流媒体用 `rewrite` 为每个分片地址签名。 |

限制：

- 在**连续 5 次刷新均未产生成功响应**（即令牌始终无效）后，刷新将停止。如果某个令牌在被拒绝之前至少成功过一次，则被视为正常使用，这会重置计数器——因此，每次请求使用一个令牌的方案可以按需频繁刷新。
- 并发拒绝是**单次完成的**：一次插件调用即可处理所有拒绝；已使用过时身份发送的请求会直接以当前身份重新发送。如果插件未做任何更改，普通 HTTP 任务不会再为同一身份询问插件。HLS / DASH 任务按状态码和被拒地址（含查询串，不含片段）分别记录：其他地址被拒时会再次询问，同一地址通常不重复询问（只保留最近 128 条记录）。换发成功后重新记录。
- 刷新后的凭据**不会被持久化**；下次运行时将从 `prepare` 重新开始。
- 非 HTTP 任务无法刷新 `url`（其他凭据字段可用）。`refresh` 无法更改 `method`、`body`、`segments`、`maxConnections`、`maxRangeBytes`、`fileName` 或 `ephemeral`。
- `failed` 次重试有其自身的 5 次配额，并且 **不受** 自动重试开关的影响。
- 一旦 User-Agent/Referer 被固定，探测自适应将不再重新发送相同的请求。

## 改写在重试中持续生效，且不落库

补丁在每次运行都会重新应用，因此探测重试、分段重试、反爬 UA 切换、自动重试、手动继续、重启续传以及 HLS 回退 HTTP 时，改写都保持有效。任务记录里只保存基础上下文（引擎自己未被锁定的 User-Agent 与 Referer 自适应结果）；插件添加的请求头、插件指定的 method 与 body、按站点请求头**绝不写入数据库**，下次运行时由插件重新提供。

## 示例

403 失败后 5 秒重试（stages 为 `["failed"]`）：

```js
globalThis.intercept = (ctx) =>
  ctx.stage === "failed" && ctx.httpStatus === 403 && ctx.autoRetryCount < 3
    ? { retry: { delayMs: 5000 } }
    : null;
```

选择不超过 720p 的最高带宽画质（stages 为 `["selectVariant"]`）：

```js
globalThis.intercept = (ctx) => {
  const ok = ctx.variants.filter((v) => (v.height ?? 0) <= 720);
  if (!ok.length) return null;
  return { select: ok.reduce((a, b) => (b.bandwidth > a.bandwidth ? b : a)).index };
};
```

总是把 HLS / DASH 存成 MKV，声明式（stages 为 `["remux"]`，无需额外权限）：

```js
globalThis.intercept = (ctx) =>
  ctx.stage === "remux" ? { container: "mkv" } : null;
```

用 ffmpeg 自己产出成品（stages 为 `["remux"]`，permissions 为 `["intercept", "ffmpeg"]`）。成品写进 `scratchDir`，作为 `output` 返回后由 FluxDown 改名并删除输入文件。失败时返回 `null`，FluxDown 照常自己封装：

```js
globalThis.intercept = async (ctx) => {
  if (ctx.stage !== "remux" || !flux.ffmpeg) return null;
  const out = `${ctx.scratchDir}/out.mp4`;
  const args = ["-y", "-i", ctx.video];
  if (ctx.audio) args.push("-i", ctx.audio);
  args.push("-c", "copy", "-movflags", "+faststart", out);
  const r = await flux.ffmpeg.run({ args, timeoutMs: 1800000 });
  return r.code === 0 ? { output: out } : null;
};
```
