# FluxDown internals · 数据模型 · 下载引擎 · 插件系统

> 本文件是 `FluxDown/AGENTS.md` 的深挖附录：只放**枚举性 / 可从源码复原**的细节，硬不变式与红线在 AGENTS.md。
> 路径以 `FluxDown/` 为根（cwd=工作区根时前置 `FluxDown/`）。事实层以源码为准，文档给坐标。

---

## 状态与数据模型

- **任务状态码**: 0=pending, 1=downloading, 2=paused, 3=completed, 4=error, 5=preparing。
- **文件类型分类**: all/video/audio/document/image/program/archive/other；分类规范由 protocol DTO 与当前客户端分类模型承载，用户可自定义匹配模式与保存目录。
- **时间分组**: today/yesterday/thisWeek/thisMonth/older。
- **任务组**: 多文件下载的纯逻辑聚合壳（N 独立子任务 + `task_groups` 行）；组进度由前端 SUM 聚合；空组自动回收（`gc_empty_groups`）。

### 数据库（`native/engine/src/db.rs`，sqlx `Any` 池）

**双后端**：URL scheme 选后端（`sqlite:`/`postgres:`）；两份 DDL 常量（`SQLITE_SCHEMA`/`POSTGRES_SCHEMA`）处理二进制、字节计数与自增主键的后端差异；运行时 SQL 统一 `$N` 占位符；`add_column_if_missing` 幂等迁移（新库建表即全列，旧桌面库经 ALTER 升级）。SQLite 侧 WAL + `synchronous=NORMAL`（进程崩溃不丢已提交事务，断电可能丢最后几笔）+ 外键 + busy_timeout=5000；批量写入仍要合并成单事务。

**P2P 初始端口**（#872，`Db::init_default_config`）：BT 与 eD2K 在端口配置缺失时随机生成 49152–65535 的固定端口，持久化后重启不变；新安装 BT 起止端口相同，eD2K 另选不同端口。已有 BT 范围、eD2K 显式 `0`（每次启动由系统选 TCP 端口）均保留；BT 只缺一个边界时沿用另一个。默认配置在同一事务播种，避免中断后留下半个范围；无相应 feature 不读取或播种相关键。daemon 首次快照之前完成播种，四端显示数据库中的真实端口，端口键不进云同步。

