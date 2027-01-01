# `app/` 工程契约

界面见 [DESIGN.md](DESIGN.md)。本文件规定分层、目录、桥接协议。改接口先改本文件，再同回合改三侧（TSX、Android、iOS）。

## 1. 分层

```
TSX 界面（app/src，NSH 0.12，跑在 NshView / NshAppView 内）
   │  host.call / host.on（JSON）
薄原生外壳（app/android、app/ios）：系统能力、后台、通知、凭据
   │  UniFFI
native/mobile（Rust）：会话、游标、重同步、重连、内嵌 daemon + agent
```

- TSX 用协议原样 JSON，类型与归约器来自 `web/src`（经 `app/src/shared`），不另写镜像。
- 界面引擎可能随 Activity 重建或系统回收而消失。**下载、通知、前台服务、外部静默下载、更新检查不得依赖 TSX 存活**；外壳用自己的 `next_signal` 消费者驱动它们。
- 外壳不含业务界面。例外只有系统要求原生的部分：启动画面、系统通知、磁贴、系统选择器。
- 嵌入 SDK：`bun app/scripts/fetch-sdk.ts <android|ios>...` 把 NSH 0.12.0 发行包解到 `app/.sdk/<平台>/`（不入库）。版本与哈希只写在这个脚本里；NSH 命令行必须与 SDK 同版本。
- 词典：`bun app/scripts/sync-i18n.ts` 由仓库 `assets/i18n` 生成 `app/assets/i18n/<语言>.json` 和 `app/src/i18n/tables.gen.ts`（都不入库）。首次检出和改动词条后要跑一次；外壳的原生文案也取自 `app/assets/i18n`。
- 界面能直接联网的只有图片（头像、订阅配图），`nsh.json` 只放行 GET。其余请求都经 `core.invoke` 或外壳调用。远程图片一律准备加载失败时的样子：地址可能失效，iOS 也不加载公网的 http 图片。
- 界面包：`bun app/scripts/build-ui.ts --flavor full|store --out <目录>` 先同步词典再构建，输出 `bundle.nshc`、`app.json`、`capabilities.json`、`assets/`；`full` 另有 `plugins/{portable,gpui}/`，是旧插件界面的运行时（JS 源码）。两个外壳的构建都调它。
- `full` 的入口是 `App.tsx`，`store` 的入口是 `App.store.tsx`。只属于完整版的域（`src/features/` 下的 `p2p`、`plugins`、`browser`、`account/purchase`）只由 `App.tsx` 引入。商店版构建核对源文件、标识，以及用到的词条的键名与显示出来的文字，混入就失败。确实该留下的在 `build-ui.ts` 的 `ALLOWED_MESSAGES` 写明原因。给这些域加词条时沿用已有的键名开头（如 `appPeer`、`appBt`），另起名字而文字又看不出来的不会被拦。

## 2. 目录

```
app/
  nsh.json  App.tsx  App.store.tsx  App.test.tsx  tsconfig.json
  assets/i18n/              sync-i18n.ts 由仓库 assets/i18n 生成（gitignore）
  scripts/                  Bun + TypeScript
  src/shared/               web/src 的具名转出（SharedTs）
  src/bridge/               原生调用封装、事件、类型、测试用假外壳
  src/store/                会话与快照、偏好、主机、派生数据
  src/i18n/                 t()、语言选择、格式化
  src/theme/                令牌读取、强调色派生、动效令牌
  src/ui/                   带样式的组件层，页面只用它
  src/shell/                根视图、底部栏、路由、Sheet 与 Toast 中心
  src/features/<域>/        downloads task newtask selection rss devices account settings search p2p
  android/                  Gradle 工程
  ios/                      Xcode 工程
```

依赖方向：`features → shell 的路由接口 → ui / store → bridge → shared`。`features` 之间不互相导入内部文件，只经各自 `index.ts`。`ui` 不依赖 `store`。

## 3. 桥接规则

- 名称 `域.动作`；参数与返回都是 JSON 对象（无返回为 `null`）。字段 camelCase。
- 失败：外壳以错误消息返回 JSON 文本 `{"code":"…","message":"…","text":"…","data":…}`，事件里带的 `failure` 也是这个形状。`bridge/call.ts` 统一还原为 `BridgeError`。
  - `code` 用协议的错误码拼写（`web/src/lib/rpc/error.ts`），外壳自身再加：`cancelled`、`permissionDenied`、`unsupported`、`notFound`、`ioError`。用户取消是 `cancelled`，界面不提示。
  - `message` 给开发者看，用英文或系统原文，只进日志，任何界面都不显示。
  - `text` 可选，是按当前语言写好、可以直接显示的完整句子。只有外壳比错误码知道得更多（文件名、目录、确切原因）时才给；没有时界面按 `code` 说明（`shell/reasonOf.ts`）。
- 等待用户或长任务的调用由 TSX 传 `timeout: 0`；`core.invoke` 也用 0，超时由 Rust 决定。
- 访问密钥、Cookie、令牌不写日志。已保存的主机密钥只进不出。
- 事件发给当前所有 NSH 视图；TSX 用 `app.ready` 声明已开始监听，外壳在此之前的唤起请求排队。

### 3.1 `host.params`（加载时一次）

```ts
interface LaunchParams {
  platform: "android" | "ios";
  osVersion: string;            // "16" / "27.2"
  apiLevel: number | null;      // 仅 Android
  appVersion: string;
  flavor: "full" | "store";
  surface: "main" | "capture";  // capture = Android 外部下载确认窗
  deviceName: string;
  prefs: Record<string, string | number | boolean>; // 本设备偏好全量
  locale: string | null;        // 应用内选定语言；null = 跟随系统
  systemLocales: string[];
  controls?: string[];                    // 仅 iOS：外壳注册的系统控件，见 §3.12
}
```

### 3.2 会话

```ts
"session.open"   { hostId: string }                 → { sessionId: string }  // "local" 或已保存主机
"session.close"  { sessionId }                      → null
"session.retry"  { sessionId }                      → null
"core.invoke"    { sessionId, method, params? }     → 协议结果 JSON
事件 "wire"      { sessionId, batch: string }       // WireStream::next_batch 的 JSON 数组文本，TSX 负责 parse
事件 "wire.end"  { sessionId }
```

- `session.open` 成功后外壳 attach wire 并立即开始推送；打开失败直接以错误返回。`local` 首次打开时启动内嵌引擎。
- 可同时有多个会话：当前主机一个，新建下载改投目标时临时一个，配对流程用本机一个。同一主机重复打开返回新的 `sessionId`，底层会话由外壳引用计数共享。
- 界面不可见时外壳停止拉取；恢复后继续，积压由 Rust 折叠成快照。应用进入前台 / 退到后台时外壳调用 `FluxCore.setForeground(bool)`，本机主机据此暂停已配对设备的周期探测（#1120）。
- 批内元素见 `native/mobile/src/wire.rs` 的 `WireItem`。任务超过 512 条时 `snapshot` 只带 `taskTotal`，任务表由随后的 `page` 分页补齐（排队位置表同理，看 `queueTotal`），收满总数即完整；期间界面沿用旧表。
- `core.invoke` 走 `HostSession::invoke`，另含 `session.redownloadTask` / `session.categorySaveDir` / `session.importStart` / `session.importCancel` / `session.importAck`。失败时外壳把 Rust `InvokeError.data` 原样放进 `data`：它就是协议的 `RpcErrorData`，确定没有发出的请求带 `dispatchNotDelivered`。
- 会话已关闭时两端都返回 `unavailable`、可重试。底层会话结束后不再共享：同一主机重新打开时新建一个。
- 批量导入：编号全局唯一；`session.importStart` 返回时已登记起始进度（`0 / N`），之后接入的流先收到全部未确认的导入，再收到快照。快照到了还没有某个编号，就说明它不在这个会话里：可能已中止，已创建的任务仍在，重试前先核对任务表。结果一直保留到界面用 `session.importAck` 确认，界面重建后会重新收到。关闭会话会中止远端导入，所以导入一律用 `session.openTarget` 的独立会话，收到 `finished` 并确认之后才关闭。会话失效后，事件流仍等导入有结果才结束。