**当前表（列以 db.rs 为准，此处仅索引）**：
- `tasks`(id PK, url, file_name, save_dir, status, total/downloaded_bytes, segments, created_at, error_message, proxy_url, queue_id, checksum, ignore_tls_errors, bt_selected_files, bt_custom_name, orig_etag, orig_last_modified, audio_url, file_missing, `range_verified`（配额端点续传验证）, queue_order；迁移列：cookies, referrer, extra_headers, resolver_plugin_id, segments_epoch, completed_at, group_id, resolver_item, rss_source_id（RSS 溯源，空=非 RSS 来源）, `origin_url`（展示用真实来源；`.torrent` 任务的 `url` 是 `torrent-file://local` 哨兵，「复制链接」类 UI **一律**读它并空则回退 `url`）, `auto_route`（任务出口「链路」标签，wire 标签见 `auto_proxy::route`：Auto 多路径标签、站点规则 `rule:*`、非 Auto 的全局出口 `global:direct|bypass|manual|system|pac`（`auto_proxy::static_route_label` 按实际出口与直连名单算，PAC 选中代理时 `pac_route` 改写为 `global:pac`）、任务级代理 `task:proxy|direct`、BT 会话出口 `bt:direct|trackers:*|all:*`（建会话时定，start / resume / 续种经 `publish_task_route` 落库）；空=尚未启动或出口 client 构建失败；`global:*`/`task:*`/`bt:*` 只做展示与日志，`route_of_label` 返回 `None`、不参与 Auto 换路；客户端先整串匹配精确标签再做 `:system`/`:manual` 后缀拆分；每次落库同时记 `[route] task … egress route=… endpoint=…` 日志，端点经 `ProxyConfig::log_endpoint` / `BtConfig::session_route` 脱敏、永不含凭据）, `unattended`（无人值守创建标记，`NewTaskSpec::unattended_selection` 置位：RSS / 远程派发 / 系统打开链接或拖入 / 外部接管命中设备本地偏好「免打扰跳过二次选择」`download.silent_skip_selection`；start/resume 读它让 HLS/DASH 画质与插件变体静默取默认、「文件已存在」询问按重命名；BT 不读此列——建任务时已按「全选」写 bt_selected_files））
  - 来源归因迁移列 `src_cdn_bytes` / `src_proxy_bytes` / `src_nic_bytes` / `src_peer_bytes`（BIGINT）：coordinator 在既有 DB flush 节拍按 `NodePool::source_bytes` 把「多 CDN 钉定节点 / Auto 代理路径 / 多网卡链路」的增量以 `segments_epoch` 守卫累加；`peer` 是社区里其他用户的设备提供的字节，社区分段作废时一并清零；源站 = `downloaded_bytes` − 各项之和，P2P 协议由客户端整体归 P2P。任何把 `downloaded_bytes` 复位为 0 的写入同语句清零各列。实时值走 `TaskRuntimeDto.sourceBytes`（含在途），持久值走 `TaskDto.sourceBytes`；客户端详情常规页「来源构成」区块的切片算法 GPUI / Web 逐条镜像（见 AGENTS.md §5）。
  - 命名来源迁移列 `name_inferred`（1 = 引擎推断名，HTTP 完成期可精修）/ `resp_name` / `resp_mime`（实际 GET 响应的命名证据），语义见下方 `naming/`。
  - 「文件已存在」逐任务决定迁移列 `exists_decision`（`''` / `rename` / `overwrite` / `skip`），语义见下方「文件已存在策略」。
  - 多插件冲突待选迁移列 `resolver_choice_pending`（1 = 多个 resolver 同时匹配、首次起跑前还要定案），语义见下方「多插件 resolver 冲突」。
  - 分类目录路由迁移列 `category_route`（`CategoryRoute` JSON，空 = 保存目录即最终目录），语义见下方 `category_route.rs`。
- `task_segments`(复合 PK task_id+segment_index；旧库遗留 id AUTOINCREMENT 不再读)
- `task_groups`(id PK, name, source_url, save_dir, created_at)
- `config`(key PK, value)——**所有设置键**都存这里
- `torrent_files`(task_id PK, file_bytes BLOB)
- `queues`(id PK, name, speed_limit_kbps, upload_limit_kbps, max_concurrent, default_save_dir, position, default_segments, default_user_agent, is_running, schedule_enabled/start/stop, schedule_days 位掩码)
- `ed2k_blocks`(复合 PK task_id+block_index, state, downloaded_bytes, retry_count)
- `ed2k_hashset`(task_id PK, hashes BLOB)
- `task_artifacts`(复合 PK task_id+file_name；追踪 sidecar/产物文件供清理)
- `rss_sources`(id PK, `provider_id`/`provider_config`（订阅 provider 适配器与其不透明配置，旧数据默认 `rss`/空）, url, name, enabled, auto_download, start_paused, queue_id, save_dir, interval_minutes, include/exclude_pattern, use_regex, smart_episode, size_min/max_bytes, send_referer, notify_on_download, max_per_fetch, cookies, user_agent, proxy_url, last_fetch_at, last_success_at, last_error, fail_count, `seeded`（首轮是否已完成）, position)
- `rss_items`(复合 PK source_id+guid, title, link, enclosure_url/length/type（声明的下载目标 MIME）, `image_urls`（JSON 数组文本；`NULL` 表示旧行尚未回填，`[]` 表示没有保存图片引用，不代表已扫描）, `resolver_item`（插件二段解析标识，空 = 普通直链）, pub_date, fetched_at, status 0..5, task_id 回链, episode_key, reason 原因码；`fetch_failures` / `retry_after` 持久化种子抓取失败退避；`ON DELETE CASCADE` 于 rss_sources)
- `task_create_batches`(batch_id PK, results JSON, created_at BIGINT)：`daemon.task.createMany` 的幂等记录，与该块任务行**同一事务**写入；同键重放直接返回首次逐条结果；7 天前的记录在后续批量写入事务内顺带清理（无定时任务，符合空闲静默）。
- 已完成记录保留（daemon 键 `completed_record_retention_days`，`-1` = 下载成功后立刻只删记录，`0` = 永不，`1..=3650` = 天数，默认 0；不进云同步目录；四端下拉顺序「从不 / 立即 / 1 / 7 / 30 天 / 自定义」）：`DownloadManager::purge_expired_completed_records` 经 `Db::list_expired_completed_task_ids`（`status=3`、`completed_at` 非空且早于截止、排除 `seeding_status ∈ {1,8}`，按完成时间升序分 200 条一块）取 id，再走 `delete_tasks_batch(ids, false)`——**只删记录，永不删文件**。立即模式的截止点取现在之后，不用 `now - days * 86400`。仍在 `active_tasks` 的 id 不进候选（完成通知还没发出；本任务自己的 `on_task_done` 在 `handle_task_done` 里摘掉条目后，随后的清理仍会删它）。`bt_archive_results` 里尚未搬完的 id 同样不进候选，`finish_bt_move` 返回且结果移出 map 之后才删。刚完成（`on_task_done`）或刚落入停止原因的做种 id 进 `download_manager/retention_grace.rs` 的宽限（10 秒）不进候选；清理跳过它们时起一次到期唤醒，经 `retention_purge` 通道让 daemon actor 调 `purge_requested_completed_records`。一次性迁移 `migration_completed_at_backfill` 把遗留的「已完成但 `completed_at` 为空」行补写为升级时刻（保留窗口自升级起算，SQLite / PostgreSQL 同一事务）。无周期定时器（空闲静默）：只在进程启动首次快照后、`on_task_done`、`daemon.task.rescan`、设置变更、做种从 1/8 落入停止原因后，以及上述宽限到期时被动触发；任务完成与重扫在非立即模式下 10 分钟去抖，启动、设置变更、宽限唤醒与立即模式的完成路径 `force` 绕过。启动时先清一轮（此时做种中仍是 1/8，被排除），`reset_stale_seeding` / `auto_reseed` 之后再清一轮。会话或配置失败、以及 `invalidate_bt_session` 关停失败 / 新会话失败 / 会话为空 / 读库失败时，把做种态写回排队（8），查询和下一轮 `reset_stale_seeding` 都能看到，直到自动续种被关掉或挂载落成停止原因；没写上的 id 只在当次清理跳过。某块有清理失败的任务时本轮立即结束，避免重复选中。

**内置队列**: `main`（主）/`later`（稍后下载），播种于 `Engine::new`，不可删/改名；存量 `queue_id=''` 迁入 `main`。**主队列恒运行**（`model::is_always_running_queue`）：引擎 `stop_queue` / `set_queue_schedule` 对它不生效，daemon `daemon.queue.stop` 与带实际定时的 `daemon.queue.schedule` 返回 InvalidArgument（`field=queueId`；「关闭且无时刻」放行为空操作，兼容旧客户端保存流程）；`Db::seed_builtin_queues` 每次启动把旧版本留下的停止 / 定时主队列收敛为运行中、无定时（只在不符时写一行，暂停任务保持暂停）。各客户端对运行中的主队列不显示「停止」、不显示定时（只给 `mainQueueAlwaysRunningHint`）。删除命名队列后，任务归属、排队位置与持久排序都要同步：`TaskQueueChanged` 只带归属，`QueueOrderChanged` / `QueuePositionsChanged` 只带待排顺序（排序键 `order`，见 `queue_order.rs`），`TasksSnapshot` 才是 `queue_order` 归零后的权威来源。

**任务活动与实时采样**：`task_activity.rs` 拥有源端活动代理，`db.rs` 的活动表/保留标记在 SQLite 与 PostgreSQL 同步维护。状态边沿、完整错误、实际重试、分段拆分及 CDN 语义事件先持久化再广播；高频进度不逐帧入库。worker 把已积压的连续记录（≤`ACTIVITY_BATCH_MAX` 条）经 `Db::append_task_activities` 一个事务落库、整批只裁剪一次（逐条事务 + 逐条 `OFFSET 5万` 裁剪曾在大批量导入时长期占住 SQLite 写锁），仍按入队顺序逐条发 `TaskActivityAdded`。ID 在同一数据库内跨重启单调，任务删除级联清理；保留约束及分页上限以 `db.rs` 常量为准，清理过的历史有逐任务截断标记。所有宿主的 `progress_reporter` 必须使用 `Engine::activity_sink`，否则绕过统一记录；关闭时冲刷有超时并报告真实失败。`transfer_activity.rs` 的 RAII 计数只覆盖真实传输生命周期，采样携带源端单调序号；分段几何、活跃传输、配置上限与 BT peers 是不同事实，不能相互推算。

**任务速度历史**（`speed_history.rs`，表 `task_speed_history` 在两套 schema 同步）：`progress_reporter` 对下载态（status=1）任务按墙钟逐秒累计平滑速度（与界面显示同源），横轴只计下载秒数，暂停 / 排队 / 做种不计入；两帧空窗超过 10s 只补 10s（进程挂起 / 休眠）。点数封顶 240，满额相邻两点合并、桶宽翻倍，存储有界且覆盖全程；峰值、累计秒数与传输字节为精确统计，不受合并影响。下载中的历史常驻内存（挂在 `Db` 上，进度报告器与 daemon 查询共享），每 30s 及离开下载态时落库，daemon 停机时 `Db::flush_speed_history` 冲刷——只在下载期间写库，符合空闲静默。缺失文件重下（`restart_missing_task_file`）经 `Db::reset_task_speed_history` 在同一把锁内清内存与库行，迟到的停止帧不会让旧历史复活；换源 / 尺寸变化导致的进度复位不清历史。任务删除级联清理。

**建任务管线**：`create_task` 与 `create_tasks_batch` 共用「内存准备（thunder 解码 / BT 禁用 / 去重 / checksum / 站点凭据 / UA 并入请求头 / 队列默认 / ED2K / 相对文件名）→ 单事务落库（每队列一次 `MAX(queue_order)` 后内存递增、每行一条全列 INSERT、一次 `IN` 回读）→ 发布」三段，单条与批量语义不能分叉。批量一块只读一次 `dedup_same_url` / 活跃 URL / 站点凭据库，块内重复链接解析为块内首个任务；发布顺序 = 先一条 `EngineEvent::TasksChanged`（wire `DaemonEvent::TasksChanged`），再逐条 webhook `task.created`、解析插件缺失报错、稍后下载探测 / 入队。逐条拒绝（`CreateRejection`：BT 禁用 / thunder 解码失败 / checksum 非法 / 请求头非法）不影响同块其他条目；整块事务失败则整块回滚且不留幂等记录。
**任务 HTTP client**：需要专属 client 的任务（单任务代理 / UA、队列默认 UA、忽略 TLS、Auto 走代理、站点规则出口）经进程级 `client_cache.rs` 按（代理指纹, 生效 UA, ignore_tls）缓存复用（超过 64 个整体清空，指纹不含 `rules`）；构建一次约 70ms，禁止每任务 / 每请求重建。同键任务共享连接池与 cookie jar，与全局 client 语义一致。
- **任务代理编辑**（#1112）：`DownloadManager::set_task_proxy` → `daemon.task.setProxy`；先持久化 `proxy_url` 并更新排队副本，再对活跃 HTTP / FTP（含 HLS / DASH / 插件解析）走 `pause_task_for_reconnect` / `resume_task`，等待旧 writer 的 `TaskDone` 后立即用新出口重建连接，不重启宿主；失败任务立即重试，暂停 / 排队保持状态。空值恢复全局 + 站点规则；BT / eD2K 与完成态拒绝。UI 保存前说明非续传源站可能从头下载、直播可能留缺口。回归 `native/engine/tests/engine/proxy_switch.rs::task_proxy_edit_*`。
- **统一任务编辑**（#1112）：`native/protocol/src/task_edit.rs` 定义 `daemon.task.editInfo` 的脱敏快照及带 `expectedRevision` 的 `daemon.task.edit` 部分补丁；`native/engine/src/task_edit.rs` 统一校验并以同一事务提交属性与受保护凭据，`download_manager/task_properties.rs` 协调旧 writer 退出、即时限速、单次计划与 BT 会话摘挂；`task_edit/storage.rs` 在 actor 外发布文件，保留源到提交完成，冲突不覆盖，失败回滚并以日志恢复。`TaskDto.properties` 只含非敏感覆盖；Cookie／敏感头不进入任务投影。GPUI `pages/task_properties.rs` 与 Web `dialogs/TaskPropertiesDialog.tsx` 只提交变化字段，手动分类与标签进入过滤／搜索。回归 `proxy_switch::unified_edit_*`。

---

## 下载引擎（`native/engine`）

- 平台存储 FFI（`disk_space.rs`、`segment_coordinator.rs`、`bt_sparse.rs`、`bt_downloader.rs`）保留实际分配/并发扩容、大卷宽度和饱和计算语义，不机械替换成 fs2；具体锁定版本差异见 `rule://no-unsafe-in-rust`。空间出参仅成功后读取，fadvise 直接错误码显式记录；Windows 属性读取走安全元数据，错误不能被当作 sparse 标记，测试区分磁盘占用与逻辑长度。

### 6 种协议（分发 = `download_manager::do_start_task`/`do_resume_task` 内单条 if/else 链，每臂 `catch_unwind`）

| 协议 | 判定谓词 | 入口 | 文件 |
|---|---|---|---|
| **HTTP/HTTPS**（默认兜底） | fallthrough | `segment_coordinator`（IDM worker pool） | `downloader.rs` / `segment_coordinator.rs` / `segment_advisor.rs` |
| **FTP** | `is_ftp_url` | `ftp_downloader::run_ftp_download` | `ftp_downloader.rs`（suppaftp 同步 + spawn_blocking） |
| **BitTorrent** | `is_bt_url`（magnet 或 .torrent 哨兵） | librqbit `SharedBtSession` | `bt_downloader.rs` / `tracker_subscription.rs` |
| **HLS** | `DownloadProtocol::for_source`（`hls_downloader::is_hls_url` 或捕获的 `tasks.hls_hint`） | `run_hls_download` | `hls_downloader.rs`（M3U8/多码率/AES-128） |
| **DASH / 音视频轨合并** | `is_dash_url` 或有 `audio_url` | `run_dash_download` | `dash_downloader.rs` |
| **ED2K（仅下载）** | `ed2k::link::is_ed2k_url` | `ed2k::run_ed2k_download` | `ed2k/`（mod,link,proto,hash,server,peer,client,status,server_subscription,upnp,kad/） |

- **TLS provider 统一用 aws-lc-rs**：engine / agent / 移动端 / `third_party/reqwest` 都显式取 `rustls::crypto::aws_lc_rs`，默认首选 X25519MLKEM768，服务器不支持时协商传统曲线；rustls 0.23.48 起弃用 ring provider（无后量子算法）。依赖图里仍有 ring（NSH、FluxLink 等第三方），两个 provider 并存时 `ClientConfig::builder()` 会 panic，自有代码一律用 `builder_with_provider`。回归 `native/engine/tests/engine/tls_client_hello.rs`。
- **HTTPS 下载兼容旧 TLS 套件**：下载 client 默认用 rustls；仅源站握手出现 EOF 或密码套件协商失败时，用静态链接的 OpenSSL 在同一路由新建连接。无域名名单；最低 TLS 1.2，现代套件优先，额外允许 ECDHE + AES-CBC SHA-256/384，证书链与域名继续校验。仅握手可切换，HTTP（含 POST）尚未发送。`third_party/reqwest` 以 crates.io 0.12.28 为基线补连接层；升级需保留直连、HTTP CONNECT、SOCKS 的握手边界及原 DNS / 网卡 / 代理设置。非下载 client 和显式忽略证书错误的任务不启用此回退。

- **HLS 定名**：排队和稍后下载只给 URL 占位名。无显式名的首跑由 `download_manager::finalize_start_file_name` 在分类和预订之前取得有效根清单的文件名（复用 `naming::extract_filename`），`hls_downloader/root.rs` 将同一份解析结果与请求身份交回下载器。用户 / 扩展 / 插件定名和续传已认领的路径保持优先。
- **HLS 分片调度与测速**（`hls_downloader.rs`，点播视频轨与独立音轨共用）：分片下载完即归还连接许可，数据进 `ReorderWindow` 乱序窗口（领先写盘 ≤ 并发数 × 8 段、缓冲 ≤ `mem_budget` 分档值：有效内存 <1.5GiB 8MiB / <3GiB 16MiB / 其余 32MiB，队首段永远放行），单一 writer 按序追加到唯一 `.fdownloading` 临时文件——没有分片临时文件、没有合并拷贝，队首慢不再让其余连接空等（旧版许可随写盘释放，8 段成批等最慢一段）。进度 = 落盘字节；测速与宿主流量 = `SegmentMeter` 的 body 接收字节（`ProgressUpdate::transfer_bytes`），限速作用在读取侧而非写盘侧。续传检查点按 `DB_SAVE_INTERVAL_SECS` 节流，暂停 / 出错 / 收尾前补写最新前缀（检查点只会落后：续传截断到检查点、重下其后几段）。直播录制仍按轮询窗口 `buffered` 并发，共用同一计量与读取侧限速。
- **HLS 点播总大小估算**（`hls_downloader/size_estimate.rs`，只服务展示）：总量 = 已知大小分段之和 + 未知分段预测。逐段证据按等级覆盖：BYTERANGE 声明 < 在途响应头 Content-Length（`download_segment_as` 上报）< 已下载待写盘（dispatcher 上报）< 已写盘（writer，含 init 段）；续传前缀按合计字节计入。未知分段：全段带 `EXT-X-BITRATE`（解析进 `HlsSegment::bitrate_kbps`，粘性、BYTERANGE 段不适用）时按标注字节 × 校准比；否则按平均段大小 × 未知段数，仅时长明显混杂（CV ≥ 0.3、≥ 8 样本）才用 `a + b × 时长` 拟合（夹在按段数 / 按时长之间）；变体 `AVERAGE-BANDWIDTH` 作 300s 等效观测加权（有独立音轨先扣音轨实测码率），`BANDWIDTH` 是峰值、只作无证据时初值。不变式：有未落盘段时总量 ≥ 已落盘 + 剩余段数（< 100%），全部落盘时 = 已落盘（100%）。估值随进度帧上报，并在检查点 / 暂停 / 出错时写 `tasks.total_bytes`；收尾前收敛为实际字节、落库并以带文件名的帧越过 manager 500ms 节流；完成帧与 manager 完成落库取实际产物大小，估值不参与完成判定、续传或产物大小。直播总量恒 0。10 条公开点播流回放（8 连接）全程平均误差 2.4%（yt-dlp 7.9%、N_m3u8DL-RE 4.1%），逐流不劣于两者；改参数前用同样方法回放验证。
- **HLS 独立音轨与封装**：master 变体的 AUDIO 组若有 `EXT-X-MEDIA` 独立 URI，`external_audio_uri` 优先选 `DEFAULT=YES` 音轨。开跑前探测可用 ffmpeg；可用时音轨与视频并行下载，各自保留续传检查点，进度汇总两轨字节，收尾经 `mux_video_audio` → `media_output::produce` 按输出方案流复制封装（MP4 目标遇不兼容音频才转 AAC）。音轨下载的真实错误会取消整任务；ffmpeg 不可用时仅下载视频并写 warning 活动，mux 失败则保留视频、尝试另存音轨 sidecar 并写 warning；mux 取消保留两轨临时文件与检查点供恢复。
- **流媒体输出容器**（`native/engine/src/media_output.rs`）：HLS / DASH 收尾按 daemon 设置 `media_output_container`（`auto` / `mp4` / `mkv` / `original`，默认 `mp4`，设备本地不上云）出方案，再由插件 `remux` 拦截阶段声明式覆盖（`container` / `format` / 持 `ffmpeg` 权限才可给的 `ffmpegArgs`）或自产成品（`output` 须在保存目录内，临时目录 `.fdremux-<task>`）。`plan_steps` 把方案展开成有序步骤（ffmpeg 封装 / 纯 Rust TS→MP4 / 原样定稿），`produce` 逐个尝试并在首选格式失败时返回 warning 文案；源格式以文件头嗅探（`SourceFormat::sniff`），扩展名永远跟随真实容器，不把 WebM / TS 内容标成 `.mp4`。插件 ffmpeg 参数校验与 `flux.ffmpeg` 共用 `engine/src/ffmpeg_args.rs`。
- **HLS TS→MP4**：MP4 方案优先用 ffmpeg 流复制；无 ffmpeg 或执行失败走 `ts_remux` 流式重封装（两遍顺序读 TS：第一遍只统计样本大小、逐样本时间戳与 AAC 参数，第二遍把视频 / 音频样本写到各自偏移，moov 在前），常驻内存只与单帧大小相关（477MB TS 实测峰值 36MB，整份转换需 3.3GB），不设体积上限；产物超过 32 位盒偏移（4GiB）、单帧 >64MiB、索引表 >4M 条、AAC 参数中途变化 / PCE 声道 / 多 raw block 时拒绝并保留 TS。音轨描述（mp4a 采样率 / 声道、esds ASC、mdhd 时基 = 采样率）全部取自 ADTS 头；时间线（`ts_remux/timing.rs`）按逐样本 DTS 写 stts、ctts 写非负 PTS−DTS、编辑列表从首个呈现帧开始并以空编辑推迟晚开始的一轨；PTS 回退 / 重置 / 前跳 >10s 记断点按名义帧长（中位数）衔接，两轨断点数一致时逐个配对、把落后一轨的差值并入断点前样本；≤10s 的空洞保留（音频并入前一帧）。成功后 `[media-output] … (streaming)` 日志带两轨时长与采样率，两轨结束时刻差 >100ms 记 warn。纯视频节目（独立音轨的视频流）同样可转。空间不足 / 转换失败 / 取消保留 TS。`EXT-X-MAP` 的 fMP4 输出不做 TS 转换，按方案原样定稿并改名（`convert_single`）。
- **内存预算分档**（`mem_budget.rs`）：有效内存 = min(`/proc/meminfo` MemTotal, cgroup v2 `memory.max` 沿层级取最小 / v1 `memory.limit_in_bytes`)，非 Linux / Android 探测不到按标准档；首次使用时探测一次并记 `[mem-budget]` 日志。消费方：HLS 乱序缓冲、SQLite 每连接 `cache_size`（4 / 8 / 16MiB，在 `after_connect` 单独设置）。新的大缓冲按档取值，不要再写死常量。
- BT 任务绕过 pending 队列，且**不计入** http/ftp 并发计数（`max_concurrent`）。
- **BT 判定只认 `magnet:` 与 `torrent-file://` 哨兵**（`is_bt_url`）。HTTP 的
  `.torrent` **直链不会走 BT**——会被当普通文件下回来一个种子文件。要让直链
  变成真下载，必须先把字节抓下来再以 `NewTaskSpec::torrent_file_bytes` 建任务
  （RSS 订阅就是这么做的，见 `rss/` 的两段式）。
- **DHT 持久化是纯缓存，`SharedBtSession::new` 对它三级兜底**：带 `dht.json`
  起 → 失败则删掉它重试 → 再失败则关 DHT 起（tracker + PEX 仍可用）。起因是
  一份钉着 `addr: 0.0.0.0:58686` 的 `dht.json` 撞上 Windows 动态端口排除区间
  （`netsh interface ipv4 show excludedportrange protocol=udp`；`netstat` 看不到
  占用但 bind 返回 `WSAEACCES` 10013），导致**所有** BT 任务永久 status=4 而
  用户无从自救。**anyhow 错误一律用 `{e:#}` 打印**——`{e}` 只输出最外层
  context，会把这类根因整个吞掉。
- **BT peer 上限 `BT_PEER_LIMIT` = 512**：librqbit 的 `peer_limit` 信号量同时计
  「连接中」与「已连接」，出站拨号从开始就占许可，许可满时入站连接被直接丢弃。
  上游默认 128 在公网 swarm 里会被不可达 peer 的连接尝试占满（#825 实测约 120/128，
  可用 peer 仅 5–10）；连接中数量由 `connect_rate` × 超时另行约束。下调前先实测。
- **uTP（`bt_enable_utp`，默认开）**：开启时监听模式为 `TcpAndUtp`，出站并发拨 TCP + uTP；
  #825 实测在上限 512 基础上稳态再翻倍，代价是 UDP 收发的系统态 CPU 明显更高（上游仍标为
  experimental）。改动经 daemon 重建共享会话生效。librqbit 来自 `zerx-lab/rqbit` 分支 `fluxdown/main`（FluxDown 补丁分支：
  上游 main + MSE + Android HTTPS + 握手超时下发 + 初检末尾暂停不丢失 + 防吸血 `PeerPolicy` 钩子 + 最稀有优先选片 + 上传槽 choker
  + 文件 / 分片多级优先级 + 运行中改任务限速 / 全局连接上限 + BEP 12/48 tracker 与事件 + 端口映射 UPnP / NAT-PMP / PCP + BEP 42/44 DHT
  + 代理（SOCKS4/5、HTTP CONNECT、SOCKS5 UDP ASSOCIATE 承载 UDP tracker 与 DHT）+ I2P（SAM 3.1）+ BEP 6 Fast + BEP 19 webseed + BEP 52 v2 / 混合种子（含 hash 报文、
  v2 磁力）+ BEP 16 超级做种 + 种子生成（v1 / v2 / 混合）+ 存储操作（重命名 / 重新校验 / 移动 / 跳过校验）；
  集成中的特性先合进 `fluxdown/next`，全部评审通过后再快进 `fluxdown/main`）。升级上游时在该分支
  合并 `upstream/main` 并推送（不变基、不强推，FluxDown 历史钉过的 rev 都须仍是它的祖先），再改根 `Cargo.toml` 的 rev；fork 的 `main` 只跟上游同步，不是事实源；
  `upstream/*` 分支各对应一个给 ikatson/rqbit 的开放 PR（#720–#752），同步上游也用合并；特性依赖别的未合 PR 时分支叠在其上，PR 正文写明只审哪些提交。
  `librqbit-utp` 来自 `zerx-lab/librqbit-utp` 分支 `fluxdown/next`（上游 git main + LEDBAT，上游 PR ikatson/librqbit-utp#5）：
  crates.io 0.7.0 的分发循环遇 Windows `WSAECONNRESET(10054)` 即退出，整个会话 uTP 失效；上游发版并合入 LEDBAT 后删 patch。
  上游 PR 各自的 libtorrent 互通测试夹具在 `crates/librqbit/src/tests/interop/`（`RQBIT_TEST_LIBTORRENT_PYTHON` 指向装了 `libtorrent` 的 Python，`--ignored` 运行）。
- **BT 选片（对齐 qBittorrent / libtorrent piece picker）**：fork `crates/librqbit/src/piece_picker.rs`。默认最稀有优先：
  每片可用度 = 连接中 peer 的位图计数（`PeerStates.availability`，位图到达 / HAVE 时计入，peer 离开 Live 时按入账方式扣回；
  位图到达即满的 peer 记一次「种子」而非逐片计数），平局按每次开局随机盐打散；已有 < 4 片时纯随机（libtorrent
  `initial_picker_threshold`）。任务级两项（`tasks.bt_sequential` / `bt_first_last_pieces_first`，`daemon.task.setPiecePicking`
  部分更新，GPUI / Web / Android / iOS 右键菜单可勾选）：按顺序 = 选中文件按文件名排序后逐片；首尾 = 每个选中文件首尾各
  ceil(1% 文件大小 / 片长) 片优先于一切（qBittorrent `applyFirstLastPiecePriority`）。流式播放的预读片仍最先，偷慢 peer 的片不变。
  设置（BT「常规」页「新任务」分组，云同步）：`bt_piece_order`（rarest 默认 / sequential，用户 2026-11-06 决定提供）与
  `bt_first_last_pieces_first`（默认关）= 此后新建 BT 任务的默认选片方式（建档 `PreparedTask` 落库，已建任务不变）。
  右键菜单「选片方式」：最稀有优先 / 按顺序下载二选一 + 首尾独立复选。
  宿主侧以 `SharedBtSession` 的登记为准：启动 BT 任务时由 manager 按 DB 登记，`store_handle` 每次入册都按登记重设句柄
  （盖掉 librqbit 自持久化里的旧值），改选项在同一把锁内作用于已入册句柄，下载中从下一个请求的块起生效。
- **BT 上传对端选择（choker，对齐 qBittorrent / libtorrent）**：fork `crates/librqbit/src/choker.rs`，每个 Live 种子一个 `Choker`
  （上游 PR ikatson/rqbit#737，叠在 #720 之上）。连接默认 choked，只有发过 Interested 的对端才可能拿到上传槽（unchoke）：
  常规槽每 10 秒重排，先比对端给我们的下载速率（tit-for-tat），再比我们给它的上传速率（做种时即 qBittorrent 的「最快上传」），
  再让位给最久没拿到槽的；乐观解锁槽占 1/5（至少 1 个），每 30 秒轮给等得最久的对端。有空槽时对端一 Interested 就在同一次
  调用里 unchoke，持槽者断开 / NotInterested 立刻补位；拿槽不满 5 秒不参与重排。choke 即丢弃该连接已排队的上传
  （`UploadGate::set_choked`，限速队列与写队列里的块不读盘、不发送、不计上传量），choked 期间的请求静默忽略。
  槽数 = `SessionOptions::upload_slots`（会话级配置，每个种子各自计数）：`RateBased`（libtorrent rate based choker 的阈值，
  最少 4 槽，1 MiB/s 约 22 槽、5 MiB/s 约 50 槽）/ `Fixed(n)` / `Unlimited`（旧行为）。设置键 `bt_upload_slots`
  （BT「常规」页，四端同一行；整数 0–512，默认 0 = 自动 = `RateBased`，非零 = `Fixed(n)`，上限对齐 `BT_PEER_LIMIT`；
  设备本地，不进云同步目录——合适的槽数取决于本机上行带宽）经 `BtConfig::upload_slots` →
  `bt_downloader.rs::upload_slots`；会话级选项，改动走 `invalidate_bt_session` 重建会话生效。
  与防吸血的衔接见 ops.md 防吸血条（Throttle 不占槽、Choke 永不再给槽）。
  **被对端 choke**（`on_i_am_choked`）：对端 choke 即作废我们的全部在途请求（BEP 3），本端同步清空在途请求并把该对端占着的片
  放回队列给别的对端，解除 choke 后重新请求；请求循环发现片已不归自己（被偷 / 已归还）就换片。
  **读超时豁免**（`PeerConnectionHandler::may_be_silent`）：等我们槽位的对端、choke 着我们而我们仍缺片的对端本就无话可说，
  连接上没有我方在途请求时不按 `read_write_timeout` 断开（下载中只在 `peer_limit` 许可有余量时豁免，许可吃紧照旧淘汰静默连接；
  做种时等槽的对端一律保留），连续 5 分钟连 keep-alive 都没有才断（`SILENT_PEER_TIMEOUT`）。读循环每半个超时问一次，
  豁免结束（拿到槽 / 被解除 choke）后才开始计「无故静默」，满一个超时才断。
- **BT 会话保活与完成校验**：`maybe_release_bt_session` 在存在「已暂停的未完成
  torrent（句柄在册）」时**不拆**共享会话——resume 走 `unpause`（Paused→Live
  零校验秒恢复）；全部 BT 任务终态化（完成/删除且无做种）才释放。初检中暂停由
  librqbit 记为暂停请求（中止初检，或初检越过最后一个 piece 时校验完落 Paused），
  恢复经 `unpause` 重起检查。
  Windows 上 staging 文件经 `bt_sparse` 打 FSCTL_SET_SPARSE（免整体簇预留 +
  免 VDL 零填充写放大）。完成期全量重哈希只在 fastresume 污点时执行（add 时
  存在既有 `.bitv` / 经缓存句柄跨暂停恢复 / 完成重试）；无污点任务的 have-bits
  全部有磁盘依据（全量初检读盘 / Live 写盘后读回校验），完成即时。
- **BT 文件选择窗可改保存目录（#994）**：`SelectionKind::Bt.save_dir` 预填任务当前目录，
  `SelectionOutcome::Bt.save_dir` 仅在去空白后非空且不同于预填时下发（GPUI / Web 同规则，移动端恒不下发）。
  Path B 在 `add_torrent` 之后才弹窗，staging（`save_dir/.bt_stage_<id>`）已绑定旧目录，所以改目录 =
  先建新目录 → 删本任务 librqbit 条目与旧 staging → `set_task_location` + 保存选择并发布位置 →
  `run_with_discovery` 以新目录、Path A/S 重跑一轮（不再弹窗）。建目录失败 / 新目录落在旧 staging 内
  均报错、库内位置不变，重试会重新询问。
- **BT 子文件规则**（[2026-12-20 维护者确认](https://github.com/zerx-lab/FluxDown/pull/1468#pullrequestreview-6428095750)）：交互预选和共享目录投递共用同一设备上的免费规则，默认关闭，不同步。规则按最终后缀和最小 MiB 筛选，字幕例外不越过排除项。交互多文件可手选，零命中空选、取消暂停，不超时全选。BT 投递须显式启用且规则开启，单文件同样筛选；零命中或决定时规则失效、变化均记录拒绝，只有显式重试才重取规则。已确认的选择不随规则改变。RSS 仍全选，HTTP 的 `.torrent` 直链仍下载文件。升级前备份；旧引擎不理解待决状态，降级须停机还原备份。
- **规则选择与普通选择分开处理**：仅规则能力宿主或显式 `bt_rule_import` 建单时保存规则快照。`download_manager/bt_rules.rs` 在启动、恢复和重新做种前检查决定；`bt_downloader/rule_discovery.rs` 只取元数据，已验证磁力种子存入 `torrent_files`。磁力探测前持久化 `Discovering` 防护；探测尚未完成的正常取消恢复 Pending，已验证结果即使暂停也先落库。写入失败或中断后缺失元数据则拒绝裸磁力恢复，避免已知私种向追加 tracker 泄露。由 actor 在 `BtRuleDecision` 核对代次、持久化决定及非空选择后才允许载荷。规则取消暂停；普通选择仍按下述约定。
- **BT 规则格式**：`bt_file_rule_policy` 和 `tasks.bt_rule_state` 各有独立 `formatVersion`（缺省兼容旧版 1）；`revision` 只用于显式重试。空配置串代表未设置。遇到未知版本保留原文，不以全选或默认值代替。交互与目录投递通过 `bt_rules::select_policy` 共用同一策略，已经确认的选择不重新匹配。
- **普通 BT 文件选择窗的「取消」按钮 = 删除任务**（GPUI / Web / Android / iOS 四端同语义）：客户端发 `daemon.task.delete`（`deleteFiles: true`，
  只删已暂存数据）而不答复 `Cancelled`；删除取消 worker，daemon 撤回待选项，窗口随之关闭（GPUI `crates/downloads/src/pages/selection.rs::cancel_command`、
  Web `SelectionDialogs.tsx` 的 `cancel`、Android `SelectionResolver.cancelButton`、iOS `SelectionResolver.cancel`；移动端判定 `SelectionKind.cancelDeletesTask`）。
  关闭 / 划走不是取消：Web 关闭对话框与 Android 划走仍答复 `Cancelled`（`[-1]` 暂停），iOS 下拉关闭保持请求待处理。
- **BT 文件选择窗可改名**（四端）：`SelectionOutcome::Bt.custom_name`（UniFFI `SelectionOutcomeDto::Bt.custom_name`）仅在去空白后非空且与预填任务名不同时下发
  （GPUI `bt_name_outcome` ↔ Web `btSelection.ts::btSelectionName` ↔ Android / iOS `btNameOutcome`）。引擎按
  `naming::sanitize_filename` 清洗后先写 `bt_custom_name` 再用于完成落盘（迁目录重跑与恢复都从库里读）；单文件种子改文件名（缺扩展名时沿用原扩展名），
  多文件种子改外层目录名，不论勾了哪些文件（`compute_completion_layout` 有改名即走容器分支）。
- **普通 BT 文件选择的自动默认（#885）**：引擎以 `timeout: None` 询问，等待上限由 daemon `selection.rs::bt_selection_timeout`
  决定：daemon 配置 `bt_selection_auto_default`（默认开）= 60s 后按默认（全部文件）开始；关闭 = 请求
  `deadline_unix_ms = SELECTION_NO_DEADLINE`（i64::MAX），只等用户答复，**从不替用户采用默认值**：最后一个订阅者离开
  （Web 刷新 / 断线、桌面关窗且托盘不可见）时请求留在 `pending_selections`，下一个客户端从快照接着作答
  （`PendingSelection::has_deadline`）；daemon 关闭以「取消」终结（继续时重新询问）。发起询问时没有任何订阅者（无界面）
  仍立即按默认开始，同旧语义。等待期间任务停在「准备中」；BT 不占并发槽位（`has_capacity` 排除 BT），无「占槽」问题。
  **暂停 / 删除的终结路径在引擎**：pause 只取消 token、暂停帧要等 TaskDone，daemon 的 `observe_frame` 看不到它，所以
  `bt_download_inner` Path B 用 `select!` 让询问与 `BtInnerParams::cancel_token` 竞争（答复优先），取消即丢弃询问、
  摘句柄按 `Cancelled` 退出（继续时重新 add 并询问）；daemon `select_bt_files` 的 `PendingGuard` 在 future 被丢弃时撤销
  待选项并广播 `SelectionResolved`（回归 `pause_during_unanswered_bt_file_selection_finishes_task`、
  `dropping_no_deadline_bt_wait_withdraws_and_broadcasts`）。询问前另复核 `cancelled`：暂停落在元数据等待循环两次检查之间时
  不再询问（回归 `bt_selection_is_not_requested_when_task_already_paused`）。
  四端凭 `has_deadline`（Web `hasSelectionDeadline`，JSON 失真后按 ≥ `MAX_SAFE_INTEGER` 判）隐藏倒计时、不自动答复、不启动每秒走字。
- **做种交互（对齐 qBittorrent）**（`bt_seeding.rs`）：完成即自动做种（`bt_seed_enabled`，默认开；
  关闭时完成即落 `seeding_status=4` UserStopped）。完成态 BT 任务的「暂停」= 停止做种（1 / 8 → 4），
  「继续」= 恢复做种（2..=7），其余完成态的继续一律忽略（#935）。**达限停止（2 / 3 / 7）的手动继续 =
  强制做种**（对齐 qBit 强制继续）：`tasks.seed_limits_exempt=1`（不进 `TASK_COLUMNS`，经
  `Db::{set_task_seed_limits_exempt,list_seed_limits_exempt_ids}` 读写），`evaluate_seeding_limits` 对其用空限制，
  否则同条件下一 tick 即再停；用户再次停止做种（`pause_task_inner`）或重新下载完成（`bt_downloader` 登记前）清除，
  重启自动续种保留。用户停止（4）的继续不豁免。`daemon.task.pauseAll` 同时停做种中 / 排队做种（daemon `pause_all_task_ids`）；
  `resumeAll` 另恢复 UserStopped 且文件在的任务（`resume_user_stopped_seeds`，自动做种关闭或 BT
  禁用时跳过，达限停止的不纳入）。重启只续上次退出时仍在做种 / 排队的任务（`bt_auto_reseed`）。
  客户端判定：做种中 = status 3 且 seeding_status ∈ {1, 8}（侧栏「做种中」文件夹，同时计入
  「已完成」）；可恢复做种 = status 3 且 2..=7 且文件未丢失；仅本机任务，远程任务不变。
- **本机做种 / 制作种子**（`daemon.task.seedLocal`，`bt_local_seed.rs` + `DownloadManager::create_local_seed`，对齐 qBittorrent「制作 Torrent」）：把 daemon 主机上
  已有的文件 / 文件夹登记为「已完成 + 做种」任务（`save_dir` = 路径父目录、`file_name` = 末段，与完成态布局一致，续种沿用
  `spawn_reseed_from_disk` 异步校验，失败回落 UserStopped 并附原因）。无现成种子时在 **actor 之外**（服务层，慢方法通道）
  `build_torrent(path, &TorrentBuildOptions)` 哈希生成：格式 v1 / v2 / 混合（`TorrentFormat`）、私有、分片大小（0 = 自动，否则 16 KiB..=128 MiB 的 2 的幂）、
  HTTP 源、注释、来源标记、`created by` = `FluxDown <版本>`、创建时间 = 当前；tracker 列表里的**空串分隔层级**（BEP 12，客户端表单的空行，同 qBittorrent）。
  不合法的选项在哈希前由服务层 `seed_local_build_options` → `TorrentBuildOptions::validate` 按字段（`version` / `pieceLength` / `webSeeds`）报出。
  `torrentOutput`（绝对路径，覆盖写）同时写出 `.torrent`；`createOnly` 只生成种子不建任务（必须给 `torrentOutput`，不能与 `torrentPath` 同给）。
  给 `torrentPath` 时 `plan_local_seed` 校验形态（文件 ↔ 同名单文件种子，文件夹 ↔ 任意多文件种子）。任务选项 `LocalSeedOptions`：`unlimited` = 任务级四项限制写 -1；
  `super_seeding` 落 `tasks.bt_super_seeding`；`skip_check` = 首次挂载只核对文件长度（`SharedBtSession::skip_next_check` 一次性登记，`apply_task_options` 取走写
  `AddTorrentOptions::skip_initial_check`）——刚生成的种子服务层一律跳过（数据刚算过），现成种子只在用户勾选时跳过。不受「完成后自动做种」开关约束。
  路径一律是 daemon 主机路径（Web 手输）。
  创建前按 info hash 对全部 BT 任务（种子字节 + 磁力 URL）查重，重复时 `seedLocal` 返回 `duplicate=true` + 已有任务（不建新任务，客户端弹 `duplicateTorrentToast`）。
- **超级做种（BEP 16）**（`daemon.task.setSuperSeeding`）：`tasks.bt_super_seeding` → `BtTaskOptions::super_seeding`，经 `register_task_options` / `set_task_super_seeding`
  作用于已入册句柄（`Session::set_super_seeding`），每次加入会话经 `apply_task_options` 烘焙 `AddTorrentOptions::super_seeding`；只在任务完整时生效，下载中可提前设。
- **添加 HTTP 源（BEP 19）**（`daemon.task.addWebSeed`）：接受 `taskId` / `url`，按任务去重后存入 `tasks.bt_web_seeds`，不改种子文件或磁力链接。
  已入册时即时添加，须经会话接受才保存；未入册时成功仅表示已保存。普通恢复和磁盘续种在挂载前重新登记；同一轮改保存目录摘挂保留登记，永久删除任务才清理。
  已保存与种子声明的来源预检、以及实时句柄的容量拒绝，均以不可重试的 `InvalidArgument` 返回每个种子的来源上限；其他句柄错误仍为操作失败。
  `daemon.task.btStatus` 的 `webSeeds` 合并 librqbit 实况和已保存来源。对句柄中不存在的已保存来源，先判断有效开关（有句柄时取会话开关，无句柄时取当前配置）：
  关闭时为 `disabled`，开启时有句柄为 `rejected`、无句柄为 `pending`。
- **v2 / 混合种子**：任务主键仍是 20 字节 info hash（v1 / 混合 = SHA-1，纯 v2 = 截断 SHA-256）；`BtStatusDto` / `TorrentShareDto` 另带 `infoHashV2`（种子字节 / 磁力 `btmh` / 句柄取得元数据后）。
  分享磁力的 `xt` 随版本：v1 = `btih`、纯 v2 = `btmh`、混合两个都带。完成复核与 `daemon.task.verify` 共用 `verify_pieces_core`：按 `Lengths`（纯 v2 每个文件从分片边界开始、
  文件末片较短）与各文件 `offset_in_torrent` 取片，校验器来自 `ValidatedTorrentMetaV1Info::piece_verifier`（v1 SHA-1 / v2 merkle / 混合两者）；哈希未知（v2 层未取得）的片记为跳过，
  不记坏片。读种子布局的地方一律用种子自己的偏移（`iter_file_details_ext` / `FileInfo::offset_in_torrent`），不能按文件长度累加。
  纯 v2 磁力（只有 `btmh`）的会话标识 = 截断 SHA-256（`TorrentSource::info_hash_hex`）；缺分片层的种子 / v2 磁力要等 v2 对端补齐层才能下载（HTTP 源单独补不了）。
- **BT 代理**（`bt_proxy_enabled` / `bt_proxy_source` / `bt_proxy_peers`，会话级，与全局代理模式无关）：`BtConfig::session_proxy_url` 在 `ensure_bt_session` 的阻塞线程上
  定出口——`manual` 取「代理」页手动服务器，`system` 调 `detect_system_proxy`（静态代理，SOCKS 优先，不跑 PAC；移动端恒无）；HTTPS 代理 / 无服务器 → 直连且记日志。
  不做自动换路（会话只有一个代理）。daemon `config::bt_session_rebuild_needed`：改这三个键，或 `manual` 来源时改 `proxy_*` 服务器字段（站点规则除外）→ `invalidate_bt_session`，
  在跑的下载与做种接到新会话继续，不需重启应用（e2e `bt_ops::proxy::switching_to_the_proxy_mid_download_carries_the_running_task_over`）。系统代理在 OS 里变化不被监听：
  会话重建（开关关再开 / 重启应用 / 会话空闲释放后重建）时才重新检测。
- **I2P**（`bt_i2p_enabled` / `bt_i2p_sam_host` / `bt_i2p_sam_port` / `bt_i2p_mixed`，会话级，改动重建会话）：`bt_downloader::i2p_options` 建会话时把 SAM 主机解析成地址
  （解析失败记日志并关闭 I2P，不影响明网种子）。只有带 `.i2p` tracker 的种子走 I2P；非混合模式下这类种子不碰明网 tracker / DHT / LSD / PEX / HTTP 源。
  对端在 rqbit 里是 `0100::/64` 合成地址：防吸血 `PeerPolicy` 与连接上限按该地址处理，IP 过滤不作用于它。
- **BT 分享材料 / 实况**：`daemon.task.torrentShare` 返回磁力链接（种子自带 tracker ∪ `extra_trackers_for` 会话追加 tracker，去重）与可选
  `.torrent` base64（库里无字节的纯磁力任务不返回）；右键「复制磁力链接 / 导出 .torrent」用它。`daemon.task.btStatus` 返回逐 peer
  （地址 / 客户端 / 传输 / 累计 / 速度）、逐 tracker 状态与 HTTP 源（webseed）实况，详情页「Tracker / 连接」页签每 2 秒轮询。tracker 行取 librqbit
  `ManagedTorrent::trackers()`（BEP 12 层级、做种 / 下载 / 完成数来自 BEP 48 scrape 与 announce 应答）；任务不在会话里时按种子自带层级 + 会话追加 tracker 列出
  「未联系」行（私有种子不追加，BEP 27）。`daemon.task.reannounce` 立即重新汇报（不在运行为 `taskStateConflict`）。peer 速度 = 相邻两次采样的字节差
  （`apply_speeds`，同任务多客户端轮询共享采样，间隔 <400ms 沿用上次值）。`BtPeerDto` 另带防吸血研判
  （`ipGroup` / `groupDeliveredBytes` / `suspicion` / `rules` / `action` / `observeOnly`，来自 `BtGuard::peer_insight`）。
  `BtStatusDto.dht`（`bt_status::DhtStatus::resolve`）给任务视角的 DHT 实况：`disabled`（设置关）> `private`（私有种子，磁力取元数据后经句柄得知）>
  `idle`（会话未建）/ `unavailable`（会话在跑但 DHT 启动失败已退回，见 `ensure_bt_session` 三级兜底）/ `running` + IPv4 / IPv6 路由表节点数
  （`BtSession::dht_nodes` = librqbit `DhtStats.routing_table_size{,_v6}`，会话级共享）；`dhtEnabled` 仍是设置开关，供旧客户端。按任务的 DHT 来源 peer 数
  librqbit 不区分来源（DHT / tracker / LSD 合并成一条 peer 流），要显示须改 fork。
- **BT 存储操作**（`download_manager/bt_storage_ops.rs` + `bt_move.rs` + `bt_task_files.rs`）：
  - **重命名文件**（`daemon.task.renameBtFile`，仅未完成且选择已确认的任务）：路径先过 `normalize_rename`（`\` 视作分隔符、不越出任务目录、Windows
    保留名 / 尾随点空格、与其他文件或其上级目录撞名一律拒，不分大小写）。会话里的任务交 librqbit `Session::rename_file` 当场挪 staging 里的文件；
    不在会话里的任务由 `rename_staged_file` 直接挪（先停到临时名再落新名，既能只改大小写又绝不覆盖别的文件）。表落 `tasks.bt_file_renames`，改回原名即删表项；
    每次加入会话经 `SharedBtSession::apply_task_options` 带上 `AddTorrentOptions::renamed_files`。凡读 staging / 完成布局 / 边车的地方都按**当前路径**
    （`current_relative_path` = `ManagedTorrentShared::file_relative_path`），完成后落到 `<容器>/<新路径>`；webseed URL 仍按种子里发布的路径拼。
  - **强制重新校验**（`daemon.task.recheck`，已完成任务用只读的 `daemon.task.verify`）：下载中的任务在会话里 `force_recheck`，下载循环照常上报；
    暂停 / 出错的任务以**暂停态**校验——会话里暂停的句柄当场校验，否则摘掉旧句柄、删 `.bitv` 后 `add_paused_for_check` 重新加入（句柄入册，之后的恢复就是
    同会话暂停→继续），`watch_offline_check` 等校验结束把进度落库并广播任务行，任务仍是暂停。磁力任务靠会话目录缓存的 `{hash}.torrent`（无则 `taskStateConflict`）。
  - **移动数据**（`daemon.task.moveStorage`，慢方法）：**不用** librqbit 的 move_storage——完成态任务的文件早已搬离 librqbit 记录的 staging（会话
    条目与磁盘对不上），所以一律在会话之外搬。目标检查在暂停之前（相对路径 / 落在任务自己的数据里 / 当前目录的别名按规范化路径判，目标不必存在；目标里已有同名条目 → `conflict`）；
    下载中先静默暂停并等下载循环退出（`BtMoveStart::Wait`，daemon 每 200ms 重试、上限 60s，放弃时恢复下载），做种中先注销做种者；然后 `SharedBtSession::evict`
    摘出会话（写回 `{hash}.torrent` 与暂停时落盘的 `.bitv`，不删 parts 边车），把保存目录下属于任务的顶层条目（staging、完成落盘名 + `task_artifacts`、
    收尾中途已落下的 `bt_completion_top_*`）逐个挪到新目录（`bt_move::move_entries`：同卷 rename，跨卷逐文件复制后删源，失败把已挪的挪回），
    `set_task_location` 后恢复原状态（继续下载 / `spawn_reseed_from_disk` 续种）。动手前把意图写进 config `bt_move_<task_id>`（`MoveJournal`），新位置落库后删；
    进程中途退出时下次启动 `recover_bt_moves`（在 staging 扫描与续种之前）以续传模式做完并落库；回滚也失败（数据分散两处）时任务标错误、日志保留。
    搬移期间 `bt_moves` 登记拒绝恢复 / 暂停 / 删除 / 改文件 / 校验 / 哈希（删除按「文件保留」失败返回）。
    **非 BT 任务**（HTTP / FTP / eD2K / HLS…，用户 2026-11-16 要求右键「移动到…」对所有本机单任务可用）：daemon `MoveTaskStorage` 先调
    `task_edit::storage_move` 生成只改 `save_dir` 的统一编辑（按当前 revision），交给 `begin_task_edit` 的搬移（目标文件 + `.fdownloading` + 音轨边车 + `task_artifacts`，
    `task_edit_move_<id>` 日志，旧文件在落库前一直权威）；BT 才走上面的会话搬移。GPUI `move_storage_visible` / Web `canMoveStorage` = 恰好一个本机任务。
- **BT 防吸血**（`bt_guard/`，经 rqbit fork 的 `PeerPolicy` 钩子接入 `SharedBtSession::new`）：规则、处置阶梯、分层封禁、持久化与空闲静默约束见
  `ops.md`「已实现（BT 防吸血）」条；改 rqbit fork 先在 `fluxdown/main` 分支提交再更新根 `Cargo.toml` 的 rev。
- **peer 国旗**（`geoip.rs`，对齐 qBittorrent）：DB-IP「国家 lite」`.mmdb`（CC BY 4.0，关于页署名）+ 自带最小 MaxMind DB 读取器（零依赖，24/28/32 位记录，
  真实库 IPv4/IPv6 回归见 `FLUXDOWN_TEST_MMDB`）。有人查看 peer 列表（`bt_status`）才触发 `ensure_background`：当月文件 `<data_dir>/geoip/dbip-country-lite-YYYY-MM.mmdb`
  不在就经统一出口（`egress::RoutedClients`）下载 `https://download.db-ip.com/free/<name>.gz`（当月未发布回退上月），解压校验后原子落盘并清旧文件，失败 1 小时内不重试；
  不新增周期任务（空闲静默）。已加载的库（约 8MB 整读进内存）自最后一次查询起空闲 5 分钟即释放（`IdleSlot`：释放任务只在库已加载时存在，释放后退出），下次看 peer 列表再从磁盘加载、不重新下载。`BtPeerDto.country` 为大写 ISO 码，库未就绪 / 内网缺省；旗帜 SVG 在 `assets/flags/`（qBittorrent 同源 flag-icons，MIT），GPUI 内嵌、Web 经 `@flags` 别名按需加载。
- **做种上传帧节奏**（#939）：限速本身在 librqbit 会话 / torrent 级 `ratelimits`，实测准确且热生效。
  宿主总上传速率（状态栏 ↑）由 daemon `event_hub` 用相邻进度帧的累计上传增量折算，要求每任务帧间隔
  ≤ ~500ms（单帧最多摊 1 秒、窗口滞后 700ms）。所以做种上传由 `tick_seeding_upload` 每
  `SEEDING_UPLOAD_SAMPLE_INTERVAL`（500ms）采样发帧、只写内存（`SeedingEntry::unpersisted_upload`），
  5 秒的 `tick_seeding_evaluation` 先合并落库再 reconcile / 求限额，关机经 `flush_seed_times` 落库。
  不要把发帧挪回 5 秒 tick：5 秒一帧会让状态栏在约 5 倍真实速率与 0 之间跳，看似突破限速。
- **改设置不打断任务（对齐 qBittorrent）**：tracker 列表（自定义 / 订阅开关、地址、刷新结果）不进
  `SessionOptions::trackers`，由 `SharedBtSession::add_input` 在每次 add 注入（种子文件走
  `AddTorrentOptions::trackers`，磁力并入 `tr=`，librqbit 对磁力不认 opts.trackers），`set_bt_config`
  热更新，只作用于新加入的种子，**不重建会话**。只有会话级键（`bt_enabled` / DHT / UPnP / uTP / 端口 /
  MSE / `bt_upload_slots`）走 `invalidate_bt_session`：先 cancel `closing` 令在途重新挂载放弃旧会话，合并「在途挂载
  （`reseeding_task_ids`，先读）+ 做种表」，关停旧会话（取消 librqbit 会话释放端口、在同步线程等最后
  引用释放），新会话上重新挂载全部做种并 `batch_resume` 被暂停的下载；禁用 BT 时才落「会话释放」/
  暂停。`SharedBtSession` 的 runtime 在 Drop 里按上下文关停（async 上下文 `shutdown_background`），
  新增持有 `Arc<SharedBtSession>` 的 runtime 任务无需再担心「drop runtime in async context」panic。
  所有向会话 add 种子的新路径都必须经 `add_input`，否则拿不到追加 tracker。
- **已完成 BT 任务完整性校验**（`daemon.task.verify`，慢方法，右键「完整性校验」）：
  `bt_verify.rs` 只读、不改任务状态、不碰 librqbit 会话。元数据按缓存句柄
  `torrent_bytes` → DB `torrent_files` → 会话目录 `{info_hash}.torrent`（磁力，校验
  info-hash）取，全无则 `unverifiable`。落盘映射优先 parts 边车（选中文件最终路径 +
  未选文件边界字节，`bt_partfile::load_sidecar_layout`），无边车按完成布局推断，缺字节的
  边界 piece 记跳过而非损坏。复用 `bt_downloader::verify_pieces_core`（spawn_blocking，
  逐 piece 检查取消）；`task_jobs::TaskJobs` 同任务互斥（`conflict`），删除任务 / 关停 /
  调用方丢弃 future 即取消。
- **文件哈希**（`file_hash.rs`，`tasks.file_hash` = `algo=hex`，随 `TaskDto.fileHash` 发布；详情页「文件哈希」行，issue #1058）：
  三个写入点——HTTP 校验和校验通过时下载器把规范化 spec 记为哈希（`Db::set_task_file_hash`，不再读第二遍）；
  `hash_after_download` 开启时 `handle_task_done` 对无记录的完成任务排队计算（目录产物 / 已在算跳过），
  结果经 `take_file_hash_rx` 回流 daemon actor；`daemon.task.hash`（慢方法）经 maintenance 回流。自动与手动共用
  `file_hash_gate`（Semaphore 1，登记后、读盘前等待，排队中可取消）：GPUI / Web 详情打开即算（停留 600 ms 后、
  仅无任何记录时，失败不弹通知），连续打开多个任务也只逐个读盘。两条路径都由
  `DownloadManager::commit_file_hash` 在 actor 内写回：`commit_task_file_hash` 以计算开始时的 `completed_at` 作代际
  （`status = 3 AND completed_at = 起算值`），期间被重下 / 删除即作废（`taskStateConflict`），成功后发完整 `TaskChanged`。
  `update_task_status(_batch)` 在 status→0/1/5 时与 `completed_at` 一并清空；只支持单个常规文件（多文件 BT 走完整性校验）。
- **ED2K**：eDonkey2000 纯 leech。源发现 = 服务器 `GETSOURCES`（手动 `ed2k_server_list` + 订阅 `server.met` 缓存）+ Kad DHT 兜底 + UPnP-IGD 争 HighID + LowID 回调中继。逐块 MD4 + hashset 自校验（违规拉黑 peer）；分块 MD4 root hash（PART_SIZE=9.28MB，幻影尾处理）。进程级共享 `Ed2kClient` 持久服务器会话：读循环处理 IDCHANGE/EOF；`OP_CALLBACK_FAIL` 不带 client_id，按服务器顺序立即失败最早的待决回调；有活跃 ED2K 任务时断线后台重连（1→30s 指数退避封顶），无活跃任务不重连，不发协议外心跳。链接大小上限 256 GiB；建块/预分配前做磁盘余量预检（不足即失败、不建文件与块行）。块状态以内存快照为准供 200ms 上报读取，DB 只在启动恢复与终验坏块时全量读；块完成按批事务落库，且数据 `sync_data` 与 hashset 落库先于 verified 标记提交。
- **ED2K 实况 / 热生效设置 / ID 检测**（`ed2k/status.rs`、`ed2k/client.rs`、`ed2k/mod.rs`）：
  - **实况**（`daemon.task.ed2kStatus` → `DownloadManager::ed2k_status` → `ed2k::task_status`，详情页「来源 / 网络」页签每 2 秒轮询）：调度状态的事实源仍是 `run_ed2k_download_inner` 的局部集合，循环在每个调度点经 `SourceBoard::slots` 发布派生快照（`status::register` 登记、任务退出时 drop 撤销），块下载任务只更新 `PeerLive` 原子（连接 / 排队名次 / 传输、握手取到的昵称与客户端软件）。服务器行来自 `Ed2kClient::find_sources` 的逐服务器应答（`SourceQuery.servers`），Kad 节点由 `kad::node::find_sources_kad` 在阶段边界整份发布到 `KadLive`（离文件哈希最近的 ≤100 个，含是否应答）。任务未在运行时只给块进度（读 `ed2k_blocks`）与本机网络状态。速度按相邻两次读取折算（同 `bt_status::apply_speeds`）。
  - **热生效**：任务每轮找源前经 `refresh_client_config` 重读监听端口 / UPnP / Kad 开关与合并后的服务器列表，并重读 `ed2k_nodes_dat_cache`；宿主改 `ed2k_*` 设置时 daemon `apply_live_config` 调 `ed2k::apply_live_settings`，UPnP 开关立即建立 / 撤销映射（`Ed2kClient::sync_upnp`，关闭即停止续租）。线程数 = 同时连接的源数上限（1..=8）：`set_task_segments` 对 eD2K 任务只落库 + `status::set_task_segments`，循环在下一个调度点读取，**不暂停 → 恢复**。监听端口只在监听器首次绑定时读取（改动需重启 daemon）。
  - **HighID / LowID**：ID 类型由服务器分配的 client ID 判定（`status::IdKind::from_client_id`）。UPnP 映射建好时会话若仍是 LowID（首次登录早于映射完成），`relogin_for_high_id` 断开会话由重连器重新登录。`daemon.ed2k.idCheck`（`ed2k::check_id`，慢方法、actor 之外执行）按 `client::IdCheckTarget`：`Session` 只报告当前会话；`Auto` 有会话报告会话、否则同 `List`；`List`（本轮会查询的服务器）/ `Server(host:port)` 先等 UPnP 出结果（≤12s，上次失败则重试一次），再并发登录目标、取首个应答分配的 ID 后全部断开——检测不建立也不改动任务共用的持久会话；失败时结果 ID 为 `None` 且带原因，不拿现有会话冒充。
  - **Kad 节点订阅与引导**：`ed2k_nodes_dat_url` 每行一个 nodes.dat 地址（支持 `ed2k://|nodeslist|<url>|/` 壳，默认 `https://upd.emule-security.org/nodes.dat`）；`kad::fetch_nodes_subscriptions` 逐个拉取、按 `(IP, UDP 端口)` 合并去重（≤2000 个）后重新编码为一份旧格式 nodes.dat，daemon `commit_ed2k_nodes` 仅在至少一源成功时替换 `ed2k_nodes_dat_cache`（base64）并写只读键 `ed2k_nodes_dat_count` / `ed2k_nodes_dat_updated_at`。启动时（Kad 开启）与 `daemon.ed2k.nodesSubscription.refresh` 触发，无周期定时器。`daemon.ed2k.kadBootstrap`（`kad::bootstrap`，actor 之外执行）按来源取节点——已知节点缓存 / 网址（空 = 订阅地址）/ 用户给的 `host:udpPort`（KadID 未知，从应答头 `decode_node_header` 补全）——随机取 ≤40 个发 `BootstrapReq` + `HelloReq`（`node::handshake_round`，找源的 Phase 0 共用），4 秒内收应答；`commit_ed2k_kad_bootstrap` 把应答的节点、它们告知的节点与网址取到的节点经 `merge_into_cache` 并入缓存（新的在前），不动订阅更新时间。
- **HTTP 临时文件独占**：多段与单流写临时文件前按规范化路径（Windows 忽略大小写）取进程内 RAII 独占；同一下载运行的嵌套调用与 worker 共享，另一任务撞同一路径时以 `DownloadError::Io(WouldBlock)` 失败进入错误态，不截断/覆盖对方数据，占用方结束后可重试。
- **文件已存在策略**（`file_exists_behavior`：`rename` / `overwrite` / `skip` / `ask`；`file_exists.rs::decide` + `download_manager::finalize_start_file_name`）：只看同名普通成品。没有残片冲突时，可跳过且有预期 `checksum` 的任务只在单任务选了跳过、或还没有单任务决定且全局为 `skip` / `ask` 时校验已有文件；全局 `rename` / `overwrite` 不被校验绕过。一致则采纳并记录已验证哈希，失败或不一致时禁用跳过、走其余冲突策略。未提供预期值时保留显式同名跳过（未校验）。`.fdownloading` / 兄弟预订 / 同名目录等硬冲突走编号改名，原有显式未校验跳过不受临时路径冲突影响。HTTP/HTTPS/FTP 可询问并允许未校验跳过，ED2K 和 DASH `.mpd` 可询问但不可跳过；BT、HLS、DASH 轨对及非 GET 不询问，无人值守或无选择宿主的 `ask` 降级为重命名。询问让出并发槽，60s 超时走重命名；答复经 `TaskDonePhase::DecisionReady` 回流重新排队，取消则暂停。覆盖授权只影响完成时的目标名，已有文件仅在完成认领时替换。采纳不取得旧文件所有权（删除任务不删旧文件、不打 MOTW、不发插件 Done，仍发 webhook completed）。 校验任务用显式只读序幕标记保护尚未认领的名字；进入下载器前释放该标记，零字节但已认领的残片仍按原删除规则清理。
  - 残片身份只在当前进程跟踪：下载器持有预订时认领临时路径，退出前记录文件身份。有记录但身份不匹配时保留同名残片，恢复时另选文件名。没有进程内记录（例如应用重启后）时，以本任务已下载字节、已登记的残片名或任务 ID 绑定的协议断点判断归属，不因同名残片存在而续传或清理。
  - HLS 误判回退普通 HTTP 时，先预订 HTTP 临时路径，再释放原 HLS 路径。校验任务暂停后，身份匹配的回退残片直接走 HTTP 续传。应用重启后，有下载断点、保存名仍是播放列表扩展名且没有 HLS 检查点的回退任务，也沿用原 HTTP 残片。
  - 下载器正常退出和删除超时共用残片身份交接。暂时无法打开核验时保留预订和任务记录，重试时再确认；若首次清理失败但已确认身份，则保留身份供后续清理。
  - 校验未采纳时仅在本轮禁用 Skip，再按其余冲突策略决策；开始独立下载前清除遗留的 Skip。采纳前对比实际读取的文件句柄与当前路径的文件身份。新一轮只读序幕重新启用残片保护，删除与重新下载均不按未经认领的名字清理。
- **缺失文件重新下载**：`Db::reset_missing_task_for_restart` 原子清空旧进度、完成信息和断点，记录 `RestartPending`，不按旧名称清盘。启动序幕重新占名，`Db::bind_missing_task_restart` 同时保存新名称并清除待重下标记。非缺失任务由 daemon 按删除归属规则删旧重建，新任务走普通文件冲突策略；新建参数先通过全部检查才删旧（`actor.rs::restart_task_file`），所以关掉 BT 或中途断线都不会同时丢掉任务、文件和链接。
- **重新下载停写超时**：daemon 在 actor 循环中等活动 / 暂停收尾 worker 的同代 `TaskDone`，先完成旧一轮收尾，再复查状态以决定复位或允许删旧重建。超时由 daemon 回报 `TaskRestartTimeout`，保留 worker 跟踪、原任务、文件和断点。
- **旧 DASH 轨对续传**：只有恢复时视频轨已完整、且当前任务仍有分段断点，才允许多段音轨接管尚未登记的残片。
- **仅删任务记录**：`download_manager::{delete_task,delete_tasks_batch}` 的 `delete_files=false` 保留已发布的文件与衍生产物；清理可确认归属的主残片、已登记的独立音轨残片和未完成任务的 BT 专用暂存。归属不明的数据和可能仍有可恢复内容的已完成 BT 暂存保留。任务记录及续传元数据移除后，保留的残片不能从原任务继续，需人工核实处理。
- **清理暂停或失败任务**：`delete_unfinished_tasks` 在停写前后都检查状态；只清理任务自己的下载残片、未发布音轨残片和 BT 专用暂存目录，保留成品和登记的衍生产物。停写超时或任务已不符合状态时保留记录，避免失去后续清理入口。
- **删除任务和文件**：单删与批删停写后，从同一查询读取路径、状态与归属。HTTP 单流重下先以不截断方式打开残片，再登记实际文件名并重置进度，最后截断；打开失败不新增认领，登记失败保留原有内容。成功登记后，即使未收到正文也可清理。独立音轨按 HLS/DASH 实际登记的临时名和成品名清理，并分别检查其他任务的占用。升级前未登记的独立音轨不回填：同名文件不是归属证据。接受这些旧音轨继续占用磁盘，用户可在下载目录核实后手动删除。HLS 直播停写时不定稿，清理计划读取成功才清盘。停写超时的任务保留记录和文件，仍保护与其他任务共享的路径；等下载 worker 退出后可重试删除。
- HLS 直播丢弃令牌只属于当轮 worker，暂停收尾时仍保留在 worker 条目中。删除先取消该令牌，再请求停写；停写超时不影响下一轮重试的令牌，旧 `TaskDone` 晚到也不会中断新一轮定稿。
- **从未起跑的任务走启动序幕**：非 BT 任务稍后启动或恢复时，只有本任务已下载字节、已登记的单流残片或任务 ID 绑定的协议断点可表明已起跑；仅存在同名残片不构成续传依据。新任务重新走命名 / dedup / 跳过 / 询问；已有断点的续传不重复询问。HLS 起跑 dedup 同时避让同名 `<stem>.mp4` 成品。
- **启动序幕与下载器共用一次单请求探测（一次性 URL / 表单安全）**：fresh、非 hint、无音轨对、无有界 Range 窗口的 http(s) 任务（非 HLS/DASH，判据 `downloader::held_probe_applies`），序幕（`download_manager::probe_start_meta`）用与下载相同的 client / spec 跑 `downloader::resolve_file_info_held`：只发**一个**与数据下载同规格的请求——GET 类为不带 Range 的 plain GET（无 HEAD、无 Range 0-0），非 GET（浏览器表单 POST 等）为原 method + body；含抖动重试与 UA/Referer 自适应，被拒后才重发。名称 / 大小 / Accept-Ranges 取自其响应头，名字由 `ProbedMeta::from_file_info` 派生（仅 Content-Disposition 为权威名，其余 `name_inferred`；text/html 不产出名字）。**响应本身保留**（`PreprobedInfo.held` → `DownloadSpec::with_held_response`，take-once），单流 `download_single_once` 与 coordinator 零进度的 plain 首连接直接消费它而不发新请求；随后按 hint 语义运行（Range 裁决 UNKNOWN，由同一响应的 `Accept-Ranges: bytes` 裁决后再升多段，长度未知则单流读到 EOF；非 GET 恒单流）。一次性签名 URL 因此只被真实数据 GET 消耗一次，表单只向服务端提交一次。`adapt_probe_request` 对非 GET 一律改走 `ProbeKind::Held`（任何入口都不会发 HEAD / 丢弃探测响应再提交）。「文件已存在」询问会丢弃保留的响应（答复后重起会再发一次 GET；非 GET 不询问）；取消 / 跳过 / 失败随 spec 释放。序幕探测失败 / 取消 → `preprobed=None`，下载器按同一判据自己跑单请求探测。hint、续传、HLS/DASH/FTP/BT/ed2k 仍走原路径；`meta_prober` 仅保留给排队态后台 HEAD 与非 HTTP 协议（HEAD 不消耗一次性令牌，见 `meta_prober::probe_link_kind`）。

### 引擎子系统（一句话职责）

- `download_manager.rs`（~7300 行）：任务生命周期、并发、队列（内置 + 命名，启停/每日定时边沿触发/顺序）、任务组、自动重试、协议分发、off-actor 插件解析插桩、速度平滑（EMA α=0.4，1s 采样窗；`ProgressUpdate::transfer_bytes` 存在时以接收字节测速并随转发帧发宿主本地 `EngineEvent::TaskTransferred`，两种计数切换时重设基线）、WAL checkpoint。
- `download_manager/boost.rs`：**Boost（优先下载）**——单任务独占，其余活跃 / 排队任务让位暂停（`auto_paused_ids` 有序），结束时按序恢复。只接受未结束任务（status 0/1/2/5），已完成 / 失败返回 `BoostError`（daemon 映射 `conflict` + `ErrorReason::TaskStateConflict`，客户端菜单另做前置提示）。优先任务离开在途集合（活跃 / 解析中 / 排队）即结束 Boost：常规路径各自清理，`on_task_done` / `on_resolve_ready` 尾部 `reconcile_priority` 兜底（插件解析失败 / 裂变、「文件已存在」取消等）。状态仅在变化时写 config `boost_state`（引擎私有，UI 不读写）；启动时 `resume_on_start` 读后即删：`auto_resume_on_start` 开且优先任务属被中断任务 → 恢复 Boost（其余被中断任务并入让位登记），否则让位任务按被中断任务处理。
- `downloader.rs`：共享原语（`DownloadError` 含 Ed2k/Ed2kIntegrity/Cancelled、`RequestSpec`、HTTP 探测与下载执行、完成期原子占名）。
- `http_request.rs` + `credential_scope.rs`：**下载请求的唯一发送路径**。`downloader::build_request` 返回 `HttpRequest`，下载 client（`build_client_inner` 产出的全部 client，含钉定节点 / 备选路径 / 多网卡）一律 `redirect::Policy::none()` + 进程级 cookie jar（证书校验 / 忽略证书两份互不相通），由 `HttpRequest::send` 逐跳跟随（≤30 跳，超限或跳往非 http(s) 报错；301/302 的 POST 与 303 改无体 GET，307/308 原样重放；Location 缺失 / 无法解析时把 3xx 原样交回调用方）。每跳对**凭据锚点**（默认请求 URL；HLS / DASH 为用户清单 URL，分段直连学到的重定向终点时为任务 URL）重新判定：Cookie 发往同一可注册域（`psl` 公共后缀表含私有段，IP / 无可注册域要求同主机，https 锚点不降级到 http），只与本条跳转链内下发的同站 Cookie 按名合并（jar 旧值不覆盖捕获 / 刷新值）；Authorization / Proxy-Authorization 只发同源（同主机 http→https 升级例外）；Referer 原值保持、仅 https→http 不发，无原值时只在同站跳转用上一跳 URL、跨站不发（`credential_scope::redirect_referer`，离线 worker 共用）；按站点请求头按该跳 URL 匹配。宿主自身出口（egress）的 client 仍用 reqwest 自动跟随，不经此路径。RSS 抓 feed / 种子也走 `build_request`。
- **站点请求头（#952）**：四端编辑下载主机本地设置 `site_request_headers`（`[{origin, headers}]`），daemon 在提交前编译校验，不参与云同步。`DownloadManager` 将编译规则共享给新探测及启动/恢复的下载，包括各段请求；`HttpRequest::hop` 按目标协议、主机、端口精确匹配，补缺而不覆盖任务/捕获/插件值。站点 `Referer` 不随重定向继承；未匹配的下一跳仍走原有来源页逻辑。凭据及传输控制头不可配置。
- **站点 UA 规则（#1229）**：下载主机本地设置 `site_user_agent_rules`（有序 `[{domain, includeSubdomains, userAgent}]`，`site_user_agent.rs` 编译、daemon `patch_config` 落库前校验，不参与云同步）。`http_request.rs::HopHeaders::user_agent` 逐跳选 UA，插件快照 `snapshot_user_agent` 走同一函数：插件 `originHeaders` UA > 捕获 / 任务请求头 UA >（任务 UA 显式时到此为止）#952 精确来源 UA >（插件 `removeHeaders` 锁定 UA 时到此为止，与 #952 原行为一致）首条命中的域名规则 > 任务 / 队列 / 全局 UA。规则快照随下载世代保存（`PendingResolve` / `ActiveTaskEntry`），测速沿用活动任务快照；命中值不写入任务持久化请求头。规则 UA 在首个 2xx 前遇普通 403 或质询时，本次运行内换 `FluxDown/<版本>`（`temporary_adapted_user_agent`，不落库）；HLS 不回退。
- `naming/`：**文件命名管线**（唯一的名字推断 / 编码解码 / sanitize 实现，其余协议与宿主一律调用它）。证据权威顺序：显式名（用户 / API `out` / 扩展发来的非空名，只 sanitize；缺类型扩展名时补扩展名，见下）> 实际响应 `Content-Disposition`（RFC 6266 受限 quoted-pair、RFC 8187 任意 WHATWG 标签、RFC 2231 续行、RFC 2047 encoded-word、百分号 `filename=`）> URL 查询 `response-content-disposition`/`rscd` > URL 路径末段 > `Content-Type` / 文件头魔数（`sniff_extension`）补或换扩展名。未声明字符集的原始字节走 `decode_legacy_bytes`：严格 UTF-8 → 无打分器的页面字符集 / `.kr` EUC-KR → GBK/Big5/Shift_JIS/windows-1252 按原始字节「常用字区段」打分（TLD +1、页面字符集 +4）。规范与跨实现用例在 `naming/fixtures/content_disposition.json`，扩展 `fluxDown/utils/filename.ts` 逐条镜像（AGENTS.md §5）。
  - **来源与完成期定名**：`tasks.name_inferred` = 引擎自行推断的名字（无 CD 的探测名、URL 占位）；`tasks.resp_name` / `resp_mime` = 实际 GET 响应的 CD 名与 Content-Type（非 hint 在 probe 后、hint 在单流首响应 / 多段起点连接写入，先写者胜，换链清空）。HTTP 完成 rename 前，推断名按「CD 名 → 类型证据」精修后进入原子占名环（冲突重 dedup、落库、完成信号带新名）；显式名与用户改名（`set_task_file_name_with_source(.., false)`）主名与自带扩展名永不改写。HEAD 探测只在 2xx 时产出名字；hint 任务（扩展给了大小）启动与排队期都不发 HEAD，只落 URL 占位名（一次性签名 URL 会被任何请求消耗）。
  - **显式名补扩展名**：显式名缺「类型扩展名」（`needs_type_extension`：无像样扩展名，或尾巴纯数字如 `Ubuntu 24.04`）时补扩展名，**不看请求链接路径后缀**，主名与用户自带扩展名不改；名字已含该扩展名段（`x.7z.001`）不补。三级依次兜底：① **建任务即定名**（`create_task` → `complete_extension_offline`，无网络）：参照名 `NewTaskSpec.name_hint`（wire `DaemonCreateTaskParams.nameHint`；agent 捕获确认时表单改了名就把浏览器定下的原始名放进来）> URL 查询 `response-content-disposition` / `rscd`（GitHub release / 预签名链接）；② 启动序幕（fresh 非 hint HTTP GET，与下载器共用同一轮探测）借探测完整名的扩展名（`complete_extension_from_name`：CD > 重定向后的 CDN 路径 > 脚本端点名按 Content-Type 换出的扩展名；脚本端点 / html / 纯数字扩展名不借，压缩 tar 整体借 `tar.gz`），在「文件已存在」判断与 dedup 之前落库；③ 完成期按 GET 证据补（`complete_explicit_extension`：CD 名扩展名 > 魔数 / Content-Type），覆盖 hint 任务与无扩展名 CDN 对象。
- `category_route.rs`：**分类保存目录路由**（外部捕获与各端「新建下载」共用）。宿主对未替用户选定保存目录的建任务请求附带规则（wire `DaemonCreateTaskParams.categoryRoute` / `DaemonCreateTasksParams.categoryRoute`（批内每条同一份）→ `NewTaskSpec.category_route`，`base_dir` = 解析出的保存目录，持久化于 `tasks.category_route`）。调用方：agent `capture.rs`（外部捕获；确认请求 `disableCategoryRoute=true` 时不附带）、agent `remote.rs` / `link/service.rs::create_local_task`（云端 / 局域网接单：未带目录或带的目录不可用回退默认目录时按接收端本机偏好附带，带可用目录不附带）、GPUI `crates/downloads/src/submission.rs::route_for_batch`、Web `web/src/lib/categoryRoute.ts`（`NewDownloadDialog`）、移动端 `native/mobile/src/session.rs::routed_request`（`CreateTaskRequestDto.offeredSaveDir`，Android / iOS 只传表单默认目录，规则由 Rust 按所连主机偏好构建）。是否附带由 `CategoryRouteDto::{follows, base_dir}` 判定：提交目录为空 / 等于表单默认目录 / 任一分类目录才跟随，`request.saveDir` 改为基准目录；用户手动编辑 / 选择目录（含选回默认目录或分类目录）、任务组 / 清单、种子文件不附带。路由本身零网络请求（名字全部来自真实数据响应，见上方「单 GET 探测」）。三个时刻按同一规则定落点：① 建任务（`prepare_new_task`）按初始名选初始目录（显式名 / 稍后下载的 URL 占位名 / URL 末段；解析插件任务的链接是页面地址，只看显式名）；② 开始写盘前（`finalize_start_file_name` Step 3.2 → `route_before_start`，启动序幕定名之后、「文件已存在」判断与去重之前，新任务与从未开始过的续传都经过）按探测得到的服务器文件名 / 类型推断名 / 插件 resolve 名重选目录，未命中回基准目录，只改记录不移文件；③ 完成前（`downloader::finalize_output` = 插件 `finalize` 之后、写状态 3 之前，HTTP / FTP / HLS / DASH 共用）按最终文件名复核（跳过探测的 hint 任务、完成期精修 / 补扩展名、插件替换产物、HLS 转封装失败留下的 `.ts`），仅当命中另一个配了目录的分类时移入：同卷 rename，跨卷分块复制到目标目录临时名（可被暂停 / 删除打断、保留修改时间）再占名、删源；占名冲突编号改名，只有全局「覆盖」才替换同名旧文件；目录比较先字面后规范化，避免大小写不敏感文件系统上的同目录误移。①② 对 HLS / DASH 按成品 `<stem>.mp4` 预判（`output_name`）。目录变化经 `set_task_location` 落库并发 `TaskChanged`（进度帧不带目录），完成期改名随完成帧上报。中间产物（`.fdownloading`、HLS 顺序写、轨对 / DASH sidecar、ffmpeg 临时文件）始终留在当时目录；存在 `<stem>.audio.m4a` 独立音轨时不移动；移动 / 落库失败只记活动、产物留原处，不让任务失败。不路由：BT / eD2K（原地做种 / 共享）、任务组成员（`group_id` 非空）、`out=子目录/名字`；插件清单裂变以 `base_dir` 为根展开：多条目组与母任务清空路由，单个无子路径条目按条目名重选目录并保留复核，带子路径条目清空路由。匹配语义与 agent `category_dir.rs` 共用夹具 `native/engine/src/fixtures/category_route_cases.json`。规则第三种模式 `url`（`urlPattern` 通配符：`*` 任意串、`?` 单字符、不分大小写、锚定完整匹配整个来源网址；空 / 非法模式不命中）**固定优先**于扩展名 / 正则（不看列表位置，多条网址规则按列表顺序取首条命中且配了目录的）；文件名未知（空且 URL 末段无名）时只有网址规则参与，扩展名 / 正则与「其他」兜底保持不路由。网址规则匹配的来源地址 = `source_address(origin_url, url)`（origin 非空优先），①②③ 与插件清单展开同一口径（`save_dir_for(file_name, url, source)`，`url` 只用于推断文件名），避免 thunder 等 origin ≠ url 的任务完成时被移出网址规则目录。
- `segment_advisor.rs`：按文件大小 + CPU 推荐连接上限（HTTP 是上限，coordinator 逐步爬升）。
- `segment_coordinator.rs`（~8500 行）：IDM 式动态分段（按需分配、按 ECF 挑选预计完成最晚的在传分段并按持有者/帮手速率比例均衡拆分、连接复用、per-domain 连接策略学习——负面上限 + 正面起步提示双观察面、`fallocate` 预分配）。拆分计入帮手的请求建立耗时（`SplitCost`：`send→响应头` EWMA + 逐段速率缺失时的「近期总吞吐/在传段数」估计）：持有者在帮手收到首字节前就能下完的余量不拆，拆分点按 `keep = h·(setup·g+R)/(h+g)` 补偿帮手起步延迟（`path_scheduler::split_keep_with_setup`）。子模块 `segment_coordinator/request_path.rs`：SYS 租约的 Range 请求复用首个 206 学到的**重定向终点**（不再每段重放源站 302），终点任一失败（非 2xx / 传输错误 / 头超时）即本任务永久退回原始 URL，不消耗段重试、不当作服务器拒绝；域名连接缓存仍按原始 URL 记。拒绝降级：首个 403/429 乘性减半额度后，降额前已在途的超额连接被拒只退休 worker（`shedding_excess`），只有额度内仍被拒才升串行 / 写单连接缓存。Auto 默认档扩容到天花板时若增益接近线性（吞吐增幅 ≥ 连接增幅 × 0.8，同 Ghost Downloader 自动提速口径）且剩余字节够喂饱，任务内把天花板翻倍（`in_task_uncap_ceiling`，上限同 `HINT_UNCAP_MAX`，负面 cap / 显式段数不解封）。子模块 `segment_coordinator/multipath.rs`：每 ramp 窗口的连接稳态采样（以租约真实开始时刻/字节建立基线；首个完整窗预热，短初窗累计，按实际时长算速率；限速窗不计，只有完整零增量窗判停滞）→ 路径估计、冷路径探索 worker、完成时间抢占（分段子令牌取消 → `WorkerEvent::Preempted` → 余量回 Pending 立即续派）、Auto 主导链路标签与先验回写。
  - **落盘布局**（`segment_coordinator/file_layout.rs`，#974）：起跑前在临时文件末尾试延伸 1 MiB，看 `st_blocks` 是否随之增长（Unix；Windows 恒走原 sparse / 物理预分配）。FAT32 / exFAT / HFS+ 等没有空洞的文件系统延伸必须写零（Linux exfat/vfat 在 ftruncate 时同步零填充，macOS exFAT 推迟到高偏移首写），整文件预分配或均匀分段的 `k·N/n` 起写都让起步延迟随文件大小线性增长（Android exFAT SD 卡 1 GB 约一分钟）。这类目标走 `GrowOnWrite`：不预分配（含就地扩容）、全新 / 重建只建一个段、拆分时持有者保留量封顶 `FRONTIER_WINDOW_BYTES`（8 MiB，经 `SplitCost::max_keep`），帮手紧贴前沿；续传完整性判据从「文件 ≥ 总量」换成「文件 ≥ 已记账最高写入位置」（`written_high_water`）。已达总长的临时文件（旧版预分配过）按 `Preallocated` 处理。
  - **连接调度补充**：`RAMP_INITIAL_WORKERS` = 4（首窗后照常倍增）。段内重试预算按「连续无进展失败」计——本次尝试有字节落盘即重新计数。段内重试耗尽的瞬时错误（判据同管理器自动重试 `download_manager::is_retriable_error`）在仍有其它已验证响应在传、非串行 / 非重连敌对 / Range 已验证时，段回 Pending、退休该 worker，由下个 ramp tick 按额度补新连接（每段至多 `SEGMENT_TRANSIENT_REQUEUE_MAX` = 3 次，超出按原语义整任务失败）。持续劣化收缩带验证：收缩后 `RAMP_SHRINK_EVAL_WINDOWS` 个完整窗内吞吐须超过收缩时 × `RAMP_IMPROVE_FACTOR`，否则判为链路噪声、撤销收缩并在本任务停用该机制。任务内解封（`in_task_uncap_ceiling`，仅 Auto 默认档、尚无拒绝时）越过 advisor 天花板后的首个连接级拒绝（403/429/400）视为越界：回退到解封前天花板并以其为 shedding 额度，不计拒绝、不写域名负面上限，本任务不再解封。最后一条在途连接也收到 429 且已有进度时不立即失败：段回 Pending、进入串行，按 `ALL_REJECTED_REVIVE_BASE_DELAY` × 次数（5s / 10s / 15s）退避后由 ramp tick 派单连接续传，至多 `ALL_REJECTED_REVIVE_MAX` = 3 次，用完才走原致命出口（USTC 镜像按 IP 限并发 / 请求窗口的实测场景）。
  - **版本一致性（不发 If-Range）**：续传与分段只发纯 Range（If-Range 会作废一次性签名 URL），版本安全靠 206 的 ETag/Last-Modified 后验。单流续传（`download_single_once`）的 206 validator 与 DB 基线致命不符时，丢弃旧前缀、不带 Range 重发完整请求并回写新 validator（与 416 / 不可信 206 同一出路），不再以 `VersionChanged` 终态失败（旧基线会让之后每次续传撞同一错误）。多段全程没有任何响应带 ETag（CDN 剥离）且最终有多段时，coordinator 完成前由 `segment_coordinator/splice_audit.rs` 向服务器重取文件首/中/尾各 4KiB 与落盘逐字节比较：确凿不符 → `VersionChanged`（Path B 清盘单流重下）；审计请求失败、非对齐 206、压缩、超时等一律视为无结论放行。
  - **落盘**：周期落库不再在读循环里同步 fdatasync——`FileSyncGate::kick_background` 用同文件独立句柄在阻塞线程池合并刷写（全局每 `MIN_SYNC_GAP` 至多一次），worker 只在下个落库周期把「已被某次已完成 fsync（起始时刻 ≥ 快照时刻）覆盖」的最早挂起快照提交为 durable 水位；后台 fsync 失败经 `failure()` 让所有 worker 上抛。段完成仍走同步 `sync_covering`（与后台共享状态，可复用其结果）。`seg_states` 按段索引升序，worker 每 chunk 用二分定位（`seg_state_pos`）。
- `downloader::resolve_file_info`：HEAD ∥ `Range: bytes=0-0` 并发探测（只剩续传等不满足 `held_probe_applies` 的 GET 类路径使用；fresh 非 hint 任务见上方「单请求探测」，非 GET 恒走单请求探测）；Range GET 给出决定性 206（带 `Content-Range`）后 HEAD 只再等 `PROBE_HEAD_GRACE`（1s），不让挂起的 HEAD 拖满 15s 探测超时。两路都断在传输层（无任何 HTTP 响应）时前几轮交回重试循环退避重探，只有最后一轮才走无 Range 的 plain GET 兜底（兜底会把任务判成单连接）。HTML 安全网（探测期与 `download_single` 首响应）的文案经 `html_response_hint` 给成因：响应被重定向时点出终点（不含 query），否则按请求方法提示。
- `speed_limiter.rs`：全局 token bucket（Arc 可克隆，limit==0=不限）。
- `meta_prober.rs`：队列任务后台探测文件名/大小（8s；HTTP HEAD（仅 2xx 产出名字）/ FTP SIZE / magnet dn= / torrent 跳过；hint 任务不调用），返回名字来源供 `name_inferred` 落库。`spawn_meta_probe` 经全局 8 许可 `Semaphore` 限流（许可持有整个探测）；只对排队前 `META_PROBE_WINDOW`（64）位的任务发起，「稍后下载」分支按在途探测数封顶 64——批量导入的大队列不再为每个任务各打 HEAD + Range 0-0 并写库发事件（开始下载时自然得到名字与大小）。
- `queue_order.rs`：`QueueOrderPublisher` 维护上次已发布的 task→`order` 键表，对 `pending_queue` 做差异，产出 `QueueOrderChanged` 增量或整表 `QueuePositionsChanged`（规则见 hosts-and-api.md「队列顺序增量」）。
- 大任务量调度热路径（`download_manager.rs` / `downloader.rs`）：`pending_queue` 是 `PendingQueue`（FIFO + 增量维护的 per-queue 计数 / BT 项计数，所有变更走其方法，测试里用 `counts_match_recount` 与全量重算对账）；`sync_queue_occupancy` 读计数键（O(队列数)），`park_pending_bt_tasks` 用计数判空，`drain_queue` 在所有有排队项的队列都满额时早退、否则按序原位扫描（不弹出再搬回）。重名去重不再整目录 `read_dir`：`downloader::DedupCursor` 逐候选 `symlink_metadata`（大小写由文件系统裁决；超过 32 个编号才退化为一次折叠扫描），**锁内只做 `reserved_temp_paths` 的 insert/remove**——`reserve_deduped_name`（阻塞池）= 锁外游标选名 → 锁内 insert（冲突取游标下一个）→ 锁外复核磁盘。单流下载在流结束时已 `sync_data`，finalize 不再重复 `sync_all`（macOS 上每次 F_FULLFSYNC 数毫秒，是小文件批量完成的主要固定开销）；`ffmpeg_path` 仅 HLS/DASH 任务解析。
- `proxy_config.rs`：无/系统（Windows 注册表）/手动/**自动**（`ProxyMode::Auto`）；HTTP/HTTPS/SOCKS4/5；`test_proxy_connection` 测延迟。`system_pac_url` 给出系统生效的 PAC 地址（macOS `scutil` `ProxyAutoConfigURLString` / Windows `AutoConfigURL` / GNOME `autoconfig-url`；无显式 URL 但开了「自动发现」——macOS `ProxyAutoDiscoveryEnable`、Windows `DefaultConnectionSettings` 第 8 字节 `0x08`、GNOME `auto` 空 URL——即 WPAD `http://wpad/wpad.dat`，只做 DNS 方式）。`detect_auto_system_proxy` 是 Auto 系统候选的同步入口：静态系统代理优先，否则取**已缓存** PAC 脚本里的第一个代理端点（actor 线程绝不做网络 IO，未命中后台刷新）。
- `protocol_proxy.rs`：**下载协议代理**（#292，`proxy_protocol_{http,ftp,hls,dash,bt,ed2k}`，设备本地）。空串保留旧行为，`direct://` 显式直连，其余是带端口的代理 URL；固定出口失败不回退。HTTP 家族仅在任务未指定代理、源链接未命中站点规则时使用协议出口，后续请求仍逐跳匹配规则。插件解析选定的协议与源链接所用出口不同时，按目标协议重解析一次，避免签名直链跨出口；起跑复用解析的协议配置快照。BT 协议出口覆盖原会话代理和仅代理 Tracker 的选择，变更重建会话；eD2K 服务器与节点走 SOCKS5 TCP，Kad 走 UDP ASSOCIATE。MCP 添加 `.torrent` 链接时的取种请求同样走 HTTP 协议出口。更新、订阅源等宿主请求不受协议出口影响，RSS 条目的 `.torrent` 取种目前也不走。
- `proxy_rules.rs` + `rule_route.rs`：**站点代理规则**（配置键 `proxy_rules`，JSON 数组，顺序即优先级；用户 2026-10 决定）。`domain`（`,`/`;`/空白分隔，自动含子域，IDN→punycode，IP 精确）或 `regex`（完整网址、不区分大小写、`size_limit` 1 MiB）→ 出口 `direct` / `system`（静态系统代理，不跑 PAC，检测不到直连）/ `manual`（全局手动字段，不全直连）/ `custom`（规则自带 URL）。四种全局模式下都生效；**任务设置优先**：只有 `proxy_url == ""` 的任务（及未自带代理的 RSS 订阅）看规则。只认 http/https/ftp/ftps，环回永不匹配。规则只挂在 `from_config_map` 产出的全局 `ProxyConfig.rules`（单槽编译缓存），`resolve()` 与一切派生出口恒为 `None`。任务级：`task_http_context` 返回 `TaskEgress`（链接命中 → 标签 `rule:*`、关 PAC / Auto 上下文；规则 client 构建失败时 router base 置空，让每个命中请求在 `client_for` 处报错，**不得**静默回退任务出口）；逐请求：`RequestSpec.egress`（`EgressRouter`）在 `http_request::send` 每跳换 client（命中他条规则才换，未命中沿用任务出口）；**插件解析过的任务以源链接（页面 URL）定任务出口**，解析产物视同重定向由 `rule_route::apply` 在 PAC 之前用最终链接重匹配（命中他条规则才改道，未命中沿用源链接出口——`youtube.com` 规则也管 googlevideo 下载）。Auto 故障转移跳过 `rule:*` 任务。插件请求的规则匹配见下方 `plugin/call_egress.rs` 条；宿主自身下载经 `egress::RoutedClients`。严格校验 `validate`（daemon `patch_config` 写入前拒绝、`daemon.config.proxyRoute` 草稿检查）与 `explain`（「测试网址」）也在这里，客户端不在本地匹配。只改规则走 `DownloadManager::set_proxy_rules`，不清 route_health / 连接上限。BT / eD2K 节点连接与 Webhook 不受规则影响。
- `pac.rs` + `pac_js.rs` + `pac_route.rs`：系统 PAC。脚本经 `egress::client_builder` 直连异步取回（http/https/file，2 MiB 上限，不含 `FindProxyForURL` 的响应视为劫持页拒收；成功 5min / 失败 30s、WPAD 失败 5min 缓存）。`pac_js`（仅 `plugins` feature，QuickJS，每次新建 Runtime、64 MiB / 3s 预算含脚本内有界 DNS）执行 `FindProxyForURL[Ex]`，按 Chromium 约定传 URL（https 只传 `scheme://host[:port]/`），结论按 (PAC, URL) 缓存 60s；无 JS 引擎或执行失败退化为端点提取（`evaluated=false`）。`pac_route::apply` 在 `run_http_family_task` 起跑时（resolver 补丁之后、任何请求之前，可被取消打断）按 `PacRouting` 修正出口：**System** 仅在无静态系统代理且脚本真正执行时按链接选出口（走代理时关多 CDN、多网卡），经 PAC 选中的代理以传输失败告终时 5 分钟内排到列表最后（Chromium 语义），否则保持历史行为；**Auto** 用本链接的 PAC 结论改写系统代理路径（直连 → 去掉，代理 → 改指该端点，缺席 → 补为备选，与手动代理同端点去重），单路径备用链路不改。任务等脚本最多 3s，WPAD 从不阻塞任务。任务级代理、None / Manual 模式不参与。
- `egress.rs`：**宿主自身外网请求的唯一出口**（受管组件、插件市场包、tracker / server.met / nodes.dat 订阅；agent 的自更新与嗅探规则包经 `daemon.egress.plan` 取同一方案）。客户端一律经 `Egress::routed` / `RoutedClients::new`（= 下载任务同一装配，跟随全局代理与站点规则：`new` 立即构建全局 client 保持坏代理快速失败，每个请求前 `client(url)` 按命中规则惰性取规则出口 client；`Egress` 每次读最新配置，调用方必须传含 `rules` 的全局配置而非 `resolve()` 后的）；`Egress::plan` 经 `proxy_endpoint_for` 按源 URL 匹配一次规则。内容有独立来源哈希 / 签名的载荷经 `Egress::route_verified` 按下载任务同一 resolver URL 规则交给插件改写（如 GitHub 加速，多插件命中按无人值守规则定案、不弹框），只接受单一 https 直链，改写地址失败或内容不符回退原地址。校验和、索引、版本清单等完整性锚只走代理、不交给插件。**用户配置的 GitHub 镜像 `component_mirror_base`（#847）是另一条独立通路**：受管组件与插件市场共用，只前缀替换 `github.com` / `api.github.com`（市场另把 `raw.githubusercontent.com/<o>/<r>/<ref>/<p>` 等价成 `github.com/<o>/<r>/raw/<ref>/<p>`），仅 https。**完整性锚先直连、失败才走镜像**（与组件 `fetch_expected_sha256` 同序）：市场索引由 `market.rs::index_attempts` 定序为「直连 → 镜像」，镜像那次尝试走带重定向守卫的 `download_clients`（逐跳 https + 字面量 IP 守卫，http 降级 / 内网跳转算镜像失败），镜像返回低于 sequence 高水位的旧索引同样视为镜像失败，直连返回的回退才是硬错误；镜像结果只补可用性、**不推进高水位**（`next_watermark`，防恶意镜像报超大 sequence 让真实上游永久判回滚）；**可被 `content_hash` 钉住的包**才镜像优先：用户镜像 → 插件改写 → 原地址，任何失败回退。下载任务的拦截器阶段不作用于宿主自身下载。
- `plugin/call_egress.rs` + `plugin/bridge.rs`：**插件调用出口**。每次插件调用（任务解析、新建下载预解析、`route_with_plugins`、插件订阅、登录）带一个 `CallEgress`（`HostContext.egress` → `BridgeHttpRequest` / `YtdlpSpec` 的 serde-skip 字段，脚本不可见）。逐请求：命中站点规则（`flux.fetch` 按请求 URL、yt-dlp 按首个位置参数）→ 规则出口；否则调用的 fallback。fallback 由 `plan_call` 按**源链接**定（同 `task_http_context` 口径）：任务 / 订阅自带代理（不看规则）> 源链接命中的规则 > 全局模式（System 现场检测）> Auto 计划（已排程备用链路或 `pick_auto_takeoff` 起飞，其余未试、未阻断的代理按先验降序、直连最后）。无调用级出口（常驻宿主、通知钩子、元数据探测 / 失败阶段拦截器）按全局规则 + 全局模式现场解析。dev 插件同样遵循规则与代理，私网 / 本地域恒直连。yt-dlp：显式出口恒注入 `--proxy`（直连注入空值），全局 None 与 Auto 直连路径不注入（插件自带 `--proxy` 仍可用）。**Auto 换路**（`PluginManager::run_planned`）：一步失败且 `NetObserver` 证实走 fallback 的请求断在传输层（fetch 经 `net_failure::classify` 并在错误文案追加 `[net:*]`；yt-dlp 看 `ERROR:` 行特征或超时；或墙钟超时时 fallback 请求仍未完成）、整机网络可达 → `record_path_failure(源链接 host)` 并换下一步重跑；判据不读插件抛出的文案。超时时仍在等网络不计入熔断。**解析与下载同出口**：任务解析在 actor 上制定计划（`resolve_egress_plan`），worker 同一占位 / 世代 / 取消令牌内重跑（选择框只在成功后出现，不重复询问）；回流 `absorb_resolve_egress` 把断过的路径并入 `auto_failover_attempts`，成功时记 `ResolvedEgress`，起跑 `take_start_route` 一次性消费：以源链接定出口，Auto 下以 `ForcedRoute` 单路径钉在解析所用路径（无备选、不竞速、PAC 不改写；标签复用 `direct` / `proxy:cached:*` / `proxy:failover:*` / `direct:failover`），并禁用多网卡聚合。下载失败换路排出的目标在下一次恢复时成为解析计划首步。拦截器经 `intercept::sync_egress`（起跑、规则改道 / PAC 之后、探测竞速接管时）跟随任务当前出口。
- `auto_proxy.rs` + `path_scheduler.rs` + `cdn/node_pool.rs`：`ProxyMode::Auto` 是**多路径调度**，没有「采样→一次性热切换」状态机。直连（SYS + 多 CDN 钉定节点）、手动代理、系统代理（同端点去重）都是同一 `NodePool` 的路径；探索即真实分段下载（字节写入文件、零丢弃）。租借规则（`path_scheduler` 纯判据）：冷路径只在 ≥1MiB 的工作上分 1 条探索连接（coordinator 额外放出至多 1 个探索 worker）；失败只降排序不降速率估计（连续 3 次才踢）；单连接估计低于最优一半的路径出竞争集；竞争集内按 cap 分散、按 score 择优；开放式首段/plain GET 只留起飞路径。在途连接按完成时间判据（剩余/本连接速率 > 2×剩余/最优实证速率 + 1s；不设剩余字节下限——建连开销已在交接侧计入，下限会让极慢连接握住拆分最小片以下的尾部碎片拖尾；最优基准只认本任务窗口样本或完成租约，不认先验）在当前字节处抢占交接，整窗零字节即判停滞。代理路径错误归因路径本身（含 Range 失效/错位，翻译为 `CdnNodeFailed` 回收重派），validator 不一致（`VersionChanged` 或 206 路径的 `Other("validator mismatch")`）立即踢除该路径并记 NoSwitch；SYS 上的传输层失败在仍有其它路径存活时同样回收重派（每任务 8 次配额，耗尽后按原语义上抛）；交接窗口抑制 ramp 评估/收缩，用过备选路径的任务不学习域名连接上限/起步提示。跨任务先验 `route_health.rs`：每 (host, 路径) 的单连接速率对数折扣均值（半衰 12h，config `auto_route_health` v3，网络指纹（出口 LAN IP）epoch——换网整表丢弃、**离线=unknown 不清表**；系统代理端点另成 epoch，见下条），只用于起飞排序（代理先验须领先直连 1.5× 才以代理起飞，近期走不通的路径不起飞）与备选路径初值，实测首窗即覆盖。云端只提供 CDN hints 排序先验，不参与路由决策、不新增遥测。failover **独立于通用重试配额**：手动代理、系统代理、本地直连在一个自动恢复周期内各尝试至多一次（先验更快的代理优先，近期走不通的跳过），三路均失败后只服从通用重试，杜绝 ping-pong。主导链路（窗口累计字节最多的路径）落 `tasks.auto_route` + `EngineEvent::TaskRouteChanged`（wire 标签不变：`direct[:sampled|:pinned|:failover]` / `proxy:{sampled,cached,failover}:{manual,system}`）。代理设置变更同点清 `route_health` + `domain_conn_caps` + failover 状态。
- Auto 换路的判据与学习（`net_failure.rs` + `auto_probe.rs` + `route_health.rs`）：
  - **传输失败只按类型分类**：`net_failure::classify` 读 `io::ErrorKind`、reqwest `is_timeout`/`is_connect`、Windows SChannel HRESULT 与依赖库固定英文前缀，结果以 `[net:<code>]` 标签追加进 HTTP 任务错误文案；`is_route_transport_error` / `is_retriable_error` 有标签即以标签为准（`tls` 不同路径重试），无标签（FTP/HLS/DASH、旧库存量）才回退关键词。reqwest 0.12 的 Display 不含根因、中文 Windows 的 OS 描述是本地化文本，关键词必漏。
  - **探测阶段竞速**（RFC 8305 式）：Auto 有备选路径的 GET 类任务，序幕单 GET 探测与下载器自探测都经 `auto_probe::race_probe`——起飞路径一轮断在传输层立即放出全部备选；拿到 HTTP 应答则撤销错峰、不竞速；否则错峰到点放出（有先验 2s / 无先验 1s / 已阻断 0）。第一条成功路径胜出并就地接管 `DownloadParams`（client、`proxy_config`、`AutoProxyCtx`、改走代理时关多 CDN）与路由标签（起飞失败 → `*:failover`，只是慢 → `*:sampled`）。
  - **路径失败权重**：传输失败记 `record_path_failure`（1h 半衰、封顶 4），`path_blocked` 的路径不选作起飞（`pick_auto_takeoff`）、不作 failover 目标、竞速错峰为 0；任一成功实测清零。来源：探测竞速（胜出时含起飞路径）、manager 任务级失败（按标签归因路径）、coordinator 踢除 Auto 路径 / SYS 改道（每任务每路由一次）。
  - **网络指纹只含出口 LAN IP**；系统代理端点单独 `sys` epoch，换成另一已知端点只作废 system 路径，关闭系统代理不清表（格式 v3）。
  - **单路径也学习**：一次性备用链路带无备选的 `AutoProxyCtx`（不竞速、不多路径），coordinator 照常回写先验；单流下载 ≥4MiB 且 ≥2s、未开限速时按任务速率回写起飞路径先验。
  - 限速下不再整体关闭多路径：只有限速器本窗确有节流等待且本任务吞吐 ≥0.5×限速才视为 app-limited（不采样、不改道）。Auto 多路径中 SYS 租约的**传输层失败**只重试 2 次即交节点池改道，HTTP 类瞬时错误仍按 5 次。
- `multi_nic.rs`（config `multi_nic_enabled`，默认关，仅桌面 target 编译 `if-addrs`）：多网卡聚合下载。manager 只折算任务级输入（走代理/Auto 多路径 → `blocked_by_proxy`）；coordinator 起飞后后台 `prepare_links`（解析目标 → UDP connect 探主链路 → 枚举网卡 → 纯判据 `plan_links`），首个完整 ramp 窗口经 `NodePool::add_links` 挂入 `RoutePath::Link(ifindex)` 冷槽位，首连接不等待。规划拒绝：fake-IP（198.18/15，TUN 代理）、局域网/CGNAT 目标、主链路是隧道/点对点（防绕开 VPN）；额外链路排除隧道/虚拟网卡、与已选链路同子网或同 /64（同一路由器 = 同一上游）、目标不具备的地址族、5 分钟内被踢过的网卡（进程内记忆，键含本地地址）。出口绑定：Linux/macOS `interface`（SO_BINDTODEVICE/IP_BOUND_IF），Windows `local_address`（强主机模型，单地址族），链路 client 的 DNS 只返回该链路地址族。调度：链路之间按独立容量注水（容量 = 单连接估计 × 上窗连接数，新租约给「容量/(在途+1)」最高者，≥5% 总容量的空闲链路保底 1 条），不走竞争集；链路最后一条连接只在停滞时抢占；链路路径不写 `route_health` 先验、计入 `alternates_used`（不学域名连接上限）。事件：`TaskCdnEvent` kind `links`/`links_off`（原因码 `multi_nic::off_reason`），节点标签 `NIC:<网卡名>`；单节点池无 sink 时事件暂存，由 `Multipath::poll_links` 每窗转发。生产宿主为 daemon；GPUI（`crates/settings` 下载页「连接与性能」，`SettingsRow::explain` 点击「?」出说明对话框）提供开关。
- `net_probe.rs` + `net_iface.rs`：**网络诊断**（daemon `daemon.net.measureRoutes` / `daemon.net.interfaces`，AI 助手 `fd_measure_routes` / `fd_get_net_interfaces`；测速作为 network 类工具按每次提问的名称及版本协商、逐次确认后才经 agent 内部调用，网关与移动通道拒绝直接调用；`native/agent/src/gateway/download_diagnostics.rs` 的主动目录检查通过一次性票绑定目录句柄，普通 RPC 禁止转发内部探测）。测速只测用户指定任务的地址（复用任务的 Cookie / Referer / 请求头 / 站点凭据 / UA，经 `DownloadManager::probe_egress` 取与任务起跑同一出口）或用户给的 URL，绝不连 FluxDown 自有服务器（用户 2026-11-27 决定）；路线 `current` / `direct` / `system` / `manual` / 不含凭据的代理 URL，依次执行互不抢带宽，多连接 `bytes=N-` Range 读进内存即丢弃，不建任务、不写盘 / 库 / 设置；进程内同时只允许一次测量（`MeasuringGuard`，第二个返回 `Busy`）。准备在 actor 内，传输经 `measure_routes_future` 在 actor 外，调用方断开（`ack.closed()`）即停。DNS / 建连 / TLS 计时是独立的一次手工握手（reqwest 不暴露阶段耗时；经代理时计时对象是代理）。`net_iface` 只给地址范围分类不给地址（公网 DNS 服务器除外），链路速率 / MTU / 默认路由 / DNS：Linux 读 `/sys`、`/proc`（Wi-Fi 速率 `iw dev <n> link`），macOS `ifconfig -a -v` + `route -n get`，Windows 一次 PowerShell（`Get-NetAdapter` / `Get-NetRoute` / `Get-DnsClientServerAddress`）；固定命令不拼外部输入，均经 `proc::no_console_window`；取不到的事实进 `notes`。e2e：`tests/engine/net_measure.rs`。
- `disk_space.rs`：跨平台余量查询（HLS remux/DASH mux ENOSPC 预检）；Unix 原始块数与块大小经 `Into<u64>` 无损扩展后饱和相乘，兼容不同 ABI 的字段宽度，避免同类型强转触发 Clippy。
- `proc.rs`：`no_console_window` —— **每个 console 子进程 spawn 都必须包裹**（ffmpeg/ffprobe/yt-dlp/tar/探版），防 Windows 闪窗。
- `data_dir.rs`：数据目录解析（Windows 便携 `<exe>/portable_data` via `portable` 标记 vs 安装 `%LOCALAPPDATA%`；Linux XDG；macOS App Support；Android files dir）+ 旧版迁移。已有数据迁移不随旧客户端工程退役删除。
- `logger.rs`：全局文件日志宏 `log_info!`/`log_error!`（`#[macro_export]`，`$crate` 前缀跨 crate 安全；每文件顶显式 `use`）。
- `model.rs`/`events.rs`/`selection.rs`：领域类型 / `EngineEvent`（`#[non_exhaustive]`）+ `EventSink` / `HostSelection`。
- `site_auth.rs`：站点 HTTP Basic 凭据存于设备本地 config `site_auth_credentials`。`site_key` 仅支持 HTTP/HTTPS，键为 `scheme://host[:port]`（host 小写、默认端口省略），HTTP 与 HTTPS 隔离；`parse_store` 读取旧 `host` / `host:port` 键时补 `https://`，同站点新旧键并存以新键优先。`download_manager::apply_site_auth` 把凭据注入任务 `extra_headers`，显式用户名/密码优先；无显式凭据且已有 Authorization 时不覆盖。
- `webhook.rs`：`WebhookDispatcher::emit` 同步筛选端点并入队，网络 IO 在端点 worker，失败不影响下载状态。每端点一个有界 FIFO（待投递上限 256），保留事件按 `emit` 入队顺序串行发送；满队列丢最旧待投递项并累计丢弃数，worker 优先写汇总失败投递记录（0 次尝试），不是每条事件派生一个等待任务。全局出站并发 4；dispatcher 释放时关闭队列、唤醒 worker 退出。端点表 `webhook.endpoints` 宽松解析：整份不是 JSON 数组才保留旧表，非对象元素逐项跳过，字段类型不符回退默认值（`lenient` 模块；GPUI `parse_endpoints` / Web `parseEndpoint` 同规则）。`task.created` / `task.started` 早于探测，`download_manager::webhook_task_event` 对空 `file_name` 用 `webhook_provisional_file_name`（http(s)/ftp 路径末段、磁力 `dn=`）补临时名，不带 query。
- `rss/`（`model`/`parser`/`filter`/`mod`）：订阅自动下载。`RssManager` 挂在 `DownloadManager.rss` 上。宿主提供 60s 节拍和有待派发订阅时的一次性唤醒（`next_dispatch()`），抓取 off-actor，回流经 `on_rss_event()` 落库，建任务仍收敛到 `create_task`。自动检查按最早到期排序。主动刷新和自动检查共用站点名额，站点按订阅地址的可注册域归组，IP 和单标签主机按主机名归组。无 HTTP 地址的订阅按 provider 归组。`subscription::SubscriptionProvider` 是 RSS 与插件订阅共用的 provider 分支：插件在 manifest 的 `subscriptions` 声明 `providerId` + `entry`，由 `PluginManager` 动态路由到 `globalThis.subscribe(ctx)`，返回规范化 `ParsedFeed`，并可通过 `flux.fetch` 请求平台接口。provider 不负责调度、退避、去重、过滤、落库或建任务。三层去重：guid → 单轮上限（超额留 `New` 下轮从旧到新续派）→ 智能剧集去重（识别失败即放行）。

  **两层失败退避不能混为一谈**：订阅 feed 抓取按 `effective_interval_secs` 使用「配置间隔 × `2^fail_count`」，封顶 6h 但绝不短于配置间隔，成功清零，**不自动停用订阅**。条目的种子抓取失败由 `record_torrent_failure` 保持 `New` 并写 `torrent_fetch_failed`，退避为 `600s × 2^(fetch_failures-1)`、封顶 24h；`rss_items.fetch_failures` / `retry_after` 落库，重启不丢退避。`db::rss_dispatchable_items` 仅选到期条目，未失败条目优先，避免失效种子长期占住 `max_per_fetch`；建任务成功或用户手动下载清零条目退避，手动下载不受其限制。

  **条目图片预览**：`rss/preview.rs` 按需抓取已保存的图片引用并逐跳校验目标，生成有界缩略图。RSS 预览与 `plugin/images.rs` 共用 `raster.rs` 的栅格解码、缩放及解码并发限额。
  `rss/parser.rs` 直接使用锁文件中已有的 `html5ever` tokenizer 解析 `<description>` 中的 HTML 片段，按 HTML 规则处理属性、字符引用和原始文本元素；`quick-xml` 只用于 feed 的 XML 层，正则不承担 HTML 分词。`image` 不再依赖 `plugins` feature：禁用插件的宿主也需要在引擎内限制源字节、解码尺寸和并发量，并把原图转换为有界 PNG 后才交给客户端。

  **移动端核心体积实测**（完整 PR 对比，不是单个依赖的增量）：以 `main` 的 `d4ed9eda` 对比 `61841aa9`，两版均用 Rust 1.100.0、`--locked --release` 编译 `fluxdown_mobile` arm64。Android（NDK r29、API 26、默认 feature）`.so` 为 45,363,568 → 46,777,912 字节；iOS Store（部署目标 26.1、`--no-default-features`）`.a` 为 333,619,328 → 352,442,368 字节。两者都是核心库，不是 APK / IPA 大小。

  **enclosure MIME 参与种子识别**：`parser::extract_enclosure` / `map_entry` 保存下载目标声明的 `enclosure_type`（RSS enclosure / media:content、Atom enclosure link；没有 enclosure 时取回退链接的 type），去参数、去空白并转小写。`application/x-bittorrent` 即使 URL 没有扩展名也走「先抓种子字节 → 建 BT 任务」，不只看 URL 形态；magnet 不走种子抓取，二段 resolver 条目的计划不沿用 enclosure MIME。

  `filter.rs` 是纯函数单测主战场，**Web TS 有一份逐条对齐的镜像**（`web/src/pages/rss/filter.ts`）供规则预览用——改任一侧必须同步两处。

  **「无人值守」是 RSS 的核心不变式**——订阅可能半夜抓到 5 集，任何需要用户点一下才能继续的东西都是 bug：① BT 条目建任务时 `NewTaskSpec.unattended_selection=true`，**启动前**落库全选与 `tasks.unattended=1`（HLS/变体选择也静默），否则条目已标「已下载」却仍在等选择；② 引擎内部创建任务也必须通过宿主发布完整任务事实，不能只推缺少队列等字段的进度；③ 手动「重新下载」对**任何**状态（含已下载）都放行。

  **删除任务不触发自动重下**：单删/批删在同一事务清空 RSS 条目的任务回链，将原 `Downloaded` 改为 `Ignored`，普通删除写 `task_removed`，BT 重复占位清理（含启动补扫）写 `duplicate_torrent`；其余处置状态保留。不能退回 `New`，否则下轮会重新派发。四端按原因显示徽标，无原因时仍为「已忽略」。提交后仅广播受影响订阅，手动下载仍对任何状态开放。

### 受管组件子系统（`components/`，`components` feature）
外部二进制 **ffmpeg + yt-dlp** 的按需安装器/解析器（**不打包**，合规边界——用户在设置「组件」页触发下载）。解析优先级 `manual`（config path）→ `managed`（`<data_dir>/bin/`）→ `system` PATH，wire 为 `ComponentSource{Manual,Managed,System,None}`。ffmpeg = FFmpeg-Builds/FFmpeg-Builds（原 BtbN/FFmpeg-Builds，2026-11 整仓迁移，#1152）静态归档（取单文件，macOS 不支持受管）；yt-dlp = 单平台二进制（全平台）。资产与校验文件 URL 须落在 `UPSTREAM_DOWNLOAD_PREFIX`（按原始上游地址校验，在用户镜像 / 插件改写之前）；上游再迁仓必须同改 `ffmpeg.rs` 的 `RELEASE_API` / `UPSTREAM_DOWNLOAD_PREFIX` 与官网 `api/components/[name].ts`。两个组件的版本列表及 FFmpeg 安装元数据按「用户配置的 HTTPS 镜像 → 官网 `fluxdown.com/api/components` → 直连 GitHub」获取；yt-dlp 安装优先使用用户配置的镜像请求指定 tag 或 latest，再尝试直连 GitHub，最后从官网近期列表中匹配。**被两处消费**：插件 `flux.ffmpeg`/`flux.ytdlp` 能力面 + 设置「组件」UI。载荷下载（`components/segmented.rs`，#453）：`Range: bytes=0-0` 探测 → 206 且总长已知、未压缩时预分配并按 `SEGMENT_POLICY`（≤4 段、每段 ≥2MiB）并发 Range 写入，单段断流 / 30s 停滞 / 5xx·408·429 从断点退避重试（3 次，2s 起倍增），任一段最终失败整体回退单流；探测回 200 则直接把该响应当单流消费。哈希对落盘文件读回计算，多来源（用户镜像 → 插件改写 → 原址）回退与「不符即删」不变。不进任务列表、不跨安装续传。

`fetch_release_metadata` 只在当前操作的元数据选择成功时停止回退，即使来源返回 HTTP 200。FFmpeg 安装按当前平台及精确指定版本选择归档，且同一 Release 必须提供校验文件；两个组件的列表拒绝错误结构或无可用版本的响应。yt-dlp 官网回退只匹配精确指定的稳定 tag；未指定时按缓存顺序选首个同时提供平台二进制和校验文件的稳定版。

**Android**（用户 2026-12-28 要求手机支持组件，`components/android/`）：官方都没有 Android 构建，取 Maven Central 上 `youtubedl-android` 的 AAR，只下载本机架构连续的那一段字节（`segmented.rs::ByteWindow`），偏移、长度、SHA-256 写死在 `install.rs`，所以镜像可以随意换；升级版本时用新 AAR 重算全部常量。FFmpeg 按内存页大小选：4 KB 用 7.0.1（自成一套、小一半），16 KB 用 7.1.1（前者的库没有按 16 KB 对齐）。7.1.1 的 WebP 库同样没对齐（上游 yausername/youtubedl-android#365 未修），安装时由 `elf.rs` 去掉 libavcodec 对它的依赖，16 KB 设备因此不能输出 WebP；上游修好后换新包并删掉 `elf.rs`。yt-dlp 是官方 zipapp 加一份 Python 与 QuickJS 运行时，yt-dlp 本体仍可单独更新。Android 10 起不能直接执行数据目录里的文件，一律经系统链接器启动；所有启动点都走 `components::tool_command`，新增启动点不得直接 `Command::new`，yt-dlp 自己拉起的 ffmpeg / qjs 由 `bootstrap.py` 改写。iOS 不允许启动别的程序，`managedSupported` 为 false，界面说明改用远端主机。

**插件在 `main` 里用 ffmpeg / ffprobe**：`run({ taskId, … })` 与 `recordArtifact(name, { taskId })`，要同时有 `ffmpeg` 与 `tasks` 权限，目录只来自已完成任务的 `save_dir`（`host_manager.rs::FinishedTaskFiles`）。`main` 单次调用上限 30 秒，长转换不等待；工具运行期间计入 `inflight`，宿主不会被空闲回收。示例 `packages/plugin-sdk/examples/media-tools`。

---

## 插件系统（`native/engine/src/plugin`，`plugins` feature）

**可选、可失败的下载任务中间层**，JS 编写（rquickjs 沙箱），声明式设置项（双端自动生成表单）。两个正交能力平面 + 门控工具面：

- **订阅平面**：manifest `subscriptions:[{providerId,entry,timeoutMs}]` 声明 provider，脚本导出 `globalThis.subscribe(ctx)`，通过 `flux.fetch` 自主完成平台请求/解析，返回 `{title,link,items:[{guid,title,link,enclosureUrl,resolverItem,enclosureLength,pubDate}]}`（`providerId` 不得占用内置 `rss`；单条非法跳过并记日志，全部非法才算失败；`ctx.providerConfig` 空值归一为 `{}`）；宿主自动把它挂到公共订阅调度，插件安装/启停后由动态路由读取最新快照。
- **Resolver 平面**：`resolve(url,ctx)→{url}|{manifest}|null`。协议判定**之前**惰性执行、**off-actor**（防冻结 actor），命中后 fail-closed（失败进 status=4，绝不把 HTML 当视频存）。惰性 = 每次 start/resume 重跑，天然防直链过期。支持两段式：初段返 manifest 清单 → 引擎裂变为任务组；二段（`ctx.resolverItem`）返直链。`multi:true` 触发新建对话框前置预解析（`begin_resolve_preview` 只读）。预算按 manifest `resolvers[0]`：`timeoutMs`（默认 10 s，`quickjs.rs::RESOLVE_TIMEOUT_CEILING` = 120 s 硬顶，墙钟与中断预算同值；0.6.8 及更早为 30 s）、`memoryLimitMb`（默认 64 MiB，`manager.rs::RESOLVE_MEMORY_CEILING` = 512 MiB 硬顶），见 `manager.rs::resolve_budget_for`；auth / subscription / 拦截器预算不读这两个字段，仍是 30 s 硬顶（`HARD_TIMEOUT_CEILING`）。中断预算耗尽归为 `PluginError::Timeout`（计入熔断）；解析失败写 `[plugin-resolve] … resolve failed` 日志。
- **通知平面**：onStart/onDone/onError/onMetaProbed，全 fire-and-forget（失败仅记日志/超时/`try_acquire`，绝不影响任务状态）；仅 onError 内可 `flux.task.requestRetry`。
- **视图图片资源**：`main.imageHosts` 是独立于桌面脚本的图片来源白名单，纳入 `network_hosts()` 的授权并集；`ctx.images.load` / `flux.images.load({session,…})` 经 `bridge.rs` 的受控二进制请求与 `images.rs` 的限额解码生成静态 PNG，视图树只传 `flux-image:<uuid>`。同会话按 PNG 内容去重（与来源缓存独立），长期翻页用 `ctx.images.release(src)` / `flux.images.release({session,src})` 显式释放已无用途的引用，不按可见性或读取时间淘汰；相同内容共享引用，释放前须移除所有用途（含预加载状态）。`host_manager.rs` 绑定活跃会话、关闭/过期/卸载同步释放；四次加载并发，额外请求排队最多三秒；认证插件不复用来源缓存，避免凭据轮换后命中旧图。`ctx.images.loadInBackground(opts, cb)`（可选 API，插件需特性检测）由 `image_load_background` 在插件串行队列外执行同一加载（全局在途 32、JS 每会话待回调 16，超限同步抛错），完成后以 `HostCall::ImageReady` 入队回调；会话已关闭则不入队，JS 侧执行前再经 `__flux_view_is_active` 复核。图片 HTTP client 缓存隔离代理、私网许可、同源限制及来源白名单；daemon `/plugin-images/{session}/{id}` 与 agent `/api/web/plugin-images/{session}/{id}` 走 HTTP 鉴权、`no-store`，GPUI/Web 不直连源站。
- **门控工具面**（manifest `permissions` 声明才注入）：
  - `flux.auth`（`permissions:["auth"]`）：宿主持久化插件认证档案；`save/get/remove` 管理
    Cookie、Bearer、Basic 或自定义 Header。站点键**含 scheme**（`{scheme}://host[:port]`，
    `auth::site_key`）——同 host 的 http/https 是两个不同站点，https 登录态绝不隐式复用到
    http 请求（H-3，防明文 MITM 窃取）；裸 host 输入默认按 https 规范化，插件要登记明确
    允许明文的站点必须自己传 `"http://host"`。`flux.fetch` 按显式 `authRef`（空串视同未传，
    M-5）或插件+站点默认引用自动注入（仅对声明 `auth` 权限的插件推导默认引用），认证档案
    绑定插件和目标站点，过期时隐式引用跳过注入、显式 `authRef` 返回 `authentication_required`。
    档案按 `plugin.<identity>.auth.<site>` 独立配置键保存；旧版整表键 `plugin_auth_profiles`
    仅作迁移兼容，解析失败时记日志丢弃而非 fail-closed 卡死 save/remove/purge（M-1）。
    `flux.fetch` 返回的同名多值响应头以换行符（`\n`）拼接。auth 平面独立信号量
    （容量 2）+独立预算（`auth.timeoutMs` 可选，默认 30s，30s 硬顶），不与 resolve 共享、
    不计入 resolve 熔断（M-2）。凭据清理只挂用户主动 `uninstall`，安装失败的回滚
    `purge`（含其内部 `plugin.<id>.` 前缀清理）不删凭据（M-4）。
  - 登录入口（manifest `auth.entry`）：宿主 RPC `daemon.plugin.auth` 以
    `begin`/`poll`/`cancel`/`logout`/`status` 调用 `globalThis.authenticate(ctx)`；插件返回二维码挑战，
    成功后用 `flux.auth.save` 提交凭据。`logout` 在插件被禁用时也放行——不跑插件 JS，
    直接走宿主兜底删除凭据（M-3）；`poll` 回包省略 `challenge`/`challengeType` 时客户端
    保留上一帧。
  - `flux.ffmpeg`/`flux.ffprobe`（`permissions:["ffmpeg"]`）：近乎全量 argv，**封网 + 封越牢路径**（拒 URL scheme/绝对路径/`..`），牢笼 = 产物目录（仅 onDone 类有产物钩子可用），sema=2，300s/1800s 超时。
  - `flux.ytdlp`（`permissions:["ytdlp"]`）：允许网络抓站，但参数走 `bridge::ytdlp_option_kind` **白名单**，不是危险开关黑名单。只接受列出的完整长选项（带值选项可用 `--name=value`）和独立短选项，拒绝长选项缩写、合并 / 紧贴值的短选项、未知开关及参数数量不匹配；位置参数仅允许 HTTP/HTTPS URL。路径型参数（含 `-o` / `-P` 的类型前缀与 `--print-to-file` 的目标文件）必须是牢笼内相对路径，拒绝绝对路径、盘符、`..`、家目录 / 环境变量展开；`--js-runtimes` 只收裸运行时名，不收可执行路径。执行 / 配置 / 插件加载、浏览器 / netrc 凭据、任意下载器 / 后处理参数等能力不在允许表内。宿主注入 `--ignore-config`、可信 `--ffmpeg-location`（插件不能覆盖）和牢笼内 `--cache-dir`；resolve + 全 hook 可用。
  - `flux.fs`：per-plugin 通用临时文件读写（扁平安全名 + 单文件 8MB/总量 64MB/文件数 100 上限 + unix 0600），取代"每种输入给工具加类型化字段"的反模式。

**插件工作区**：`bridge::plugin_workspace` 统一生成 `<data_dir>/plugins-work/<encoded_id>/`，供 `flux.fs`、`flux.ytdlp` 的牢笼 / cwd 及卸载清理共用（yt-dlp 可另选牢笼内安全 subdir）。identity 按字节作无碰撞编码：`[A-Za-z0-9-]` 原样保留，其余字节一律写成 `_XX`（两位小写十六进制），包括 `_` → `_5f`、`@` → `_40`、`.` → `_2e`；不能用「特殊字符统一替换成下划线」的有碰撞目录名。

**manifest v2（`main` / `contributes`）**：`main = {entry: *.js, events ⊆ VALID_EVENTS, background}`（`background:true` 需 `background` 权限）是 daemon 常驻宿主入口；`contributes = {views ≤16, commands ≤32, sniffRules?, pageScripts ≤16, archive?}`（空数组等同未声明）。view `{id ^[a-z][a-z0-9-]{0,31}$, title 1–40 字符, location activity|settings|taskDetail|window|auth（settings ≤1；auth ≤1 且要求顶层声明 `auth`，承载登录弹窗，旧宿主因未知 location 拒载故作者需设 `minAppVersion`）, desktop?: {entry *.js|*.mjs, networkHosts ≤64, width/height [240,4096] 仅 window}, icon?: 包内 *.svg（加载期读入，≤16 KiB、UTF-8、SVG 文档，经 `PluginViewDeclDto.icon_svg` 下发，客户端按单色蒙版着色）}`；无 `desktop` 的 view 与全部 command 要求有 `main`；带 `desktop` 要求 `desktop` 权限；`sniffRules` 为 `*.json` 且要求 `browserRules`，加载时校验 ≤256 KiB、`format=="fluxdown-sniff-pack"`、≤500 条。`desktop.entry` 只由 GPUI gpui-shell 执行，**引擎从不编译它**，加载时只核对存在。权限全集见 `VALID_PERMISSIONS`（`ffmpeg|ytdlp|auth|tasks|browserRules|desktop|background|intercept|pageScripts|archive`）；风险 `PluginManifest::risk()`：含 `desktop` 或 `pageScripts` = full，含其余任一 = elevated，否则 standard。跨实现夹具 `plugin/fixtures/manifest_cases.json` 由 Rust `manifest_fixture_cases`、SDK `packages/plugin-sdk/src/manifest.ts` 共用；索引仓准入用已发布 SDK 的 `dist/manifest.mjs`（见下文「官方索引发布」）。下发：`PluginDto.{contributions, risk, network_hosts, consent_pending, consent_pending_hosts, package_dir}`。

`contributes.archiveRules` 可与 `archive` JS 共存或单独使用：声明 `{entry: package-relative .json, publicKey: 64 位 Ed25519 hex, updateUrl?: public HTTPS}` 并需 `archive` 权限；签名种子随安装校验，规则包签名覆盖原始 UTF-8 payload 字节。规则限定文件名 glob、扩展名、来源元数据与完成文件头 4 KiB 前缀匹配，不运行远程代码。`flux.archiveRules.status()/update()` 仅 resident main 可读取 / 刷新当前插件状态。
**插件分类与建目录**：`contributes.archive` 指向包内 JS 文件，需 `archive` 权限（elevated）。默认目录跟随授权通过 `CategoryRouteDto` 传递，即使没有配置分类目录也保留空规则路由；显式目录不授权。隔离入口接收 `ArchiveContext{fileName,metadata?,isGroup,phase,createdDate,detectedType?}`；新结果 `{directories:[...]}` 相对已授权默认根目录创建多级目录，不要求既有分类命中，旧 `{folderName}` 仍仅追加在命中的分类目录下。宿主校验单段安全性、深度与总长度，并逐级检查目录边界；插件不能改根目录、文件名或任意任务。来源解析器的 `archiveMetadata` 提供平台、作者、系列、合集身份与展示名（无凭据、URL、路径），保存在 `tasks.category_route` JSON；仅有元数据而 `base_dir` 为空不构成移动授权。任务组只在根调用，保留成员 `rel_path`，二段解析不覆盖组根事实；eD2K 不接管。**BT 仅在首次完成时**，恰有一个实际选中的非 padding 文件且拥有授权默认目录时，才运行完成阶段内容分类并可移动整个任务根目录；这也适用于多文件种子中只选了一个文件。保留种子内部相对布局、文件名及边界块，走 BT 存储迁移 journal 并恢复做种。多选、显式目录或识别无结果/错误/冲突均留在原目录；不预测初始归档目录，完成后的异步移动可能让文件短暂留在原处，随后通过位置变更事件更新（不改变侧栏）。完成选择消费一次，之后更改选片、做种或重启都不重新归档。分类规则、布局及编辑器由插件维护，宿主不引入通用规则引擎或独立整理设置。实现见 `plugin/runtime.rs::ArchiveResult`、`plugin/interceptors.rs::archive_directories`、`category_route.rs::{archive_group_root,route_before_start,relocate_completed}`；BT 完成路径规划落点 `download_manager/bt_archive.rs`、存储迁移 `bt_storage_ops.rs`；SDK `src/types/flux.d.ts` 与官网 callback 文档同步。

**任务组名不建目录、单条目不成组**（用户 2026-11-28 决定）：任务组是逻辑分组，组名只用于显示与插件 `ArchiveContext.fileName`，不建目录。组根 = 基础保存目录（或分类 / 插件归档结果）+ 全体成员相对路径的最长公共目录（`group_dirs::common_member_dir`，含 `..` / 反斜杠的路径不折叠），成员按去掉公共目录后的相对路径落在组根下，磁盘布局与清单 `path` 一致；有公共目录时组名改用该目录名（分享只有一个文件夹时组就是这个文件夹，组内不重复一层），否则用请求 / 清单名。旧 `folderName` 结果不再追加组名层。`create_task_group` 只有一个条目时不建组行，直接建普通任务（无子路径沿用分类路由；未显式给插件时按 `match_multi_resolver` 绑定，与组成员同规则），返回 `GroupCreation::Task`，wire `CreateGroupResponse.taskId`（`groupId` 为空；iOS 据此提示「任务已添加」）。组行 `task_groups.base_dir` 记录折叠前的基础目录：删除成员后的空目录清理一路清到它为止（折叠出的多级公共目录都删，基础目录本身不删）；旧组 `base_dir` 为空，回退为止于组根，组根目录名与组名一致时才可删。落点 `download_manager/groups.rs::{create_task_group, create_manifest_task}` / 清单裂变、`category_route.rs::archive_group_root`、`download_manager/group_dirs.rs`。

归档结果也可为互斥的 `{category:"audio"}`（`video/audio/document/image/program/archive/other`），仅接受单文件 complete 阶段；宿主以 `categoryRouting:true` 宣告能力。`CategoryRouteDto.archiveCategories` 与引擎 `CategoryRoute.archive_categories` 保存提交时可见内置分类 `builtinType → saveDir` 快照，GPUI / agent / 移动端共用 protocol 构建，Web `categoryRoute.ts` 镜像。分类名称不参与匹配；隐藏、未配置目录、缺失分类时不搬动，不猜自定义分类，也不自行创建本地化类型目录。HTTP 完成收尾与 BT 存储迁移共用此目录选择语义；设置改动只影响之后提交的任务，历史任务不追随新路径。

签名 `archiveRules` 包更新仍经统一 egress 与公网 DNS 守卫，启用时持续进行 24 小时一次的公网 HTTPS 检查；手动刷新可立即检查。最近检查时间与错误仅保存在内存中；仅提升新规则包时持久化规则内容及单调序号水位。坏签名、回滚或网络失败保留最后有效规则。它使用原有 `fluxdown-archive-rules` 格式，与分类插件自己的布局 JSON 不同，不能混称同一订阅。切换规则不重分类历史文件；旧签名规则返回单层目录，仍按 legacy 分类子目录语义处理。用户指定目录优先。
加载新插件快照时先清除旧规则匹配缓存，再按当前声明重新验签；声明重载失败不得继续匹配旧包。

**授权与审计（`plugin/{consent,audit}.rs`）**：授权存配置键 `plugin.<id>.consent = {permissions, networkHosts, version, grantedAt, source: user|migration}`；原本应启用的插件 `requested − consent` 非空即 `DisabledReason::ConsentRequired`（不写 enabled 键，授权后直接生效）；已持久化的停用原因（`Manual` / `CircuitBreaker` / `Revoked`）不被覆盖，待授权项只经 `consentPending` / `consentPendingHosts` 呈现，客户端徽章与授权按钮按这两个列表（且未加载失败）判定，不看 `disabledReason`（`manager.rs::load_one`）；`set_enabled(true)` 被拒；`daemon.plugin.consent` 只接受与当前 requested 完全相等的集合。首次 `load_all` 一次性迁移（`plugin.consent_migrated`）把已装插件现有能力记为 `migration` 授权。审计表 `plugin_audit`（SQLite + PG，90 天 / 20000 条修剪），`AuditLog` 后台批量落盘（2 s / 100 条，无事件不写盘）；`AuditingBridge` 记 fetch（去 query / userinfo）/ auth / fs 写删 / ffmpeg / ffprobe / ytdlp / task.retry / task.artifact，`PluginManager` 记生命周期，宿主记 `tasks.*` / `settings.update`，桌面脚本经 `daemon.plugin.audit.record`（origin 强制 desktop、action 须 `desktop.` 前缀）。插件嗅探规则聚合在 `plugin/sniff_pack.rs`（`daemon.plugin.sniffRules`，id 改写 `plugin.<identity>.<id>`、tier `plugin`，sequence 只增不减并持久化在 `plugin.sniff_rules.{sequence,hash}`）。

**QuickJS 实现**：engine 以 `rquickjs = { package = "quickjs-jit" }` 引用 Longbridge `quickjs-jit` 分叉（rquickjs API），与 gpui-shell 同一 crates.io 版本，全工作区一份 VM；daemon 不启用其 JIT（`jit-abi` 只在桌面界面进程的 gpui-shell 依赖图里）。

**常驻宿主（`main`，`plugin/{host_manager,quickjs_host}.rs`）**：manifest `main` 的插件由 daemon 内一个 actor 常驻（独占 `AsyncRuntime`+`AsyncContext`，64 MiB、每次调用 2 s 中断预算——`flux.fetch` / `flux.tasks` 等挂起时长补回预算——与 30 s 墙钟；rquickjs 类型仅允许出现在 `quickjs.rs` 与 `quickjs_host.rs`）。JS 门面 `flux.ui.{view,h,Fragment,toast}`（视图 ctx 另有 `ctx.close()` → `PluginViewClosed{reason:"requested"}`（幂等）、`ctx.navigate(target)` → `EngineEvent::PluginViewNavigate{session,target:路由 id}`，daemon 转成 seq 不变、ops 空的 effects 动作帧（会话尚未登记时 seq 取 0 照发）；两者在 `init` 内也可调用，会话须属于调用插件，close 之后 navigate 拒绝。插件在 `init` 里 close 时 open 仍成功返回首帧，daemon `plugin_host_rpc.rs` 登记后发现引擎已无会话（`has_view_session`）即清掉存储；GPUI `PortableSessions` 与 Web `viewStore.ts` 在 open 进行中缓存未知会话的动作 / 关闭，登记会话时执行——动作事件与 open 应答走不同通道，可能先到）、`flux.commands.register`、`flux.rpc.handle`、`flux.events.on`、`flux.timers`、`flux.settings.update`、（`tasks` 权限）`flux.tasks.*` 经 `globalThis.__fluxHost.dispatch(kind,json)` 串行分发，返回 `{ok,v}|{ok:false,e}` 信封。`PluginHost::call` 在返回 future 前同步入队，所以 `view_event` 的先后顺序就是处理顺序。`host_manager.rs` 是 `manager.rs` 的 `#[path]` 子模块（直接访问 `PluginManager` 私有字段）：激活 = 打开视图 / 命令 / invoke / `notify` 命中 `main.events` / `background:true` 启动；回收 = 非 background 宿主「无会话 + 无定时器 + 无进行中调用」5 min、会话 90 s 无 keepalive、`load_all` 尾部 `reconcile_hosts` 对 manifest + `main` 源码指纹对账（禁用 / 卸载 / reload_dev / 变化立即 dispose，会话收到 `PluginViewClosed{pluginUnloaded}`）；节拍任务只在有宿主时存在。同会话渲染最少间隔 100 ms（`ctx.refresh()` 合并、事件结果只留最新一棵，票号丢弃迟到旧树）。超时 / OOM 计入 `timeout_streak` 熔断并释放宿主（JS 状态不可信）。`flux.tasks.create` 每插件每分钟 ≤20（`tasks.create rate limited`），`tasks.*` / `settings.update` 写审计；daemon 侧 `plugin_port.rs` 白名单只放行 `daemon.task.{list,get,create,pause,resume,delete}`。渲染结果 `EngineEvent::PluginViewRendered` → daemon `PluginViewStore`（`plugin_views.rs`，挂在 `DaemonEventHub` 上与 RPC 共享）`normalize_view`+`diff_view` → `DaemonEvent::PluginViewFrame`（协议 v13，ops > 1 MiB 退化为根 `Replace`，失败发 `Error` 帧并落到存储树以便下一帧清除 `__error`）；agent 对三个 v13 插件事件原样转发给全部 UI 连接。

**内容感知目录归档**：`category_route/content.rs::inspect` 仅随 `plugins` 启用，在阻塞线程中读取最终处理产物，并发上限 2、实际读取上限 1 MiB、I/O 操作上限 8192；250ms 解析预算在读/seek 边界协作检查，不是慢文件系统调用的硬超时。来源 `metadata` 不等于内容事实；`detectedType` 使用 `file_format::Kind` 的小写 snake_case 类别（SDK union 为镜像），不暴露字节、路径、URL、请求头或凭据。`createdDate` 从任务创建时间派生为固定 UTC 日期，无效旧时间为 `""`。普通任务完成阶段重新评估归档器，即使 start 已缓存目录，新有效结果可替换旧选择，null/错误保留旧选择。组仅 start/root，不读内容。BT 例外仅限授权默认目录下首次完成且恰有一个实际选中的非 padding 文件：按 `.parts` sidecar 映射定位其最终文件读取内容，`isGroup=false`、实际文件名和 UTC 日期不变；多选及显式目录不归档。BT 的完成选择只消费一次，异步移动可能先短暂显示原位置，后续位置变更事件更新而不改变侧栏。eD2K 不移动。契约镜像为 SDK `packages/plugin-sdk/src/types/flux.d.ts::ArchiveContext` 与官网 `website-v2/src/content/docs/{en,zh}/plugins/{api-reference,manifest,permissions}.md`；开发宿主门槛 0.6.5，不代表已有发布版本。

**页面脚本（`contributes.pageScripts`，权限 `pageScripts`，风险 full）**：manifest 声明在 `plugin/manifest.rs`（`PageScriptDecl`、`validate_page_scripts`、`PAGE_SCRIPT*` 常量、match pattern 校验器；先改 `fixtures/manifest_cases.json`，同步 SDK `manifest.ts`、索引仓 vendored 校验器与官网 `plugins/manifest.md`）；文件内容校验 / 拼接（`concat_page_script`，`"\n;\n"` 连接，sha256 取拼接字节）在安装 / 加载接入点 `manager.rs::package_files()`。`plugin/page_scripts.rs` 只在被查询时计算索引（同 `sniff_pack.rs` 门槛：启用 + Loaded + 无待授权权限 / 主机 + 有 package_dir），`sequence/hash/epoch` 持久化在 `plugin.page_scripts.{sequence,hash,epoch}`，哈希不变不递增；js 文件按 `(mtime,len)` 缓存。daemon RPC：`daemon.plugin.pageScripts`（索引）、`daemon.plugin.pageScriptSource`（单条源码，不在索引 → not found）、`daemon.plugin.pageInvoke`（慢方法，调用插件 `main` 的 rpc 处理器）。`flux.rpc.handle(name, fn, { page: true })` 才对页面暴露，未标记的页面调用报 `rpc not exposed to page: <name>`；处理器签名 `fn(args, ctx)`，页面来源 `ctx = { caller: "page", pageUrl }`，桌面视图经 `daemon.plugin.invoke` 为 `{ caller: "desktop" }`。`risk()` 中 `pageScripts` 与 `desktop` 同为 full，镜像在 GPUI `crates/extensions/src/market.rs::risk_of` 与 Web `extensions/logic.ts::riskOf`，共用夹具 `crates/extensions/tests/fixtures/consent_cases.json`。

**模块**：`auth`（受控认证档案存储、站点绑定、过期判断和请求注入）、`manifest`（校验器 + subscription/provider 声明 + `main` / `contributes` / `interceptors` + `VALID_PERMISSIONS` 全部权限 + `auth.entry`）、`semver`、`runtime`（**无 rquickjs 类型**——可换 deno_core；含 Spec/Outcome 跨界结构 + `HostContext`）、`quickjs`（v1 唯一 impl，rquickjs 限在此文件；memory_limit + interrupt + timeout 三重兜底 + 连续 3 次熔断）、`bridge`（网络出口 SSRF 守卫 + flux.* 面）、`manager`（`RwLock<Arc<Vec>>` 整表原子替换，含 `authenticate` 登录入口 + 动态订阅路由 + `interceptors.rs` 任务拦截器）、`dependencies`（权限→组件依赖：ffmpeg→[ffmpeg]，ytdlp→[ytdlp,ffmpeg]，**提醒式非阻断**）、`install`（.fxplug zip：zip-slip + 压缩炸弹防护 + 单层剥壳）、`market`（去中心化市场：Git 版本化联邦索引 `zerx-lab/fluxdown-plugin-index`、内容寻址 `contentHash=sha256(zip)`、多源 failover、per-index sequence 防回滚；条目 `networkHosts` 须覆盖包内 `network_hosts()`；v1 无作者签名，schema 预留）。

**开发模式例外（`flux.fetch`）**：`HostContext::private_network_allowed`（= `LoadedPlugin.dev`，所有构造点同源赋值）经 quickjs 桥接写入 `BridgeHttpRequest::private_network_allowed`（`#[serde(skip)]`，脚本不可设置）；为 true 时 `bridge.rs` 跳过字面量 IP 校验并改用 `dev_client` / `dev_auth_client`（无 `GuardResolver`、重定向不拦截非公网 IP、**一律直连不走全局代理**，保留超时 / 跳数 / 认证同源跳转）。正式安装的插件恒走守卫 client。

**拦截平面（`native/engine/src/intercept/`，始终编译；插件侧在 `plugin/interceptors.rs`，权限 `intercept`）**：manifest `interceptors` 单对象，插件只实现 `globalThis.intercept(ctx)` 并按 `ctx.stage` 分派；线协议以 `intercept/ctx.rs` 的 serde 结构为准（SDK `flux.d.ts` 与之同形）。`mod.rs` = `TaskInterceptor` trait / `NoopInterceptor`（无插件时零调用、不构建上下文）/ `InterceptStage` + `STAGE_NAMES` / `InterceptAbort`；`patch.rs` = `RequestPatch` 原子应用（同主机、协议类别不变、`BLOCKED_REQUEST_HEADERS` 不可设、FTP 拒请求头类字段、`fileName` 仅首跑生效）；`drive.rs` = 各阶段链式执行器（`onFailure=continue` 经 `tolerate` 记活动后跳过，`fail` 与 `probed.fail` / `finalize.fail` 中止）。接入点：`download_manager::{run_http_family_task→prepare_request, spawn_meta_probe, on_task_done(failed)}`、`downloader::{run_download_inner(probed), finalize_with_interceptors}`、`hls_downloader`（选画质 / 点播 `filter_vod_track` / 直播 `run_live_track`）、`dash_downloader`（Period / 画质 / 分片）、`ftp_downloader`（probed / 连接上限）。不变式：①改写必须每次运行重放——resolver 旧 `extraHeaders` 与新 `request` 都收进 `QueuedTask.resolver_patch`，续传同理，重试路径都经 `do_resume_task`；②`RequestSpec.pins{user_agent,referrer}` 锁定后，`spec_with_*` 改写函数与 `escape_bot_challenge` 一律不动 UA / Referer；③`persist_adapted_spec` 只把**未锁定**的 UA / Referer 写回 DB 基础上下文，插件叠加的请求头、method、body、`origin_headers` 绝不落库；④`segments` 覆盖用户线程数，`maxConnections` 经 `DownloadSpec.connection_cap` / `cap_connections` 作硬上限；⑤HLS 过滤指纹存任务级 config 键 `hls_filter_{id}` / `hls_audio_filter_{id}`（`db.rs` 清理任务 config 时同删），指纹变化令续传作废；⑥插件活动统一写 `task_activity` kind `plugin`，只记字段名 / 文件名，禁写请求头值、Cookie、请求体；⑦BT / eD2K 不接入拦截。
**一次性鉴权（拦截平面第二轮）**：阶段共 9 个（新增 `refresh`，位于 `probed` 之后）。`intercept/refresh.rs` = `Refresher`（`for_params` 未声明 `refresh` 时为 `None`，零开销）+ `MAX_UNCONFIRMED_REFRESHES = 5`（连续换发都未换来成功响应即停；各请求点成功时调 `DownloadSpec::confirm`，被拒身份此前成功过则计数归零，故每请求一个令牌可反复刷新）；`DownloadSpec` 持有运行内可替换的请求身份（`current() -> Arc<RequestSpec>`、`refresh_after_rejection`：仅 401/403/410、单飞合并、HTTP 同代际被拒不重复询问，HLS / DASH 按状态码 + 被拒地址（去片段）分别去重、只留最近 128 条、换发成功后清空、`route_url`），刷新结果不落库；`DownloadError::PluginAbort` 为插件中止的类型化错误，段级 / 请求级重试遇到即上抛；`RequestPatch.ephemeral/totalBytes/rangeSupported` 让运行跳过元数据探测；`RequestPatch.maxRangeBytes`（仅 HTTP、≥ 64 KiB、`refresh` 不可改）落在 `RequestSpec.max_range_bytes`（与 `origin_headers` 同为不落库、每次运行重放），经 `RequestSpec::range_window_cap()`（仅 GET-like）读取：分段 `do_segment` 的 Range 终点取 `min(段尾, 起点+cap-1)` 并禁用 hint `plain_first` / 开放式 Range，`do_segment_with_retry` 在段内逐窗口衔接（成功窗口不耗重试预算）；单流 `download_single` 全新下载也发 ≤ cap 的有界 Range（`single_range_window`），回退单流（版本变化 / 错位）与 416 / 文件被替换后的重下同样带窗口；总大小未知或服务器不支持 Range 时无法分窗，退回既有行为；`SegmentsResult.rewrite` 逐片改写地址（`drive::run_segments` 返回 `SegmentDecision{dropped,rewrites}`）；`failed` 阶段的插件重试有独立额度（5 次），不受 `max_auto_retries` 开关影响；锁定 UA/Referer 后探测自适应不再重发相同请求。插件侧 `refresh` 超时 `min(timeoutMs, 5s)`。

**市场下载诊断与代理（2026-10-01 修复）**：`MarketClient` 复用 `downloader::build_client_builder`，索引与插件包继承应用的 None/System/Manual、代理认证与 `no_proxy` 规则；daemon 每次取最新下载配置，manager 使用当前已应用代理。每个源/镜像失败记录插件 ID、版本、域名/路径和完整根因链，URL 去除 userinfo/query/fragment。哈希不符或超限仍尝试后续镜像，最终保留内容验证错误而非统统折叠为网络失败；包下载的逐跳 HTTPS / 公网字面量 IP 守卫保持启用。

**市场包声明核对**：`install_entry` 经 `PluginManager::install_from_zip_checked` 在替换旧版本前执行 `verify_package_claim`：包内 manifest 的 identity / version 必须与条目完全相等、permissions 必须是条目 `permissions` 的子集（授权界面展示的是条目权限，fork 索引不可信），否则 `PluginError::ManifestInvalid` → `PluginPackageInvalid`，旧版本不动。

**官方索引发布（`fluxdown-plugin-index`，思源集市式）**：作者在自己的 GitHub 仓库维护插件，`registry.json` 一次登记 `id ↔ owner/repo`（PR 由 `registry-check` 机器人演练准入并评论权限 / 风险 / 网络主机 / 处理的下载地址 / 页面脚本站点 / 规则版本，人工合并）；`stage.yml` 每小时把登记仓库 Latest Release 的唯一 `.fxplug` 收录为新分片（sha256 对照 GitHub digest、解包按客户端规则校验、identity 等于登记 id、版本严格递增、权限抄自 manifest、镜像 = Release 附件地址），更新全自动，失败开 `stage-fail` issue。分片/包 append-only、历史 sequence 只向高水位以上修复。**准入规则单一来源 = SDK**：索引仓只做安全解包，规则全部来自 `vendor/fluxdown-plugin-manifest.mjs`（npm `fluxdown-plugin-sdk` 的 `dist/manifest.mjs` 原样，首行标记版本）的 `validatePackage` / `reviewOf`。SDK 发版（`plugin-sdk-release.yml`，有 `PLUGIN_INDEX_TOKEN` 时立即 dispatch）或每日定时触发索引仓 `sync-validator.yml`：校验 npm integrity 与版本标记 → 离线测试 → 复核现有各插件最新上架版本（被拒开 issue，不阻断）→ 推 main；`validate.yml` 在线校验 vendor 与 npm 发布物逐字节一致，禁止手改。改 manifest schema 或安装限制 = 改引擎 + SDK 并发版 SDK。

**市场撤回强制执行**：daemon 处理 `daemon.plugin.market.list` 拉到索引后，把 `yanked` 为 `vulnerable` / `malicious` 的 `(plugin_id, version)` 交给 `PluginManager::apply_market_revocations`：命中的已装（非 dev）插件写 `enabled=false` + `disabled_reason=Revoked` + `plugin.<id>.revoked_version`，重载、广播 `PluginsChanged` 后发 `PluginAutoDisabled { reason: "Revoked" }`（客户端用 `pluginDisabledRevoked` 徽标 / `pluginRevokedToast`）；不再命中时只清 `revoked_version`、保持禁用。被撤回版本 `set_enabled(true)` 报错，安装不同版本时 `finish_install` 自动启用并清标记。agent `plugin_revocation.rs` 启动 120s 后每 24h 触发一次（有非 dev 插件才拉索引；daemon 无插件能力即退出；embedded 不启动）。**没有插件自动更新**：更新只有用户点市场「更新」或手动装包。

...private=true, ..)` 在安装锁内落盘后、写来源前重查 `is_private_source`，命中即回滚并返回 `PluginError::PrivateSource`（原子兜底）；`apply_market_revocations` 只处理非私有来源；私有撤回走 `daemon.plugin.revokePrivate {revoked:[{pluginId,version}], scope?:[pluginId]}`（agent 专用；`scope` = 云端 `GET /private-plugins` 的授权范围，缺省 = 旧云端）→ `apply_private_revocations(revoked, scope)`：命中禁用语义同公开撤回（`Revoked` + `revoked_version` + `PluginAutoDisabled`）；**解封**仅当 `scope = Some` 且插件 source=private、非 dev、`identity ∈ scope`、记录的 `(identity, revoked_version) ∉ revoked`（scope 内 revoked 是权威全集，软撤销授权后云端仍下发）：先把原因 `Revoked` 降为 `Manual`、再清 `revoked_version`（中途失败下一轮续做），**保持禁用**（撤回覆盖了先前启停原因，无法区分撤回前是否手动禁用，保守不重新打开；用户可手动启用），写审计 `unrevoked` 并 `publish_state`，不发 `PluginAutoDisabled`；`scope = None`（旧云端缺字段 / `null`）、scope 外插件（换号登录）一律只增不清。升级到未撤回版本自动解封（`apply_install_enable_rule`）不变。agent 触发点：`agent.privatePlugin.list`（后台 spawn）、`plugin_revocation.rs` 周期循环与会话登录 / 恢复（`PrivatePluginService::sync_revocations`，已登录且本机有 `source=private` 插件才联网；撤回清单非空或 `scope` 非空才调 daemon，daemon 只在实际变化时写盘）。daemon `POST /blobs/plugins` 上限 10 MiB（`/blobs/torrents` 仍 4 MiB）。

**插件状态广播（单一出口）**：`PluginManager::publish_state` 在专用锁内取 `list()` 并发 `EngineEvent::PluginsChanged`（daemon 映射为 `DaemonEvent::PluginsChanged`），锁保证事件顺序 = 状态顺序、旧快照不会盖过新快照。凡改变 `PluginDto` 可见字段或插件相关查询的操作都在结束时调用：启停、授权、设置（UI 与插件 `flux.settings.update`）、安装 / 升级（含失败回滚，包修订号递增之后）、dev 安装 / 重载（含失败）、卸载、撤回、熔断（先于 `PluginAutoDisabled`）、站点默认写入 / 删除。daemon RPC handler 不再自己发布（仅 `initialize_dynamic_projection` 保留首发）；客户端收到即整体替换插件列表并重拉站点默认。新增插件状态写入点必须调用 `publish_state`。`finish_install` 在加载新代码前按新包版本写好启停状态（失败连同目录一起恢复安装前的 enabled / disabled_reason / revoked_version），不存在「新代码 + 旧熔断 / 撤回状态」的中间态；熔断计数在同版本、同包修订、持续启用时跨 `load_all` 沿用。页面脚本 / 嗅探规则缓存按包修订号失效，卸载即清。

**off-actor 惰性 resolve 接线**：`create_task` 经 `plugin_bind_resolver` 绑定 → 落 `tasks.resolver_plugin_id`（仅存 ID）+ 跳过 meta_prober。绑定规则：显式 `NewTaskSpec.resolver_plugin_id`（任务组成员来自 `CreateGroupRequest.resolverPluginId` = 预解析 `ResolvePreviewResponse.pluginId`）一律落库，不可用时成员以「解析插件不可用」status 4 建出、插件恢复后手动继续即可；无显式 ID 的组成员按预解析同规则 `match_multi_resolver`；其余（含 RSS 二段条目）走 `route_resolver`。`do_start/resume_task` 体首守卫：resolver 非空且未解析 → 占位运行登记 + off-actor spawn → return；**二段解析任务（`resolver_item` 非空）绑定为空时按建任务规则重绑，仍无插件即 fail-closed，绝不下载原始分享页**，`daemon.plugin.ignoreRetry` 对其拒绝（客户端对任务组成员不提供该菜单）。worker 经 `resolve_rx` 回流，actor `select!` 分支 `on_resolve_ready`（复查生命周期 → 用解析后 url 重算五路协议分派）。`resolve_rx` 与 `plugin_retry_rx` 由 `event_loop.rs` 内部接收，宿主只驱动 `Engine::next` / `handle`。

**多插件 resolver 冲突**（`plugin/routing.rs`）：多个已启用插件的 resolver 同时匹配时，建任务绑首个候选（identity 升序）并置 `tasks.resolver_choice_pending=1`（二段解析任务不置）；worker 在首次 resolve 前 `choose_task_resolver` 定案并 `set_task_resolver` 改绑清 0；**当前无任何候选时不写回**，待选保持、本次 fail-closed，插件重新启用后下次起跑再定案。从未起跑（无落盘进度、`resolver_item` 为空）的任务若绑定插件被禁用 / 待授权 / 熔断 / 不再匹配而其它插件命中（`bound_resolver_superseded`），起跑前同样走本定案改绑；有进度的任务维持绑定并 fail-closed（中途换 resolver 可能写坏文件）；空绑定从不自动改绑（与「忽略插件重试」结果无法区分）。优先级：用户确认过且覆盖当前全部候选的站点默认插件 > 无人值守（`tasks.unattended`）回退（站点记录插件 > 已绑回退 > 首个候选，并写未确认 `automatic` 记录）> `HostSelection::select_resolver_plugin` 询问（`SelectionKind::Plugin`，60s 超时取回退，可勾「记住」写确认记录；关闭 = 以 `UserCancelled` 取消任务、保持待选）。同站点选择框经每站点锁串行，记住后排队任务直接沿用。站点键 = 主机名小写去 `www.`；候选出现记录外的新插件即重新询问。卸载插件：先后两次清绑定（purge 重载前后，闭合窗口内新建的绑定），待选任务不清绑定（起跑时在剩余候选里重选），站点记录移出该插件、选中它或剩余 <2 的记录删除。RPC `daemon.plugin.siteDefaults` / `daemon.plugin.setSiteDefault`（确认 / 改选记录里的候选或删除；带 `candidates` 时合并候选、无记录也可写）。

**resolver URL 模式冲突提示**（`native/engine-protocol/src/plugin_conflicts.rs`，只读提示，不改路由）：`plugin_list_to_dtos` 是 `daemon.plugin.list` 与 `PluginsChanged` 共用的唯一投影，给 `PluginDto.resolverUrlConflicts` 标注跨插件重叠与同插件重复（归一化后相等）的原始模式；只比较已启用或「已加载且待授权」的插件，手动停用 / 熔断 / 撤回 / 加载失败不参与。重叠按**作者意图**判定而非整串 glob：`scheme://host/rest` 拆三段，`*` 不跨段（`*://*123pan.com/s/*` 与 `*://www.bilibili.com/*` 不算重叠，尽管运行时整串匹配能被 query 里夹带的地址同时命中）；各段两侧都有 `*` 时首段前缀互为前缀且末段后缀互为后缀即相交；非层级（`magnet:*`、`*`）或主机星号后无分隔符（`https://x.test*`）回退整串判定，`magnet:` 类与 `scheme://` 类恒不相交。每对插件每个站点给一条示例（`site` = 任一侧字面主机按 `routing::site_key` 归一；两侧主机都通配 / 非层级为空），只挂在列表靠前的一方。客户端分类：同插件重复（仅开发模式）/ 一方待授权（不进卡片，只在安装启用后的提示里预告）/ 现役有站点（按站点分组，卡内经 `daemon.plugin.setSiteDefault` + `candidates` 直接选默认插件，已确认且覆盖全部冲突插件的站点移出卡片）/ 现役无站点（只说明会询问、可停用）。GPUI `pages/resolver_conflicts.rs` 与 Web `extensions/logic.ts` 同一模型；Android / iOS `ExtensionsPage` 仍为旧三类提示。`setSiteDefault.candidates` 与已有记录候选合并，尚无记录也能写入（引擎 `set_site_default(site, identity, candidates)`）。

**config 命名空间**：`plugin.<identity>.enabled`/`.disabled_reason`（`CircuitBreaker` / `Revoked`）/`.revoked_version`/`.setting.<key>`/`.kv.<key>`；`plugin.dev.<identity>`（devMode 路径）；`plugin.site_default.<site>`（多插件冲突的站点记录 JSON `{identity, candidates, automatic}`）；`market.<index_id>.sequence`。identity 格式 `^[a-z0-9_-]+@[a-z0-9_-]+$`。