主机协议版本与应用不同时，`session.open` 以 `protocolIncompatible` 失败。这时改用一条只能更新主机的连接（#1469，`FluxCore.openHostUpdate` 返回 `HostUpdateLink`）：

```ts
"hostUpdate.open"    { hostId }           → { linkId: string; hostVersion: string; hostIsNewer: boolean }
"hostUpdate.check"   { linkId, channel? } → UpdateStatusDto
"hostUpdate.install" { linkId }           → UpdateStatusDto   // 未下载时先下载；随后主机重启，连接结束
"hostUpdate.cancel"  { linkId }           → UpdateStatusDto
"hostUpdate.close"   { linkId }           → null
事件 "hostUpdate.status" { linkId, status: UpdateStatusDto }
事件 "hostUpdate.closed" { linkId }
```

- `hostIsNewer` 为 true 时该更新的是应用，不调用 `check` / `install`。
- `hostUpdate.open` 也以 `protocolIncompatible` 失败，说明版本相差太大、读不到主机版本：提示两端都更新。
- `channel` 省略时用主机自己的渠道。应用是预览版时传 `frontier`，否则主机更新后协议仍可能不同。
- 成功与否以重新 `session.open` 的结果为准：连接结束后每 3 秒重试，最长 3 分钟，不自动重发安装。
- 协议相同的主机不走这条连接：用 `core.invoke` 调 `agent.update.*`，状态读快照的 `update`。

### 3.3 主机名册

```ts
interface SavedHost { id: string; name: string; endpoint: string; linkFingerprint: string | null }
"hosts.list"      {}                                             → { hosts: SavedHost[]; currentId: string } // 不含本机
"hosts.add"       { name, endpoint, accessKey, linkFingerprint?, verify? } → { host: SavedHost }   // 先真实连接再保存；同指纹原位更新。verify: false = 直接保存，只用于连接已报 protocolIncompatible、要存下来再更新主机
"hosts.update"    { id, name?, endpoint?, accessKey?, verify? }  → { host: SavedHost }   // verify: true = 先用新值（缺的用已存的）真实连接，失败则名册不变；省略时主机关机也能改
"hosts.remove"    { id }                                         → null
"hosts.setCurrent" { id }                                        → null
事件 "hosts.changed" { hosts, currentId }
```

沿用现有落盘位置与格式（Android `hosts.remote` + Keystore 别名 `fluxdown.host.secrets`；iOS 钥匙串 `com.fluxdown.app.host-access-key`），覆盖安装后主机不丢。

移除带 `linkFingerprint` 的主机时，外壳随后经本机会话调用 `agent.link.remove`，撤销它对这台手机的信任。失败只记日志，不影响移除。

### 3.4 本设备偏好

```ts
"prefs.set"    { values: Record<string, string | number | boolean | null> } → null  // null 删除
事件 "prefs.changed" { values }
"secure.authenticate" { reason: string } → { ok: boolean }   // 生物识别 / 设备密码；未设置密码时 ok = true
"locale.set"   { tag: string | null } → null
```

沿用现有键名与默认值。外壳会读、由设置页写入的布尔键，默认都是 `true`：`mobile.notify_on_fail`（失败时通知）、`mobile.notify_actions`（通知上的操作按钮）、`mobile.notify_task_progress`（新，仅 Android：每个任务各一张进度卡片，#1351）、`mobile.update_auto_check` 与 `mobile.update_wifi_only`（仅 Android 的应用更新）。其他新键：`mobile.notify_complete_sound_only`、`mobile.clipboard_on_new`、`mobile.delete_behavior`（`ask` / `keepFiles` / `deleteFiles`）、`mobile.speed_unit`（`bytes` / `bits`）、`mobile.export_tree`（授权目录的地址，由外壳写入）、`mobile.export_tree_label`（它的显示名，由外壳写入）、`mobile.export_mode`（`copy` 默认 / `move`）、`mobile.locale`。TSX 自己的界面状态（草稿、最近搜索、视图选项）也放 `prefs`，键以 `ui.` 开头，值为 JSON 文本。

### 3.5 文件与目录

```ts
"files.open"        { path }            → null
"files.openFolder"  { path }            → null
"files.share"       { paths: string[] } | { text } → { completed: boolean }   // 任何一个文件不能分享就整体拒绝，消息里写明文件名
"files.canOpen"     { path }            → { file: boolean; folder: boolean }
"files.pickDirectory" { initial? }      → { path }              // 仅 iOS：系统目录选择，限应用文稿内；Android 由界面用下面几个调用逐级浏览
"files.listDirectories" { path }        → { path, parent: string | null, entries: { name, path }[], access: "ok" | "needsAccess" | "protected" }   // 目录已不存在时列出最近的上级，path 是实际列出的；存储的根目录 parent 为 null
"files.createDirectory" { parent, name } → { path }
"files.checkDirectory"  { path }        → { writable: boolean; needsAccess: boolean; removable: boolean; freeBytes: number | null }
"files.storage"     {}                  → { defaultDir, publicDir: string | null, volumes: { label, path, removable, freeBytes, totalBytes }[] }
"files.pickTorrents" {}                 → { files: { token, name, size }[] }
"files.submitTorrents" { sessionId, tokens, saveDir, queueId, startPaused } → { created: string[]; failed: { name, code, message, text?, data? }[] }   // 失败的形状加上文件名
"files.readText"    { mimeTypes }       → { name, text }          // aria2 / 链接清单导入，上限 4 MiB
"files.exportText"  { name, mime, text } → { completed: boolean }
"export.pickTree"   {}                  → { uri, label }          // Android：SAF 授权目录
"export.clearTree"  {}                  → null
"export.retry"      { taskId }          → null
事件 "export.changed" { items: { taskId, name, state: "waiting"|"copying"|"done"|"failed", copied, total, message?, text?, sourceKept? }[] }
// sourceKept: true：用户选了「移动」，但原文件保留（网盘等无法确认已存妥，或仍在做种）
// 任务记录被清理后，没复制完或失败的条目仍在，界面用 name 显示并可 export.retry
```

### 3.6 权限与系统设置

```ts
type PermissionName = "notifications" | "allFiles" | "localNetwork" | "batteryUnrestricted";
"permission.status"  { name } → { state: "granted" | "denied" | "undetermined" | "unsupported" }
"permission.request" { name } → 同上   // Android 的 allFiles：11 起打开系统的「所有文件访问」页，之前询问存储权限（系统不再询问时打开应用的设置页）；用户返回后才答复
"system.openSettings" { page: "app" | "notifications" | "promoted" | "defaultLinks" | "battery" } → null
"system.openUrl"      { url } → null
"system.leave"        {} → null   // 仅 Android：退到后台，回到打开这里的那个应用
"system.keepAwake"    { on: boolean } → null
"system.background"   {} → { continuedProcessing: boolean; promoted: "on"|"off"|"unsupported"; restricted: boolean }
"tile.request"        {} → { result: "added" | "alreadyAdded" | "dismissed" | "unsupported" }
"clipboard.read"      {} → { text: string | null }
"clipboard.write"     { text, sensitive?: boolean } → null
```

- `clipboard.read` 只在剪贴板里有文字或链接时才读内容；先看类型，复制的是图片时不触发系统的读取提示，返回 `null`。iOS 上有文字但用户不允许读取时报 `unavailable`，`text` 说明可以改用输入框的粘贴，不当成剪贴板为空。
- iOS 由程序读剪贴板时系统会询问是否允许，所以粘贴按钮用外壳注册的原生组件 `fluxdown.paste`（`UIPasteControl`），用户点它不再询问。属性 `background`、`foreground`（颜色）、`radius`、`display`（`"full"` 图标加文字，缺省；`"icon"` 只有图标）；组件事件 `reading {}`（点下按钮，开始读取）与 `paste { text: string | null }`（读到了，没有文字或链接时为 `null`）；从别的设备复制来的内容，两者之间会隔一会儿。按钮文字由系统给出。Android 没有这个组件，用普通按钮加 `clipboard.read`。

### 3.7 唤起

```ts
interface CaptureRequest {
  id: string;
  source: "url" | "share" | "tile" | "shortcut" | "notification" | "browser";
  links: { url: string; fileName: string | null; size: number | null; audioUrl?: string | null }[]; text: string | null;   // size：来源已经知道的字节数；audioUrl：与 url 分开的音轨，下载后合成一个文件，只有内置浏览器会给
  saveDir: string | null; saveDirState: "none" | "ready" | "confirm" | "unwritable";
  userAgent: string | null; referer: string | null; cookies: string | null; headers: Record<string, string>;
  hlsHint: boolean; torrentTokens: { token: string; name: string; size: number }[];
  form?: string | null;                            // 只有内置浏览器会给：要用 POST 提交的 urlencoded 请求体
  file?: { name: string; size: number; inAppFolder: boolean } | null;  // 只有内置浏览器会给：内容由外壳取的文件，见 §3.11；inAppFolder = 还没选过保存位置、会存进应用目录
  suggestedTarget: string | null;   // 扩展名规则命中的设备："cloud:<deviceId>" 或 "link:<指纹>"，供「下载到」预选
  routingError: "captureRoutingContextRequired" | "captureRoutingTargetUnavailable" | "captureRoutingDispatchFailed" | null;
  failure: { code: string; message: string; text?: string } | null;   // 免打扰建任务失败、退回确认时的原因
}
"app.ready"      {} → null
事件 "capture"   CaptureRequest
"capture.done"   { id, result: "created" | "dismissed" | "failed" | "uncertain" } → null  // capture 窗据此收尾并回到来源应用
事件 "capture.settled" { result: "created" | "sent" | "uncertain", hostId, taskId: string | null, target: string | null }  // 免打扰的结果，供 Toast
事件 "open"      { target: "task", hostId, taskId } | { target: "downloads", hostId } | { target: "selection", hostId, requestId } | { target: "export", hostId } | { target: "update" } | { target: "browser", url: string | null }  // browser 仅 Android：从桌面图标或其他应用的链接进入
事件 "lifecycle" { visible: boolean }
```

免打扰（`download.silent_download`）与按扩展名选设备（`download.capture_device_rules`）由外壳在 TSX 之外完成；只有需要确认或失败时才发 `capture`。

外部链接的解析规则，两端一致：

- `url` 有多行、且每行都是完整的 http(s) 链接时，拆成多条。有一行不合格就把整段原文放进 `text`、`links` 为空，由用户修改，不悄悄漏掉某一行。
- http(s) 与 ftp 链接含空格时转为确认。完整版的 magnet、ed2k 允许含空格（文件名里常见），仍可自动建任务。
- 有未知字段或重复字段时不自动建任务，转为确认。
- 重复的链接只留一条。
- 认不出的链接和不支持的协议：把原文放进 `text`、`links` 为空，由新建下载面板说明原因，外壳不另外提示。
- 只有 `text` 的请求一定要用户修改，外壳不等主机连上，立即发 `capture`。

以上说的是来源直接交来的地址（`VIEW`、`fluxdown://download` 的 `url` 字段）：只要不合格就整段交给用户确认，后面跟的是标题或说明也一样。

系统分享进来的文字（Android 还有磁贴读到的剪贴板）另按下面的规则，两端一致，与界面共用用例 `app/src/features/newtask/__tests__/text-links.json`：

- 取链接之前去掉零宽字符（U+200B、U+200C、U+200D、U+2060、U+FEFF）。链接到空白或中文标点为止。
- 免打扰遇到下面任一种情况不自动建任务，转为确认（用例里的 `confirm`）：
  - 还有没取走的网址，不论什么协议，如 `thunder://`、`sftp://`。
  - 有一行以 `curl`、`aria2c`、`wget` 开头，前面可以有 `$ `，后面可以有 `.exe`，不分大小写。句子中间提到不算。
  - 链接没有取全：http(s)、ftp 链接带 `?` 且停在空白处，从那里到中文标点、下一个网址或行尾为止含有 `&`、`=` 或扩展名；或 ed2k 缺少结尾。链接超过长度或条数上限时也算。
  - http(s)、ftp 链接自身没有扩展名（主机名里的不算），同一行里它后面、下一个网址之前的文字却有，不论中间隔着空白还是中文标点，如 `https://files.example/My Holiday Video.mp4`。文件名在链接前面、在另一行，或链接自身有扩展名时不算。
- 其余的标题、说明文字不影响，照常直接建任务。
- 需要确认时 `text` 是没有改动过的完整原文，`links` 只是外壳取到的部分；两者不一致时界面以 `text` 为准重新识别。这时即使各链接命中不同设备也只发一个 `capture`，命中的设备不止一个时 `suggestedTarget` 为 `null`。
- 链接都已取全、只因命中不同设备而分成几个 `capture` 时，`text` 为 `null`，每个只管自己的 `links`。

点单个任务的完成通知：iOS 进任务详情（`task`）。Android 上，成品是本机的单个文件且有应用能打开时，外壳直接打开它，不发 `open`；其余情况，以及点按时文件已不在，进任务详情，后者由外壳用系统 Toast 说明。汇总通知点开后是 `downloads`。完成后复制失败时，外壳按原因各发一条通知（仅 Android），点开后是 `export`，即「完成后复制」页；重试或存好后自动撤回。插件类选择（`variant`、`plugin`）只在界面里答复（仅完整版登记）：应用在前台时由选择面板处理；两端都不发通知，也不代为答复，不在前台期间到时间的由主机按默认处理。任务重试或重新下载后，外壳撤回它之前的完成与失败通知。任务记录被删后，失败通知撤回；完成通知只在成品也已从这部手机上删除时撤回：自动清理只删记录，用户那时可能还没看到通知。成品在其他主机上、完成后会被移走，或所在存储卡没有挂载时无从判断，完成通知保留。

`capture.done` 的 `uncertain`：请求已经发出，没有等到答复，用户先关了窗口。只有独立的外部确认窗（Android）会发：窗口关掉后界面随之结束，由外壳说明可能已经送到。应用内的面板（含内置浏览器触发的，以及 iOS）这时发 `failed`，结果由界面自己提示，外壳不另外说。两种结果都不释放种子文件。界面把没有答复的请求编号存在本机，再提交同一个链接时先问清，不会重复建。

外壳一次只发一个 `capture`，收到它的 `capture.done` 再发下一个。浏览器批量下载会逐条唤起：上下文完全相同的相邻唤起由外壳合并成一个请求，各链接保留自己的文件名，共用同一份 Cookie、请求头等。

`suggestedTarget` 与 `routingError` 沿用协议 `PendingCaptureDto` 的字段名、取值和含义，取值本身就是词条键；界面复用 shared 的 `captureAllowsRemote` 等规则。

- 来源应用指定了保存目录时不匹配扩展名规则，两个字段都为 `null`。
- `captureRoutingContextRequired`：请求带有不能发给其他设备的设置（Cookie、请求头等）。`suggestedTarget` 为 `null`。
- `captureRoutingTargetUnavailable`：命中的设备现在不可用。保留 `suggestedTarget`。
- 当前主机是其他设备、规则命中的却是这部手机时，不下发，直接在本机主机建任务；请求带 Cookie、请求头等也可以。规则与免打扰开关取当前主机的偏好，保存目录、分类、队列等取本机的，`capture.settled` 的 `hostId` 为 `local`、`target` 为 `null`。本机主机没连上时为 `captureRoutingTargetUnavailable`；其他需要确认的情况只给 `suggestedTarget`。认法：`link:` 比较当前主机访问密钥 `fdl1.<本机指纹>.<校验>` 的中间一段；`cloud:` 比较本机会话里 `isCurrent` 的云设备。
- `captureRoutingDispatchFailed`：已尝试下发，并且确定没有送达。保留 `suggestedTarget`。
- 无法确认是否送达时不发 `capture`，避免重复下发；改发 `capture.settled`，`result` 为 `uncertain`。
- `capture.settled` 只发给可见的界面。没有可见界面时，三种结果都由 Android 外壳用系统 Toast 提示：`mobileDownloadStarted`、`dispatchedToDevice`、`dispatchDeliveryUncertain`。连续唤起时，后一条替换前一条，不排队。

### 3.8 通知

```ts
"notify.test" {} → { delivered: boolean }
事件 "notify.completed" { hostId, taskId, fileName }   // 应用在前台时代替系统通知
```

通知与前台服务读取 `prefs` 与当前主机快照，由外壳独立完成。需要的文案由外壳从同一份 i18n 词条取。

通知里的「全部恢复」不启动已停止的队列，也不批量重放表单提交的下载；有任务因此仍停着时，外壳提示还剩几个以及原因。

### 3.9 应用更新（Android full；其余平台 `unsupported`）

```ts
"update.status"  {} → AppUpdateStatus        // native/mobile/src/update.rs 的 DTO（camelCase），外加 installerClosed: boolean
"update.check" | "update.download" | "update.cancel" {} → AppUpdateStatus
"update.install" { confirmed?: boolean; chooser?: boolean } → { result: "handedOff" | "needsConfirm" | "rejected"; activeDownloads?: number; reason?: string }
"update.setChannel" { channel } → AppUpdateStatus
"update.skip"    { version } → null
事件 "update.changed" AppUpdateStatus
```

`installerClosed`：安装程序的界面已关闭，应用没有被替换。这不等于安装失败，有些安装程序关闭界面后仍在后台安装。界面据此提供两个动作：重新安装（再次调用 `update.install`），以及换用其他安装程序（`chooser: true`，由系统选择器挑选）。两者都用已下载的安装包，不重新下载。

### 3.10 局域网、图片、诊断

```ts
"lan.browse.start" {} → null；"lan.browse.stop" {} → null
事件 "lan.found" { devices: { name, address, fingerprint: string | null }[]; error: string | null }  // iOS NWBrowser；Android 只持组播锁，设备来自 agent.link 事件
"image.pickAvatar" {} → { token, dataUrl, width, height }   // dataUrl：方向摆正、最长边 1024 的预览；width / height：将要上传的图片摆正后的尺寸，裁剪框按它换算（通常等于原图；转码时可能先缩小）
"image.avatarData" { token } → { data: string }             // 上传用的字节 base64，供 agent.profile.setAvatar；PNG / JPEG / WebP / GIF / BMP 原样，其他格式（如 HEIC）转为 JPEG
"qr.encode" { text } → { dataUrl }
"qr.share"  { text, name } → { completed: boolean }   // 把二维码画成白底 PNG（带留白，边长不小于 720 像素），用系统分享面板发出；name 是不带扩展名的文件名
"diagnostics.collect" {} → { device: Record<string, string>; report: string }
"diagnostics.exportLogs" { sessionId: string | null } → { completed: boolean }   // null = 本机：引擎打不开时没有会话，外壳直接读磁盘上的日志
"diagnostics.sharedLogs"     {} → { state: "needsPermission" | "available" | "unavailable", folder: string }   // 仅 Android：脱敏日志持续写进共享目录，应用打不开时用户也能取到
"diagnostics.pickSharedLogs" {} → 同上   // 先建好 folder；授权还在时就此恢复，否则打开停在它上面的系统目录选择器，用户确认即授权，取消时删掉这次新建的空目录。选了别的目录以 invalidArgument 拒绝，text 写明该用哪个。Android 10 及更早先申请存储权限，没给以 permissionDenied 拒绝。界面可见时重读状态，没有变化事件
"log.write" { level: "warn" | "error", message } → null
```

`diagnostics.collect` 的 `device` 是供界面判断与翻译的固定标识，不是文案；布尔写作 `true` / `false`，取不到的键不出现。`report` 是可直接复制的纯文本。两者都不含链接、文件名、主机地址与凭据。

| 键 | 值 |
|---|---|
| `app`、`appVersion`、`model`、`os`、`abi` | 原文 |
| `notifications` | `enabled` / `disabled` / `channelsBlocked`（Android 有类别被关） |
| `powerSave`、`lowRam` | 布尔 |
| `storageDir`、`storageWritable`、`storageFreeBytes` | 本机任务的保存目录；布尔或 `timeout`；字节数 |
| `network` | `none` / `wifi` / `cellular` / `wired` / `other` |
| `networkValidated`、`metered`、`dataSaver`、`vpn`、`ipv4`、`ipv6` | 布尔。iOS 的 `metered` 取「昂贵网络」，`dataSaver` 取「低数据模式」 |
| `engine` | `live` / `connecting` / `stale` / `failed:<错误码>` |
| 仅 Android：`sdk`、`rom`、`batteryUnrestricted`、`backgroundRestricted`、`standbyBucket`、`memoryClassMb`、`linkMagnet`、`linkEd2k`、`linkTorrent`、`apkInstaller` | 链接类：`this` / `ask` / `missing` / 其他应用包名 |
| 仅 iOS：`backgroundRefresh`、`localNetwork` | `enabled` / `disabled` / `restricted`；`granted` / `denied` / `undetermined` |

### 3.11 内置浏览器（Android）

界面见 DESIGN §16。网页由外壳注册的原生组件 `fluxdown.browser` 承载，每个活跃标签页一个 `android.webkit.WebView`。不用 NSH 自带的 `<WebView>`：它把下载存进应用目录，也不提供请求观察、Cookie 与权限回调。地址栏、标签页、资源列表、书签与历史都在 TSX。

```ts
// nativeComponent("fluxdown.browser", …)
interface BrowserProps {
  tabId: string; url: string | null; active: boolean; incognito: boolean; desktopSite: boolean
  resourceVersion: string | null  // 挂载时界面已合并并保留的最后一批资源的版本，无缓存传 null
  underGlass: boolean  // 上面浮着玻璃（菜单、提示条）。期间外壳给网页单独的硬件图层，否则玻璃取样会让网页整片闪没；常驻图层则让每一帧都变慢
}
interface BrowserResource {
  id: string; url: string; kind: "video" | "audio" | "hls" | "dash" | "file";
  name: string | null; mime: string | null; size: number | null;
  width: number | null; height: number | null; durationMs: number | null; protected: boolean;
  audioUrl: string | null;  // 声音在另一个文件里；下载时两个一起取，合成一个
  group: string | null;     // 相同的是同一个视频的几种画质；网页自己给出的，只在本页内有意义
  standalone: boolean;      // 主框架脚本见过这一项且没有把它当别的条目的音轨：别的条目的 audioUrl 指向它时仍单独列出。只凭请求看到的不算；主框架后来报了配对则变回 false 并随 resources 重发
}
interface BrowserScript {   // 插件声明的一条页面脚本，字段同协议 PluginPageScriptDto，加上源码
  identity: string; id: string; version: string; matches: string[]; excludeMatches: string[];
  runAt: "document_start" | "document_end" | "document_idle"; world: "isolated" | "main"; allFrames: boolean; code: string;
}
组件事件 navigation  { url, title, loading, progress, canGoBack, canGoForward, security: "secure" | "insecure" | "invalid" } // progress 0–100
组件事件 resources   { documentId: string; version: string; previousVersion: string | null; reset: boolean; added: BrowserResource[] } // 合并后每 300 ms 至多一次
组件事件 download    CaptureRequest                                      // source = "browser"
组件事件 openTab     { url, foreground: boolean }                        // 网页迟迟不来时（约 400 ms）先发，此时还不知道是网页还是文件
组件事件 close       { blank: boolean }                                  // 请界面关掉这个标签页；blank = 从未显示过网页，只触发了下载
组件事件 longPress   { link: string | null; image: string | null; imageInMemory: boolean; media: string | null; text: string | null } // imageInMemory：图片是网页在内存里生成的，image 只是凭据，只能原样交给 browser.download
组件事件 mediaTap    { urls: string[] }                                  // 点了视频上的下载按钮；这个视频正在用的地址，认不出时为空。网页可伪造：用户刚碰过网页、这次触碰还没换来过下载才发，并限频
组件事件 scriptCall  { id, identity, url, message: string }              // 隔离环境里的插件脚本调用 fluxdown.*；message 是 JSON，url 由外壳给出，不取脚本自报的
组件事件 external    { id, url, appLabel: string | null, mainFrame: boolean, byUser: boolean } // mainFrame = false：由内嵌的框架发起，多为广告；byUser：这次跳转由点按引起，拒绝过也照样询问
组件事件 scroll      { direction: "up" | "down" | "end" }                // 只在方向变化时发；`down` 只算手指、滚轮或按键引起的滚动
组件事件 fullscreen  { on: boolean }
组件事件 findResult  { index: number; count: number }                    // 计数完成时发，index 从 0 起
组件事件 error       { code: "dns" | "connect" | "timeout" | "certificate" | "http" | "crashed" | "other"; message; text?; url }
组件命令 load {url} · reload · stop · back · forward · find {text} · findNext {forward} · clearFind
         · proceedCertificate · openExternal {id, allow} · exitFullscreen
         · scriptReply {id, reply: string} · addMedia {items: { url, title: string | null, mime: string | null }[]} · syncResources

// 标签页没有组件时代替组件事件，只发给主界面；标签页已经 closeTab 之后仍可能收到 browser.captured
事件 "browser.captured" { tabId, request: CaptureRequest }
事件 "browser.closed"   { tabId, blank: boolean }

"browser.available" {}                         → { available: boolean } // 有没有可用的系统 WebView；不载入它，启动时可调，决定入口是否出现
"browser.features"  {}                         → { incognito: boolean; proxy: boolean; pageSniffer: boolean; pageScripts: boolean; webViewVersion: string } // 会载入 WebView，进入浏览器时再调
"browser.download"  { tabId, items: { url: string; fileName: string | null; size: number | null; referer?: string; headers?: Record<string, string> }[] } → null // 用户在资源列表与长按菜单里点了「下载」，或插件脚本要求下载
"browser.links"     { tabId }                  → { links: { url: string; text: string; tag: string }[] } // 本页（含内嵌框架）里的链接，去重后最多 5000 条
"browser.configure" { sniffer: string }        → null                    // 嗅探脚本的配置（JSON 文本，形状见 app/scripts/sniffer/config.ts），之后打开的网页生效；最长 1 MiB
"browser.setScripts" { scripts: BrowserScript[] } → null                 // 整体替换用户已同意的插件脚本，之后打开的网页生效
"browser.closeTab"  { tabId }                  → null                    // 删除该标签页保存的状态
"browser.clearData" { cookies, storage, cache } → null
"browser.saveFile"    { id } → { hostId, taskId }   // 保存 CaptureRequest.file；任务总在本机主机上，失败后可以再试
"browser.discardFile" { id } → null
"browser.entry"          {} → { isDefault: boolean; icon: boolean }  // 是不是默认浏览器；桌面上有没有单独的图标
"browser.requestDefault" {} → 同上                   // 请用户设为默认浏览器，用户处理完才返回
"browser.setIcon"        { on: boolean } → 同上
```

- 组件销毁后网页由外壳暂停并留着，同一 `tabId` 的新组件直接接手（表单、播放进度都在），并重新收到当前的 `navigation`、`error`、`fullscreen`。组件里的加上留着的最多 3 个，超出时从最久没用的开始释放；`closeTab`、界面销毁、系统内存紧张时也释放。
- `resources` 的 `documentId` 在新建 WebView 和每次换页（含页内切换内容）时分配，`version` 是进程内递增的定宽十进制串，按字典序比较。两者只在内存里用。新旧组件重叠时界面只接收新组件的资源，忽略重复和迟到的批次。不同 `documentId` 不能沿用勾选和画质，即使资源 id 重复。
- `reset: true` 发全部，空页也发，`previousVersion` 为 null。增量的 `previousVersion` 必须等于界面已合并的同一页的版本，否则界面撤销确认，发 `syncResources` 要求下一批全量恢复。接手时仅当 `resourceVersion` 等于当前页最后发出的 `version`、没有待发变化且上次全量后外壳没因容量淘汰过资源，才省略资源事件。界面会保护勾选项，淘汰结果可能与外壳不同，重挂时用全量校正。
- 网页释放后状态由外壳按 `tabId` 保存在内存里，同一 `tabId` 再次创建时恢复；进程结束后没有状态，按 `url` 打开。
- `url` 只是初始地址，之后换地址用 `load`。`openTab` 的新标签页要原样使用事件里的 `url` 并在事件发出后 15 秒内创建，才能接上网页打开的那个窗口。
- `close`：界面关闭该标签页，回到打开它的那一页，再调 `browser.closeTab`。`blank` 为 `false` 时，是由网页打开的标签页调用了 `window.close()`，或用户在接连弹出的对话框里选了「关闭标签页」。`blank` 为 `true` 时没有内容可留：没有来源标签页就换成新的空白标签页，也不再保存这个地址；同一次下载需要确认时先发 `download` 再发 `close`。
- 标签页没有组件时，`download` 与 `close` 立即改发 `browser.captured` 与 `browser.closed`，不等下一个组件。例外：已发 `openTab`、还没有组件接手的窗口，外壳不知道它的 `tabId`，`download` 从来源标签页发出，`close` 在接手后发。界面还没收到 `openTab` 就关闭的窗口直接丢弃。
- 免打扰由外壳直接建任务并发 `capture.settled`；需要确认或失败时才发 `download`。外壳不等上一个处理完就会发下一个，由界面排队；每个处理完同样发 `capture.done`。
- `navigation.url` 在加载中是正在打开的地址；从未显示过网页、又没有在加载时为空串。
- 「仅本次继续」按数据分区（普通 / 无痕）与主机记在内存里，随该分区最后一个网页释放而清除。别的标签页首次访问同一主机时仍先发 `error`（`certificate`），`security` 一律为 `invalid`。
- 用户在 HTTP 登录框里填过的账号只记在内存里，无痕标签页全部关闭或 `clearData { cookies: true }` 时清除；下载同源地址时 `headers` 带 `Authorization`，与 Cookie 一样算登录信息，发往其他主机前要确认。
- 网页接连弹出对话框时，从第 3 个起可选「不再显示」或「关闭标签页」。用户拒绝过的相机、麦克风、位置，在离开该网站或用户自己刷新之前直接拒绝。
- 显示无痕标签页时最近任务里没有网页截图；Android 12 及以下同时不能截屏。
- `browser.download` 由外壳补齐 Cookie、Referer、UA，与网页触发的下载走同一条路，每项单独决定能否免打扰。需要确认的在全部处理完后发 `download`：上下文相同的合成一个，不同的分几次。`fileName` 为空时由外壳识别；没有扩展名时从链接补上。`size` 是界面显示的字节数，为 `null` 时用外壳已知的；播放清单的大小是清单自己的，请求里一律为 `null`。地址不能下载时整次以 `invalidArgument` 失败，什么都不建。
- 只有网页里才有的文件（`blob:`、`data:`，以及带文件、内容过大或不是 urlencoded 的表单换来的文件）：网页脚本 `app/scripts/sniffer/files.ts` 一段一段交出，外壳立即写成临时文件，不等用户确认，因为网页随时可能跳走。请求里 `links` 为空、`file` 是名字与大小，界面用 `browser.saveFile` 或 `browser.discardFile` 答复 `id`，不发 `capture.done`。写完后经 `FluxCore.page_file_*` 移进本机主机的保存目录；其他主机收不到这类文件。
- 提交 urlencoded 表单换来的文件：请求带 `form` 与 `Origin`，引擎用 POST 重新请求。界面不去探测它，并且逐个用 `daemon.task.create` 建任务（`createMany` 不收 `method` 与 `body`）。不能下发到只收链接的设备。
- 仍取不到时（网页已经离开，或系统 WebView 不支持网页脚本）：`links` 为空，`failure.code` 是 `unsupported`，`failure.text` 说明原因，`referer` 是所在网页。
- 其他应用的链接与桌面图标经清单里的别名 `com.fluxdown.app.BrowserLinks`、`com.fluxdown.app.BrowserLauncher` 进入，两个名字发布后不能改。前者必须写在 `ExternalBrowserCompatActivity` 之前：两者匹配程度相同，成为默认浏览器后系统取第一个。`system.openUrl` 在本应用是默认浏览器时交给其他浏览器。
- `error.message`：`http` 是状态码，`certificate` 是 `expired` / `notYetValid` / `hostMismatch` / `untrusted` / `dateInvalid` / `invalid`。出错时外壳隐藏网页，由界面说明。
- 本设备偏好 `mobile.browser_third_party_cookies`、`mobile.browser_popups`（布尔，缺省 `false` 即拦截），外壳读，设置页写。
- `browser.features` 的 `proxy`：网页能否与下载走同一个代理。没有指定代理时为 `true`；系统不支持，或 WebView 用不了当前代理（带密码的 SOCKS）时为 `false`。跟随这台手机的代理设置，与当前主机无关。
- 资源识别用扩展的现成代码：`fluxDown/page/hooks.ts` 及其规则由构建脚本打成单个脚本，在文档开始时注入；请求观察（`shouldInterceptRequest`）只记录、恒返回 `null`，不改写流量。规则由界面组合后经 `browser.configure` 交来：官方与社区规则取自 `agent.sniffRules.query`，插件规则取自 `daemon.plugin.sniffRules`，都向本机主机取；没有取到时用随包快照。
- `audioUrl` 由外壳按 `url` 从已发现的资源里补进下载请求，`browser.download` 不用带。带它的链接逐个用 `daemon.task.create` 建任务（`createMany` 不收），不能下发到只收链接的设备。
- Service Worker 自己拼出来的下载（地址是 http(s)，服务器上并没有）同时满足才认定：地址在网页上报的作用域内；系统 WebView 看得到 Worker 发出的请求；网页与 Worker 的 `shouldInterceptRequest` 都没有见过这个地址（在回调线程当场记下，一条记录只对应一次下载）；顶层没有发到网络上、还没换上来的跳转；不是表单结果；不是带 `download` 的链接。任一不满足就直接交给引擎，**绝不向网页试探**：一次性下载地址经不起多请求一次。认定后由同源、被 Worker 接管的网页再要一次内容；取不到按「只有网页里才有的文件」说明，不交给引擎。Service Worker 发出的请求没有所属标签页，按来源归给正在运行的同源网页。已知例外：内嵌框架里的下载重定向到作用域内的地址、以及 navigation preload 不触发请求回调时，会被当成合成，网页多请求一次（一次性地址会被用掉）。
- 资源的音轨、名称与分组按上报框架认定（监听器回调给出的来源与是否主框架，不取消息内容）：已经写下的只有主框架或写下它的来源能改；主框架脚本见过的项，别的来源的内嵌框架不能往上添，也不能把它当音轨收起（外壳不删，界面按 `standalone` 也不收起）。
- 插件页面脚本：`isolated` 的每个插件一个独立环境（名字 `fd.<identity>`，`@` 换成 `.`），与网页和其他插件的变量互相看不见；`main` 的在网页自己的环境里运行，没有 `fluxdown`。消息监听按环境注册，来源插件由外壳认定。`fluxdown.*` 的校验与限流用扩展的 `fluxDown/background/page-scripts/bridge.ts`，在界面里运行。系统 WebView 没有 `JS_INJECTION_IN_FRAME_AND_WORLD` 时 `pageScripts` 为 `false`，一律不运行。无痕标签页不运行插件脚本。注入范围由外壳按 `matches` 交给 WebView：不写端口的 `matches` 只匹配默认端口，而清单又不允许写端口，所以非默认端口的网站在手机上不运行页面脚本。
- `scriptCall` 在标签页没有组件时直接丢弃，外壳答复失败；每个 `id` 只答复一次。
- 网页发来的内容一律不可信：外壳校验来源、长度与字段，只当作候选，不据此执行动作。
- `allowFileAccess`、`allowContentAccess` 关闭，禁止混合内容，保留安全浏览；不用 `addJavascriptInterface`。
- 必须处理 `onRenderProcessGone` 并返回 `true`，否则网页崩溃会带走下载进程。
- 进程内只有浏览器使用 WebView，因此不可见时可用 `pauseTimers()` 整体暂停。
- 完整网址、Cookie、历史不写日志。
- 浏览历史由界面写进 `${dataDir}/browser/history`（`nsh.json` 的 `fs` 只授权这个目录），进入浏览器时才读。不放本设备偏好：那份文件启动时整份读入，改一项就整份重写。
- 依赖 `androidx.webkit` 1.18.0（用户 2026-12-24 批准，随浏览器阶段加入）：文档开始注入、带来源校验的消息、代理覆盖、无痕数据分区。每项能力都先查 `WebViewFeature.isFeatureSupported`；手机的系统 WebView 不支持时由 `browser.features` 如实返回，界面不显示对应入口，视频识别退回请求级。

### 3.12 系统控件（iOS）

外壳注册的 UIKit 控件，界面用 `nativeComponent("fluxdown.<名字>", …)` 放进布局。`host.params.controls` 列出注册了哪些名字；没有列出的由 `ui/` 自绘，所以 NSH 开发宿主与 Android 不用注册。

| 名字 | 控件 | 属性 | 事件 |
|---|---|---|---|
| `switch` | `UISwitch` | `checked`、`enabled`、`tint` | `change { checked }` |
| `segmented` | `UISegmentedControl` | `titles`、`selected`（序号，-1 为没有选中）、`enabled`、`fontSize` | `change { selected }`、`measure { width }` |
| `slider` | `UISlider` | `position`（0 到 1）、`enabled`、`tint` | `change { position }`、`end { position }` |
| `stepper` | `UIStepper` | `value`、`range: { min, max, step }`（没有上限时 `max` 为 `null`）、`enabled` | `change { value }`、`end { value }` |
| `time` | `UIDatePicker`，compact | `minutes`（当日第几分钟）、`tint` | `change { minutes }` |

- 值由界面说了算。用户操作后控件已经显示新值；界面处理完事件，用命令 `show` 送回此刻的值，参数与属性同名。界面没有采纳（先弹确认、保存失败）时，控件由此回到原处。要等主机答复的改动因此必须先在界面上生效，失败再恢复，否则控件会先弹回再跳过去。
- 手指还按着滑杆或步进器时，外壳不理会送来的值；松手发 `end`，界面随后再送一次。
- `tint` 是十六进制颜色。从右到左由容器的方向决定，不另设属性。
- 读屏：`switch`、`slider`、`stepper` 的名称、状态与增减由界面写在外层，合成一项；`segmented` 的各段与 `time` 的时刻由系统读，界面只给这一组的名称。
- 系统分段控件放不下文字时只会截断。`measure` 报告各段都写全要多宽，界面据此换成竖排，页内分段换成横向滚动的标签。

### 3.13 插件界面（仅完整版）

插件自带的界面是一份 NSH bundle，PC、Web、手机运行同一份。手机上每个界面是一个独立的 NSH 引擎，由外壳注册的原生组件 `fluxdown.plugin` 承载；协议、权限、跳转等规则全在 TSX（与 Web 共用 `web/src/pages/plugins/nsh/bridge.ts`），外壳只负责落盘、授权和转发。应用与宿主之间的契约是 `packages/plugin-ui/src/protocol.ts`。

```ts
interface StagedFile { path: string; encoding: "utf8" | "base64"; data: string }  // 相对路径，"/" 分隔

// 把插件包写进应用缓存目录；同一 key 整个替换。base = "gpui"：运行时接在 entry 内容之后（旧桌面脚本）
"plugins.stage"  { key: string; entry: string; base?: "gpui"; files: StagedFile[] } → null
"plugins.staged" { key: string }                                                     → { staged: boolean }
// 删除这些数据归属的界面存储与已落盘的包（插件卸载、主机移除之后）
"plugins.forget" { scopes: string[] }                                                → null

组件 fluxdown.plugin
组件属性 app: string           // "portable" = 随包的可移植视图渲染器；其余是 plugins.stage 的 key
组件属性 scope: string         // 数据归属 `<hostId>/<identity>`；空串 = 不保留存储
组件属性 capabilities: string  // NSH 能力授权，JSON 文本；外壳只接受 §3.13 列出的键
组件属性 params: string        // PluginParams，JSON 文本；只在载入时读取
组件属性 active: boolean       // 在最上面那一页；false 时 Android 不让它接系统返回，iOS 不理会
组件事件 call  { id: string; name: string; data: unknown }   // 应用的 host.call / host.post
组件事件 error { message: string }                           // 起不来或已停止，不会再有画面
组件命令 reply { id: string; value?: unknown; error?: string } · send { name: string; data: unknown }
```

- 属性凑齐后只载入一次，之后改 `app`、`params` 不重新载入；要重来就换 `key` 重建组件。
- `key` 含主机、插件、视图与包修订号，由 TSX 拼；外壳把 `key` 与 `scope` 哈希成目录名，不直接当路径。`path` 含空段、`.`、`..`、反斜杠、冒号或以 `/` 开头时整次拒绝（`invalidArgument`）。单个包的内容不超过 4 MiB（同 `daemon.plugin.ui.package`）。
- 能力只能来自外壳写在 `entry` 旁的 `capabilities.json` 与同一份授权上限；包里任意层级、不分大小写的 `capabilities.json`、`app.json`，以及 `assets/nsh-updater.json`（签名更新会替换正在运行的代码）都丢弃。允许的键：`host`（固定 `fluxdown.*`、`portable.*`）、`network.hosts`、`openUrl`、`audio`、`clipboard`、`picker`、`homeDir`。`clipboard` 放开读取，TSX 只在插件装在本机且有 `desktop` 权限时给；写入一律经 `fluxdown.copy`。不给 `fs`、`webview`、`network.sockets`：应用目录里有数据库与凭据。
- `base: "gpui"` 时 `entry` 是 TSX 把包内全部脚本合成的一个文件（`features/plugins/legacy/link.ts`），其余资源放在 `assets/<包内路径>`。
- 组件只转发已知的调用名（`protocol.ts` 的 `HostCalls` 与 `HostPosts`），未知的由 NSH 直接拒绝。
- 每个组件的内存上限 256 MB。插件界面出错只影响自己，外壳不自动重载，由 TSX 显示原因与「重新打开」。引擎停机立即发 `error`；其他报错只在界面从没画出过内容、且 1 秒后仍没有时才发（入口顶层抛错时 NSH 只给文字，不给类别）。
- 系统返回先交给正在显示的插件界面（关它自己的对话框、退它自己的页），它不处理才轮到应用。
- 存储与主机绑定：两台主机上的同名插件互相看不到对方的数据。图片缓存同样按 `scope` 分开；`scope` 为空时存储用一次性目录，图片不缓存。

## 4. TSX 侧接口

```ts
// bridge/index.ts
native.<域>.<动作>(args)            // 与上表一一对应的带类型封装
class BridgeError extends Error { code: string; data?: unknown }
createFakeHost(overrides?)          // 供 nsh test；内存实现 + 样例快照

// store/index.ts
session.hostId() / session.sessionId() / session.phase()  // "connecting"|"syncing"|"ready"|"stale"|"failed"
session.error() / session.readonly()
session.switchTo(hostId): Promise<boolean>                  // 是否换过去了；失败留在原主机，原因在 hosts.failure(hostId)
session.rpc                         // createAgentMethods / createDaemonMethods / createSystemMethods 的实例
session.openTarget(hostId, { own? }): Promise<TargetSession> // 临时会话，不载入任务表，用完 close；own：当前主机也另开一条，批量导入用
session.importUpdate(id) / session.importAck(id)            // 批量导入的进度或结果 / 已处理，不再保留；TargetSession 上同名
session.onTaskActivity(taskId, listener)                    // 任务日志的推送，随组件结束；收到 null 时自己补取一次
agent(), daemon()                   // 快照访问器（可能为 null）
task(id), taskRuntime(id)           // 细粒度访问器：只在该任务变化时更新
groupTaskIds(groupId)               // 任务组的成员 id；只在成员增减时更新
queueCount(queueId)                 // 队列的 { total, unfinished }；没写队列的任务算主队列；只在数目变化时更新
startableTasks(queueId)             // 队列里等待中与已暂停的任务，次序不定；只在它们变化时更新
hosts.list() / hosts.current()
hostUpdate.of(hostId)                                       // 协议不同的主机：{ stage, hostVersion, status, error } | null
hostUpdate.start(hostId) / hostUpdate.cancel(hostId)        // 流程见 §3.2；连接横幅与设备页共用
prefs.get(key, fallback) / prefs.set(key, value)            // 落盘失败恢复原值，由壳层统一提示
prefs.save(key, value): Promise<boolean>                    // 同 set，失败由调用处就地说明
settings.value(key) / settings.set(key, value)              // daemon 与 agent 键统一入口：乐观值、修订冲突重放、失败回滚
downloads.follow(visible)                                   // 用到下面几项的组件先调用一次；看不见时不更新
downloads.history() / panel() / loading()                   // 历史的行 / 传输面板的任务 id / 还没整理完
downloads.view(key) / group(groupId) / count(status)        // 一行的内容 / 任务组汇总 / 某个状态的任务数
downloads.filters() / setFilters(change) / order() / setOrder(change)
downloads.search(text, limit) / keys()                      // 全表查找 / 列表里全部任务的键，「全选」用

// i18n
t(key, params?)；setLanguage(tag | null)；languages；fmt.bytes / fmt.speed / fmt.duration / fmt.date / fmt.relative

// shell/router.ts
router.tab() / router.setTab(tab)
router.showDownloads()                     // 切到下载列表，去掉盖住它的页
router.showFeeds()                         // 同上，订阅列表
router.open(route, tab?)                   // 从根页打开：手机推入，平板换右栏
router.push(route) / router.pop()          // 二级页再进一层 / 返回
router.replace(from, to)                   // 原位换掉打开着的一页，不播放转场
router.detail()                            // 平板右栏里的路由，列表据此标出选中行
router.present(sheet) / router.dismiss()   // 全局 Sheet，同时最多一个；排队由 shell 处理
toast.show({ text, tone?, action? })
toast.showRevocable({ … })                 // 同上；说的事已经处理时调用返回的函数收回，已换成别的提示时不动
confirm({ title, message?, actions })      // 系统确认框；返回选中的动作 id，取消为 null
openPage(url) / openOutside(url)           // 看来源网页：有内置浏览器时在应用里打开；后者固定交给系统浏览器
openInBrowser(url?) / browserAvailable()   // 内置浏览器；后者为 false 时不出现任何入口

// shell/HostScoped.tsx、shell/page.ts：内容属于某台主机
<HostScoped>{() => <Page … />}</HostScoped>  // 页面：换主机后按新主机重建，转屏不重建
registerSheet(name, C, { hostScoped: true }) // 面板：换主机就关闭，还在排队的取消
usePageHost()                                // 在上面两种内容里取所属主机：hostId / name() / data / rpc / settings
usePageDraft(key, save)                      // 没提交的输入：转屏保留，真正离开页面时提交一次
usePageLeave(key, run)                       // 真正离开页面时调用，在草稿提交之后
<HostUnreached />                            // 从没连上过的主机：原因与重试。HostScoped 里的二级页自动换成它

// shell/PasteButton.tsx
<PasteButton onPaste={(text) => …} />         // 「粘贴」，放在 Field、TextArea 的 trailing 里；没有文字时在说明行写一句，输入框不能改时停用

// shell/unsaved.ts、shell/page.ts：离开与关闭
useUnsaved(dirty, what)                      // 登记没保存的内容，页面与面板都用；离开或换主机前由壳层统一询问
useClosePage()                               // 返回一个关闭本页的函数：按条目移除，本页不在最上面、不在当前标签时也只关自己
```

上面只列主干，完整签名见 `store/index.ts` 与 `shell/index.ts`。跨域的路由与 Sheet 集中在 `shell/routes.ts`；只在本域打开的页面用声明合并补充。登记表在 `shell/registry.ts`。

重新同步时新的任务表逐页并入手上的表（`store/tableReload.ts`）：没有变过的任务沿用原来的对象，它们的行、选中项与滚动位置都不动。

`registerRoute(name, component, { cover: true })` 登记盖满窗口的页：有侧栏时（宽屏与手机横屏）盖住侧栏与双栏，手机竖屏照常推入。同名的页全应用只有一份，再次打开时切到它所在的标签并退回到它，新参数不生效。

## 5. 规则

- TypeScript 严格模式，无 `any` 逃逸。文件 ≤ 400 行；组件 props 不解构（NSH 会失去响应）。
- 页面不写颜色字面量、不用 `nsh/base` 裸组件、不直接调 `host.call`。
- 用户可见文字一律 `t()`。
- 换主机在后台完成，用户可能正开着旧主机的页面。编辑某台主机内容的页面用 `HostScoped`，面板登记 `hostScoped`，读写都走 `usePageHost()`；在里面用 `session` 或 `settings` 提交，会写到换过去的那台主机。
- 要按「保存」才写入的页面与面板用 `useUnsaved`，不自己写「放弃更改」确认框；内容另有草稿、关掉不丢的不登记。等到答复后关闭页面用 `useClosePage`，不用 `router.pop()`：等待期间用户可能已经打开别的页。
- BT / eD2K 的界面与动作只放 `src/features/p2p/`，插件与外部组件的只放 `src/features/plugins/`。公共页面不提它们：它们导出注册函数（任务详情分区、任务动作、设置页、选择请求处理、新建下载的来源、队列限制、诊断项等），由这两个域反向注册；没有注册时 P2P 任务按普通任务显示。插件贡献的分段、动作与命令随主机变化，用 `registerTaskSectionSource`、`registerTaskActionSource`、`registerCommandSource`。
- 任务没有文件名时的称呼一律用 `features/task/name.ts::nameOrLink`，要显示或复制链接先问 `linkShown`：商店版连到的主机上可能有别处建的 P2P 任务，它们的链接不显示。
- 不要在公共页面用 `launch.flavor` 把这些文字藏起来：藏起来的仍在商店版的包里。从 `web/src` 引入的共用函数也一样，带 BT 或插件说法的拆成两半，公共页面只用不带的那一半。
- 性能：列表用 `List`；一帧内的事件合并为一次更新；10 万任务下单个进度事件不得遍历全表；不可见页面不计算派生数据。
- APK 内的原生库压缩存放（`useLegacyPackaging = true`）。按 arm64 实测数据估算，压缩后安装包约 60 MB，不压缩约 125 MB；现行版本为 69.5 MB。
- 内存限额由外壳设置：堆 512 MB、单次调用 4 s、节点 200 000。
- 验证：`cd app && nsh check`、`nsh build --release`、`nsh test [文件]`。
- 覆盖安装沿用现有应用 id、签名、版本号来源与全部落盘位置。Android 对外组件的完整类名不变。
