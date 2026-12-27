//! 共享 BT 会话的创建、释放与任务级 BT 设置。

#[cfg(feature = "bt")]
use super::BT_SESSION_PAUSED_IDLE_GRACE;
use super::DownloadManager;
#[cfg(feature = "bt")]
use super::bt_rebuild;
#[cfg(feature = "bt")]
use super::bt_rebuild::BtSessionReleased;
#[cfg(feature = "bt")]
use super::bt_storage_ops;
use super::create::NewTaskSpec;
use super::is_bt_url;
#[cfg(feature = "bt")]
use super::is_magnet;
use crate::bt_config::BtConfig;
#[cfg(feature = "bt")]
use crate::bt_downloader;
#[cfg(feature = "bt")]
use crate::bt_downloader::SharedBtSession;
#[cfg(feature = "bt")]
use crate::bt_downloader::TorrentSource;
use crate::error::DbError;
use crate::logger::log_info;
#[cfg(feature = "bt")]
use crate::model::TaskInfo;
#[cfg(feature = "bt")]
use crate::naming;
#[cfg(feature = "bt")]
use crate::path_guard::is_safe_file_name;
#[cfg(feature = "bt")]
use crate::protocol_proxy::DownloadProtocol;
#[cfg(feature = "bt")]
use crate::proxy_config::ProxyMode;
use std::collections::HashSet;
#[cfg(feature = "bt")]
use std::path::PathBuf;
#[cfg(feature = "bt")]
use std::sync::Arc;
#[cfg(feature = "bt")]
use tokio::sync::mpsc;

/// 首次建会话时，等上一个进程放开监听端口的上限。
#[cfg(feature = "bt")]
const PORT_HANDOVER_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// [`decide_bt_session_release`] 的输入：当前各 BT 会话保活来源是否存在。
#[cfg(feature = "bt")]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct BtSessionHolds {
    /// 有 BT 任务正在下载。
    pub(super) active_download: bool,
    /// 有做种者（含排队中的）。
    pub(super) seeders: bool,
    /// pending 队列里有 BT URL 任务。
    pub(super) queued: bool,
    /// 仍有 detached `add_torrent` 在途。
    pub(super) inflight_add: bool,
    /// 存在暂停中（或初检中已请求暂停）的未完成 torrent，持有恢复态。
    pub(super) paused_incomplete: bool,
}

/// 硬保活来源：只要存在就不能释放会话，也不计入暂停宽限。
#[cfg(feature = "bt")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BtSessionKeep {
    ActiveDownload,
    Seeders,
    QueuedTask,
    InflightAdd,
}

/// [`decide_bt_session_release`] 的判定结果。
#[cfg(feature = "bt")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BtSessionVerdict {
    /// 有硬保活来源，会话必须保留。
    Keep(BtSessionKeep),
    /// 仅因暂停任务保活，仍在宽限内。`just_armed` 表示本次判定刚起算宽限。
    KeepPausedGrace {
        just_armed: bool,
        remaining: std::time::Duration,
    },
    /// 可以释放。`after_paused_grace` 为 `true` 表示是暂停宽限到期后的释放；
    /// `false` 表示根本没有任何保活来源。
    Release { after_paused_grace: bool },
}

/// BT 会话释放判定（纯函数，时间注入便于测试）。
///
/// `paused_idle_since` 是「会话仅因暂停中的未完成任务而保活」的空闲起点：
/// - 存在任何硬保活来源（下载/做种/排队/在途 add）→ 清除起点并保留会话，因此
///   期间的任何 BT 活动都会让下一次空闲重新起算完整宽限；
/// - 只剩暂停任务 → 首次观察时起算，`now - 起点 >= grace` 才释放；
/// - 什么都不剩 → 立即释放（沿用原语义）。
#[cfg(feature = "bt")]
pub(super) fn decide_bt_session_release(
    holds: BtSessionHolds,
    paused_idle_since: &mut Option<std::time::Instant>,
    now: std::time::Instant,
    grace: std::time::Duration,
) -> BtSessionVerdict {
    if let Some(reason) = holds.busy_reason() {
        *paused_idle_since = None;
        return BtSessionVerdict::Keep(reason);
    }
    if !holds.paused_incomplete {
        *paused_idle_since = None;
        return BtSessionVerdict::Release {
            after_paused_grace: false,
        };
    }
    let just_armed = paused_idle_since.is_none();
    let since = *paused_idle_since.get_or_insert(now);
    let idle = now.saturating_duration_since(since);
    if idle >= grace {
        *paused_idle_since = None;
        BtSessionVerdict::Release {
            after_paused_grace: true,
        }
    } else {
        BtSessionVerdict::KeepPausedGrace {
            just_armed,
            remaining: grace - idle,
        }
    }
}

/// BT 被用户在设置中禁用时，所有拒绝路径（建任务 / 恢复 / 会话初始化）共用的原因文案。
#[cfg(feature = "bt")]
pub const BT_DISABLED_MESSAGE: &str = "BitTorrent is disabled in settings";

/// 编译期没有 BT 后端（无 `bt` feature）时 magnet / 种子任务的拒绝原因：
/// 与其它不支持的协议共用通用文案，不暴露具体协议品牌。
#[cfg(not(feature = "bt"))]
pub const BT_DISABLED_MESSAGE: &str = super::UNSUPPORTED_PROTOCOL_MESSAGE;

/// 归一化 BT 自定义落盘名（`tasks.bt_custom_name`）：
/// - 必须先通过 [`is_safe_file_name`]，排除绝对路径 / `..` / `.` / 盘符前缀；
/// - 再经 [`naming::sanitize_filename`] 清洗为跨平台合法的单路径组件；
/// - 最后与已清洗的 magnet `dn` 回显（`dn_echo`）比较：相等说明只是外部入口把未清洗
///   `dn` 原样传了进来，并非用户显式改名，返回空串交由种子元数据定名（#1349）。
#[cfg(any(feature = "bt", test))]
pub(super) fn resolve_bt_custom_name(raw_name: &str, dn_echo: &str) -> String {
    let trimmed = raw_name.trim();
    if !is_safe_file_name(trimmed) {
        return String::new();
    }
    let sanitized = naming::sanitize_filename(trimmed);
    if !dn_echo.is_empty() && sanitized == dn_echo {
        String::new()
    } else {
        sanitized
    }
}

#[cfg(feature = "bt")]
impl BtSessionHolds {
    /// 第一个命中的硬保活来源（不含暂停任务）。
    fn busy_reason(self) -> Option<BtSessionKeep> {
        if self.active_download {
            Some(BtSessionKeep::ActiveDownload)
        } else if self.seeders {
            Some(BtSessionKeep::Seeders)
        } else if self.queued {
            Some(BtSessionKeep::QueuedTask)
        } else if self.inflight_add {
            Some(BtSessionKeep::InflightAdd)
        } else {
            None
        }
    }
}

#[cfg(not(feature = "bt"))]
impl DownloadManager {
    /// 不带 BT 时没有数据搬移。
    pub(super) fn bt_move_running(&self, task_id: &str) -> bool {
        self.edit_jobs.is_running(task_id)
    }
}

impl DownloadManager {
    #[cfg(feature = "bt")]
    pub(crate) fn take_bt_released_rx(
        &mut self,
    ) -> Option<mpsc::UnboundedReceiver<BtSessionReleased>> {
        self.bt_released_rx.take()
    }

    /// 防吸血宿主（引擎级，随 manager 存亡；会话级状态在 BT 会话建立时挂接）。
    #[cfg(feature = "bt")]
    pub fn bt_guard(&self) -> &Arc<crate::bt_guard::BtGuardHost> {
        &self.bt_guard
    }

    /// 热更新防吸血配置：不重建 BT 会话（受限队列速率、规则模式、云名单 / 订阅开关即时生效）。
    #[cfg(feature = "bt")]
    pub fn set_bt_guard_config(&self, config: crate::bt_guard::BtGuardConfig) {
        self.bt_guard.set_config(config);
    }

    // -----------------------------------------------------------------------
    // Concurrency helpers
    // -----------------------------------------------------------------------

    /// Lazily initialise the shared BT session.  Returns an error if the
    /// session cannot be created (e.g. port in use).
    ///
    /// After calling this, `self.bt_session` is guaranteed to be `Some`.
    /// Callers should access `self.bt_session.as_ref()` afterwards to avoid
    /// borrow-checker issues with `&mut self`.
    ///
    /// The session is created on a blocking thread via `spawn_blocking`
    /// because `SharedBtSession::new` internally calls `Runtime::block_on`,
    /// which cannot be invoked from within an existing tokio runtime.
    pub(super) async fn ensure_bt_session(&mut self) -> Result<(), crate::error::DownloadError> {
        if !self.bt_config.enabled {
            return Err(crate::error::DownloadError::Other(
                BT_DISABLED_MESSAGE.to_string(),
            ));
        }
        #[cfg(feature = "bt")]
        {
            // 任何经此入口的 BT 活动（新下载 / 恢复 / 重新挂载做种）都结束「仅暂停
            // 任务保活」的空闲期，下一次空闲重新起算完整宽限。
            self.bt_paused_idle_since = None;
            if self.bt_rebuild.is_some() {
                return Err(crate::error::DownloadError::Other(
                    bt_rebuild::REBUILDING_MESSAGE.to_owned(),
                ));
            }
            if self.bt_session.is_none() {
                let speed_limit = self.effective_download_limit_bps();
                let upload_limit = self.effective_upload_limit_bps();
                let save_dir = self.default_save_dir.clone();
                let data_dir = self.app_data_dir.clone();
                let mut config = self.bt_config.clone();
                let protocol_proxy = self.protocol_proxies.route(DownloadProtocol::Bt)?;
                let global_proxy = self.proxy_config.clone();
                let policy = self.bt_guard.policy();
                let first_session = !std::mem::replace(&mut self.bt_session_opened, true);
                let session = tokio::task::spawn_blocking(move || {
                    if first_session {
                        SharedBtSession::wait_for_listener_port(&config, PORT_HANDOVER_WAIT);
                    }
                    // 代理地址在建会话时定死：手动来源取「代理」页的服务器（与当前代理模式
                    // 无关），系统来源在这里检测系统代理（macOS / Linux 会拉起子进程，所以
                    // 放在阻塞线程上）。没有可用服务器时直连，设置页有对应提示。
                    let protocol_fixed = protocol_proxy.is_some();
                    let proxy_url = if let Some(proxy) = protocol_proxy {
                        config.proxy_peers = true;
                        config.proxy_enabled = proxy.mode != ProxyMode::None;
                        proxy.manual_server_url_for_bt()
                    } else {
                        config.session_proxy_url(&global_proxy, || {
                            match crate::proxy_config::detect_system_proxy() {
                                Ok(found) => found,
                                Err(error) => {
                                    log_info!("[bt] 系统代理检测失败，BT 保持直连: {error:#}");
                                    None
                                }
                            }
                        })
                    };
                    if config.proxy_enabled && proxy_url.is_none() {
                        log_info!(
                            "[bt] 已开启 BT 代理（来源 {:?}），但没有可用的代理服务器，BT 保持直连",
                            config.proxy_source
                        );
                    }
                    let mut route = config.session_route(proxy_url.as_deref());
                    if protocol_fixed && proxy_url.is_some() {
                        // The endpoint came from the protocol override, not the BitTorrent page's source.
                        route.0 = crate::protocol_proxy::PROXY_ROUTE;
                    }
                    log_info!(
                        "[bt] 会话出口 route={} endpoint={}（对端与 DHT {}）",
                        route.0,
                        route.1,
                        if proxy_url.is_some() && config.proxy_peers {
                            "走代理"
                        } else {
                            "直连"
                        }
                    );
                    SharedBtSession::new(
                        &save_dir,
                        &data_dir,
                        speed_limit,
                        upload_limit,
                        &config,
                        proxy_url.as_deref(),
                        Some(policy),
                    )
                    .map(|session| (session, route))
                })
                .await
                .map_err(|e| {
                    crate::error::DownloadError::Other(format!(
                        "BT session init thread panicked: {e}"
                    ))
                })??;
                let (session, route) = session;
                self.bt_session_route = route;
                let session = Arc::new(session);
                // 新会话的 SeedingManager 以当前配置的活动做种上限起步。
                session
                    .seeding_manager()
                    .set_cap(self.bt_config.seed_max_active);
                self.bt_guard
                    .attach(&session.session(), session.closing_token());
                self.bt_session = Some(session);
            }
            Ok(())
        }
        // 无 BT 后端：`bt_config.enabled` 恒为 false（见 `BtConfig::effective`），上面已返回。
        #[cfg(not(feature = "bt"))]
        {
            Ok(())
        }
    }

    /// Update BT configuration. Runtime-read settings (seeding limits, the
    /// active-seeder cap, the extra-tracker list for new torrents, the connection
    /// limits) take effect immediately; listener-level settings (ports, DHT, UPnP,
    /// uTP, MSE) take effect when the session is rebuilt by `invalidate_bt_session`.
    pub fn set_bt_config(&mut self, config: BtConfig) {
        // 活动做种数上限热生效：直接写入 SeedingManager，队列在下一次
        // 做种求值 tick 的 reconcile 中被重新平衡。追加 tracker 同样热生效于
        // 此后加入的种子（对齐 qBittorrent「自动添加到新下载」），不重建会话。
        #[cfg(feature = "bt")]
        if let Some(bt) = &self.bt_session {
            bt.seeding_manager().set_cap(config.seed_max_active);
            bt.set_extra_trackers(&config);
            // 连接数上限热生效；逐句柄改上限要进 BT runtime 等锁，不阻塞 actor。
            if config.max_connections != self.bt_config.max_connections
                || config.max_connections_per_torrent != self.bt_config.max_connections_per_torrent
            {
                let session = Arc::clone(bt);
                let (total, per_torrent) =
                    (config.max_connections, config.max_connections_per_torrent);
                bt.runtime_handle().spawn(async move {
                    session.set_connection_limits(total, per_torrent).await;
                });
            }
        }
        self.bt_config = config.effective();
    }

    /// 修改 BT 任务的任务级限速（B/s；`None` = 该方向不变，`0` 或负值 = 不限）。落库后
    /// 若 BT 会话在，立即作用于已入册的句柄（下载 / 做种中当即按新速率收发）；否则下次
    /// 启动时烘焙。上传限速与做种限制里的「上传限速」是同一个值。
    ///
    /// 返回 `Ok(false)` 表示任务不存在或不是 BT 任务。
    pub async fn set_task_bt_limits(
        &self,
        task_id: &str,
        download_limit_bps: Option<i64>,
        upload_limit_bps: Option<i64>,
    ) -> Result<bool, DbError> {
        let Some(task) = self.db.load_task_by_id(task_id).await? else {
            return Ok(false);
        };
        if !is_bt_url(&task.url) {
            return Ok(false);
        }
        self.db
            .set_task_bt_limits(task_id, download_limit_bps, upload_limit_bps)
            .await?;
        if download_limit_bps.is_some_and(|bps| bps.max(0) != task.bt_download_limit_bps.max(0)) {
            self.db
                .speed_history_live()
                .policy_changed(|id| id == task_id);
        }
        #[cfg(feature = "bt")]
        if let Some(task) = self.db.load_task_by_id(task_id).await? {
            self.apply_task_bt_limits(&task).await;
        }
        Ok(true)
    }

    /// 把任务落库的限速登记到 BT 会话并热改已入册的句柄（会话不在时无事可做：下次启动
    /// 按 [`Self::bt_task_options`] 烘焙）。
    #[cfg(feature = "bt")]
    pub(super) async fn apply_task_bt_limits(&self, task: &TaskInfo) {
        if let Some(bt) = &self.bt_session {
            let options = self.bt_task_options(task);
            bt.set_task_limits(
                &task.task_id,
                options.download_limit_bps,
                options.upload_limit_bps,
            )
            .await;
        }
    }

    /// 修改 BT 任务的选片方式（`None` = 该项不变），对齐 qBittorrent 右键「按顺序下载」
    /// 「先下载首尾文件块」；两项都关 = 最稀有优先。落库后若 BT 会话在，登记到会话并
    /// 热改已入册的句柄（下载中从下一个请求的块起生效）；否则下次启动时烘焙。
    ///
    /// 返回 `Ok(false)` 表示任务不存在或不是 BT 任务。
    pub async fn set_task_piece_picking(
        &self,
        task_id: &str,
        sequential: Option<bool>,
        first_last_pieces_first: Option<bool>,
    ) -> Result<bool, crate::error::DbError> {
        let Some(task) = self.db.load_task_by_id(task_id).await? else {
            return Ok(false);
        };
        if !is_bt_url(&task.url) {
            return Ok(false);
        }
        self.db
            .set_task_piece_picking(task_id, sequential, first_last_pieces_first)
            .await?;
        #[cfg(feature = "bt")]
        if let Some(bt) = &self.bt_session {
            let picking = librqbit::PiecePicking {
                sequential: sequential.unwrap_or(task.bt_sequential),
                first_last_pieces_first: first_last_pieces_first
                    .unwrap_or(task.bt_first_last_pieces_first),
            };
            bt.set_task_piece_picking(task_id, picking).await;
        }
        Ok(true)
    }

    /// 无 BT 后端：没有会话可释放；仅把排队中的 BT 项落回暂停（沿用禁用路径）。
    #[cfg(not(feature = "bt"))]
    pub async fn invalidate_bt_session(&mut self) {
        self.park_pending_bt_tasks().await;
    }

    /// 任务落库的 BT 选项 → 会话登记值（选片方式、任务级限速）。启动 / 恢复 / 续种前都经
    /// [`SharedBtSession::register_task_options`] 登记它。
    #[cfg(feature = "bt")]
    pub(super) fn bt_task_options(&self, task: &TaskInfo) -> bt_downloader::BtTaskOptions {
        bt_downloader::BtTaskOptions {
            piece_picking: bt_downloader::task_piece_picking(task),
            download_limit_bps: u64::try_from(task.bt_download_limit_bps).unwrap_or(0),
            upload_limit_bps: self.effective_task_upload_bps(task),
            super_seeding: task.bt_super_seeding,
        }
    }

    /// 启动 / 恢复 BT 下载前向会话登记任务落库的选项：选片方式、任务级限速与逐文件优先级表
    /// （选择本身随 `only_files` 走，这里只登记高于「普通」的级别）。返回登记的选项。
    #[cfg(feature = "bt")]
    pub(super) async fn register_bt_download(
        &self,
        bt: &SharedBtSession,
        task: &TaskInfo,
    ) -> bt_downloader::BtTaskOptions {
        let options = self.bt_task_options(task);
        bt.register_task_options(&task.task_id, options).await;
        match self.db.get_task_bt_file_state(&task.task_id).await {
            Ok(Some((levels, renames))) => {
                bt.register_file_levels(
                    &task.task_id,
                    crate::bt_task_files::parse_priority_table(&levels),
                )
                .await;
                bt.register_file_renames(
                    &task.task_id,
                    bt_storage_ops::session_renames(&crate::bt_task_files::parse_rename_table(
                        &renames,
                    )),
                )
                .await;
            }
            Ok(None) => {}
            // 读不到只是少了排序偏好，不拦下载。
            Err(e) => log_info!(
                "[manager] file priorities of {} unavailable: {}",
                task.task_id,
                e
            ),
        }
        self.register_bt_web_seeds(bt, &task.task_id).await;
        options
    }

    /// BT 被禁用时把仍停在「排队/下载中/准备中」的任务落回暂停(2)并广播，
    /// 避免 UI 留下永远等不到的假象；已暂停、失败、完成的任务保持原状。
    pub(super) async fn park_bt_disabled_task(&mut self, task_id: &str) {
        let task = match self.db.load_task_by_id(task_id).await {
            Ok(Some(task)) => task,
            Ok(None) => return,
            Err(error) => {
                crate::logger::report_error(
                    "download-manager",
                    "load task before parking BT-disabled task",
                    &error,
                );
                return;
            }
        };
        if !matches!(task.status, 0 | 1 | 5) {
            return;
        }
        if let Err(error) = self.db.update_task_status(task_id, 2, "").await {
            crate::logger::report_error("download-manager", "persist task state", &error);
            return;
        }
        self.emit_progress_from_db(task_id, 2, 0, "", 0).await;
    }

    /// BT 被禁用时，把 `pending_queue` 里的 BT 项整体摘出并落回暂停。
    /// BT 启用或队列无 BT 项时为空操作；返回被摘出的任务数。
    pub(super) async fn park_pending_bt_tasks(&mut self) -> usize {
        // 先只读判定（O(1) 计数）：队列里没有 BT 项时绝不重建队列（drain 热路径，
        // 且无 BT 后端的构建里 `enabled` 恒为 false，每次 drain 都会走到这里）。
        if self.bt_config.enabled || !self.queue.pending.has_bt() {
            return 0;
        }
        let bt_items = self.queue.pending.drain_bt();
        for queued in &bt_items {
            log_info!(
                "[manager] queued BT task {} parked as paused: {}",
                queued.task_id,
                BT_DISABLED_MESSAGE
            );
            self.park_bt_disabled_task(&queued.task_id).await;
        }
        if !bt_items.is_empty() {
            self.broadcast_queue_positions();
        }
        bt_items.len()
    }

    /// Release the BT session if no BT tasks are currently active or queued.
    ///
    /// Called after a task completes, is paused, cancelled, or deleted.
    /// Shuts down the multi-threaded librqbit runtime (DHT, UPnP, tracker
    /// connections) to eliminate idle CPU overhead.  The session is re-created
    /// transparently on the next BT download via `ensure_bt_session`.
    ///
    /// 仅因「暂停中的未完成任务」保活时不立即释放：拆会话连带丢句柄缓存与
    /// swarm/tracker/DHT 状态，恢复就要付「重建会话 + add_torrent + fastresume
    /// 采样校验 + peer 冷启动」的全额成本；保留会话则恢复只是 unpause。但永久
    /// 保活会让 DHT 等定时器常驻、唤醒 NAS 上休眠的硬盘，所以只给
    /// [`BT_SESSION_PAUSED_IDLE_GRACE`] 宽限，到期由
    /// [`Self::recheck_bt_session_paused_grace`]（挂在做种求值 tick 上）释放。
    /// 已完成任务不计入本判定（做种由 `has_seeders` 保活，做种关闭的完成任务不
    /// 钉住会话），因此全部 BT 任务终态化后会话仍会立即按既有路径释放。
    #[cfg(feature = "bt")]
    pub(super) async fn maybe_release_bt_session(&mut self) {
        self.release_bt_session_if_idle(false).await;
    }

    /// 宽限复查点：仅当已进入「仅暂停任务保活」的空闲期时才复查，未进入时
    /// （含无会话）是纯内存的 `Option` 判断，零 I/O。只负责宽限到期后的释放——
    /// 其余释放时机仍由各事件驱动路径上的 [`Self::maybe_release_bt_session`] 决定。
    #[cfg(feature = "bt")]
    pub(super) async fn recheck_bt_session_paused_grace(&mut self) {
        if self.bt_release_deferred
            && self
                .bt_session
                .as_ref()
                .is_none_or(|bt| !bt.has_inflight_adds() && !bt.has_reseeding())
        {
            self.bt_release_deferred = false;
            self.maybe_release_bt_session().await;
            return;
        }
        if self.bt_paused_idle_since.is_none() {
            return;
        }
        self.release_bt_session_if_idle(true).await;
    }

    /// 收集 [`decide_bt_session_release`] 所需的保活来源。按代价由低到高短路：
    /// 已有硬保活来源时不再计算后续项（尤其是要遍历句柄取 stats 的
    /// `has_paused_incomplete`）。
    #[cfg(feature = "bt")]
    async fn bt_session_holds(&self) -> BtSessionHolds {
        let mut holds = BtSessionHolds {
            active_download: self.runs.active_runs().any(|e| e.is_bt),
            ..BtSessionHolds::default()
        };
        #[cfg(feature = "plugins")]
        if !self.bt_archive_results.lock().await.is_empty() {
            holds.active_download = true;
        }
        let Some(bt) = &self.bt_session else {
            return holds;
        };
        // 先读在途挂载、再读做种表：挂载先登记做种才注销在途，反过来读两边都可能落空。
        let reseeding = bt.has_reseeding();
        if holds.busy_reason().is_none() {
            holds.seeders = bt.has_seeders().await;
        }
        if holds.busy_reason().is_none() {
            // BT tasks bypass the pending queue, so the queue guard is purely
            // defensive in case the invariant changes in the future.
            holds.queued = self.queue.pending.has_bt_url();
            // Detached `add_torrent` tasks hold an `Arc<Session>` that keeps the
            // BT listening port bound; creating a new session while the old port
            // is in use causes the next BT download to fail immediately.
            // 做种的重新挂载不计入前者，中途同样不能拆会话。
            holds.inflight_add = bt.has_inflight_adds() || reseeding;
        }
        if holds.busy_reason().is_none() {
            holds.paused_incomplete = bt.has_paused_incomplete().await;
        }
        holds
    }

    /// [`Self::maybe_release_bt_session`] / [`Self::recheck_bt_session_paused_grace`]
    /// 的共同实现。`periodic` 为 `true` 时来自 5s tick：不刷日志（日志落盘会成为
    /// 空闲期的周期写），且仅在暂停宽限到期时才释放。
    #[cfg(feature = "bt")]
    async fn release_bt_session_if_idle(&mut self, periodic: bool) {
        if self.bt_session.is_none() {
            self.bt_paused_idle_since = None;
            return;
        }
        // 停机由收尾流程关停会话并等它结束。
        if self.runs.is_closed() {
            return;
        }
        let holds = self.bt_session_holds().await;
        let verdict = decide_bt_session_release(
            holds,
            &mut self.bt_paused_idle_since,
            std::time::Instant::now(),
            BT_SESSION_PAUSED_IDLE_GRACE,
        );
        match verdict {
            BtSessionVerdict::Keep(reason) => {
                self.bt_release_deferred |= matches!(reason, BtSessionKeep::InflightAdd);
                if !periodic {
                    match reason {
                        BtSessionKeep::Seeders => {
                            log_info!("[manager] deferring BT session release — seeders active");
                        }
                        BtSessionKeep::InflightAdd => log_info!(
                            "[manager] deferring BT session release — detached add_torrent still in flight"
                        ),
                        BtSessionKeep::ActiveDownload | BtSessionKeep::QueuedTask => {}
                    }
                }
                return;
            }
            BtSessionVerdict::KeepPausedGrace {
                just_armed,
                remaining,
            } => {
                if just_armed || !periodic {
                    log_info!(
                        "[manager] deferring BT session release — paused BT task(s) hold resume state ({}s idle grace left)",
                        remaining.as_secs()
                    );
                }
                return;
            }
            BtSessionVerdict::Release { after_paused_grace } => {
                if after_paused_grace {
                    log_info!(
                        "[manager] only paused BT task(s) held the BT session for {}s — releasing BT session",
                        BT_SESSION_PAUSED_IDLE_GRACE.as_secs()
                    );
                } else if periodic {
                    // 周期复查不负责「无任何保活来源」的释放，交事件驱动路径。
                    return;
                } else {
                    log_info!(
                        "[manager] no BT task holds live or resume state — releasing BT session"
                    );
                }
            }
        }
        self.release_idle_bt_session();
    }

    /// 分类归档还没搬完的任务。授权已消耗，行被删后不会再搬。
    #[cfg(all(feature = "bt", feature = "plugins"))]
    pub(super) async fn in_flight_bt_archive_ids(&self) -> HashSet<String> {
        self.bt_archive_results
            .lock()
            .await
            .keys()
            .cloned()
            .collect()
    }

    #[cfg(not(all(feature = "bt", feature = "plugins")))]
    pub(super) async fn in_flight_bt_archive_ids(&self) -> HashSet<String> {
        std::future::ready(HashSet::new()).await
    }

    /// BT 被禁用时，新建任务（magnet / 种子字节 / 解出真实地址为 BT 的 thunder 链接）
    /// 是否会被 [`Self::create_task`] 拒绝。BT 启用时恒为 `false`。
    ///
    /// 供 daemon 在建任务前预检，以便把 [`BT_DISABLED_MESSAGE`] 回报给客户端，
    /// 而不是等 `create_task` 返回无原因的 `None`。
    pub fn rejects_new_bt_task(&self, url: &str, torrent_file_bytes: &[u8]) -> bool {
        if self.bt_config.enabled {
            return false;
        }
        if !torrent_file_bytes.is_empty() || is_bt_url(url) {
            return true;
        }
        crate::thunder::is_thunder_url(url)
            && crate::thunder::decode_thunder_url(url).is_ok_and(|real| is_bt_url(&real))
    }

    /// BT 被禁用时，`task_ids` 中会被恢复流程拒绝的 BT 任务 ID 子集（含已完成
    /// 待重新做种的任务）；BT 启用时恒为空。
    ///
    /// 供 daemon 在 resume 前预检：被拒的单任务恢复须向客户端回报
    /// [`BT_DISABLED_MESSAGE`]，而不是返回无信息的成功。
    pub async fn bt_disabled_resume_rejections(
        &self,
        task_ids: &[String],
    ) -> Result<Vec<String>, crate::error::DbError> {
        if self.bt_config.enabled {
            return Ok(Vec::new());
        }
        Ok(self
            .db
            .load_tasks_by_ids(task_ids)
            .await?
            .into_iter()
            .filter(|task| is_bt_url(&task.url))
            .map(|task| task.task_id)
            .collect())
    }

    /// BT 任务实况：已连接 peer（含速度）、peer 数量汇总与逐 tracker 汇报状态。
    /// 任务未在跑 / 暂停时 peer 为空，tracker 行仍列出（状态「未联系」）。
    ///
    /// # Errors
    /// 任务不存在、不是 BT 任务或读库失败。
    #[cfg(feature = "bt")]
    pub async fn bt_status(
        &self,
        task_id: &str,
    ) -> Result<crate::bt_status::BtStatusView, crate::bt_local_seed::LocalSeedError> {
        use crate::bt_local_seed::LocalSeedError;
        use crate::bt_status::{BtStatusView, PeerCounts, PeerRow};
        let db_error =
            |error: crate::error::DbError| LocalSeedError::Operation(format!("{error:#}"));
        let (url, bytes, saved_web_seeds) = self
            .db
            .load_bt_status_inputs(task_id)
            .await
            .map_err(db_error)?
            .ok_or_else(|| LocalSeedError::InvalidArgument("task not found".to_owned()))?;
        // 种子自带的 tracker 层（BEP 12；磁力链接每个 `tr=` 自成一层）、私有标记与 v2 info hash。
        let (info_hash, mut info_hash_v2, own_tiers, mut private): (
            String,
            Option<String>,
            Vec<Vec<String>>,
            bool,
        ) = if let Some(bytes) = bytes.as_deref().filter(|bytes| !bytes.is_empty()) {
            let parsed = librqbit::torrent_from_bytes(bytes).map_err(|error| {
                LocalSeedError::InvalidArgument(format!("torrent parse error: {error}"))
            })?;
            let tiers = parsed
                .announce_tiers()
                .into_iter()
                .map(|tier| {
                    tier.into_iter()
                        .map(|tracker| String::from_utf8_lossy(tracker.as_ref()).into_owned())
                        .collect()
                })
                .collect();
            (
                parsed.info_hash.as_string(),
                parsed.info_hash_v2.map(|hash| hash.as_string()),
                tiers,
                parsed.info.data.private,
            )
        } else if is_magnet(&url) {
            let info_hash = TorrentSource::Magnet(url.clone())
                .info_hash_hex()
                .ok_or_else(|| LocalSeedError::InvalidArgument("invalid magnet link".to_owned()))?;
            let magnet =
                librqbit::Magnet::parse(&crate::bt_downloader::normalize_magnet(&url)).ok();
            let info_hash_v2 = magnet
                .as_ref()
                .and_then(librqbit::Magnet::as_id32)
                .map(|hash| hash.as_string());
            let tiers = magnet
                .map(|magnet| magnet.trackers.into_iter().map(|url| vec![url]).collect())
                .unwrap_or_default();
            (info_hash, info_hash_v2, tiers, false)
        } else {
            return Err(LocalSeedError::InvalidArgument(
                "not a BitTorrent task".to_owned(),
            ));
        };

        let guard_hash: Option<[u8; 20]> = hex::decode(&info_hash)
            .ok()
            .and_then(|bytes| bytes.try_into().ok());
        let guard = self.bt_guard.guard();
        let mut peers: Vec<PeerRow> = Vec::new();
        let mut counts = PeerCounts::default();
        let handle = match &self.bt_session {
            Some(bt) => bt.cached_handle(task_id).await,
            None => None,
        };
        let trackers = match &handle {
            Some(handle) => {
                let own: Vec<String> = own_tiers.iter().flatten().cloned().collect();
                crate::bt_status::tracker_rows(handle.trackers(), &own)
            }
            // 不在会话里：列出启动后会用到的 tracker。私有种子不追加会话 tracker（BEP 27）。
            None => {
                let session = if private {
                    Vec::new()
                } else {
                    crate::bt_downloader::extra_trackers_for(&self.bt_config)
                };
                crate::bt_status::idle_tracker_rows(&own_tiers, &session)
            }
        };
        let mut web_seeds = handle.as_ref().map_or_else(Vec::new, |handle| {
            crate::bt_status::web_seed_rows(handle.web_seeds())
        });
        let web_seeds_enabled = match (&self.bt_session, &handle) {
            (Some(bt), Some(_)) => bt.web_seeds_enabled(),
            _ => self.bt_config.enable_webseed,
        };
        for url in saved_web_seeds {
            if !web_seeds.iter().any(|seed| seed.url == url) {
                use crate::bt_status::{WebSeedRow, WebSeedState};
                web_seeds.push(WebSeedRow {
                    url,
                    state: if !web_seeds_enabled {
                        WebSeedState::Disabled
                    } else if handle.is_some() {
                        WebSeedState::Rejected
                    } else {
                        WebSeedState::Pending
                    },
                    ..Default::default()
                });
            }
        }
        if let Some(handle) = handle {
            // 磁力任务的 v2 哈希与私有标记在取得元数据后才知道。
            info_hash_v2 =
                info_hash_v2.or_else(|| handle.info_hash_v2().map(|hash| hash.as_string()));
            private = private
                || handle
                    .with_metadata(|meta| meta.info.info().private)
                    .is_ok_and(|flag| flag);
            if let Some(live) = handle.live() {
                // 国旗：库未就绪时后台下载（只在有人查看 peer 列表时触发）。
                crate::geoip::ensure_background(self.data_dir.clone(), self.proxy_config.clone());
                let filter = serde_json::from_value(serde_json::json!({ "state": "live" }))
                    .map_err(|error| LocalSeedError::Operation(error.to_string()))?;
                peers = live
                    .per_peer_stats_snapshot(filter)
                    .peers
                    .into_iter()
                    .map(|(addr, stats)| {
                        let country = crate::geoip::lookup_addr(&addr);
                        let insight = guard_hash.and_then(|hash| {
                            addr.parse::<std::net::SocketAddr>()
                                .ok()
                                .and_then(|socket| guard.peer_insight(&hash, socket))
                        });
                        PeerRow {
                            addr,
                            client: stats.client_name.unwrap_or_default(),
                            transport: stats
                                .conn_kind
                                .map(|kind| format!("{kind:?}").to_lowercase())
                                .unwrap_or_default(),
                            downloaded: stats.counters.fetched_bytes,
                            uploaded: stats.counters.uploaded_bytes,
                            down_bps: 0,
                            up_bps: 0,
                            country,
                            insight,
                        }
                    })
                    .collect();
            }
            if let Some(live) = handle.stats().live {
                let ps = &live.snapshot.peer_stats;
                counts = PeerCounts {
                    live: ps.live,
                    connecting: ps.connecting,
                    queued: ps.queued,
                    seen: ps.seen,
                    dead: ps.dead,
                };
            }
        }
        crate::bt_status::apply_speeds(task_id, &mut peers);
        peers.sort_by(|a, b| {
            (b.down_bps + b.up_bps)
                .cmp(&(a.down_bps + a.up_bps))
                .then_with(|| (b.downloaded + b.uploaded).cmp(&(a.downloaded + a.uploaded)))
                .then_with(|| a.addr.cmp(&b.addr))
        });
        let dht = crate::bt_status::DhtStatus::resolve(
            self.bt_config.enable_dht,
            private,
            self.bt_session.as_ref().map(|bt| bt.dht_nodes()),
        );
        Ok(BtStatusView {
            dht_enabled: self.bt_config.enable_dht,
            dht,
            counts,
            trackers,
            peers,
            web_seeds,
            info_hash,
            info_hash_v2: info_hash_v2.unwrap_or_default(),
        })
    }

    /// BT 监听端口与端口映射实况；没有 BT 会话（尚无 BT 任务 / BT 已禁用）时 `running` 为假。
    #[cfg(feature = "bt")]
    #[must_use]
    pub fn bt_port_status(&self) -> crate::bt_status::BtPortStatusView {
        self.bt_session
            .as_ref()
            .map(|bt| bt.port_status())
            .unwrap_or_default()
    }

    /// 立即向 BT 任务当前在用的 tracker 重新汇报（对齐 qBittorrent「强制重新汇报」）。
    ///
    /// # Errors
    /// 任务不存在 / 不是 BT 任务（`NotFound`），或当前不在汇报——未运行、暂停、校验中
    /// （`StateConflict`）。
    #[cfg(feature = "bt")]
    pub async fn reannounce_task(
        &self,
        task_id: &str,
    ) -> Result<(), crate::bt_task_files::BtTaskOpError> {
        use crate::bt_task_files::BtTaskOpError;
        let task = self
            .db
            .load_task_by_id(task_id)
            .await?
            .ok_or(BtTaskOpError::NotFound)?;
        if !is_bt_url(&task.url) {
            return Err(BtTaskOpError::NotFound);
        }
        let Some(bt) = &self.bt_session else {
            return Err(BtTaskOpError::StateConflict(
                "the task is not running".to_owned(),
            ));
        };
        bt.reannounce(task_id)
            .await
            .map_err(BtTaskOpError::StateConflict)
    }

    /// BT 任务的文件表（「文件」页）：每个非 padding 文件的路径、大小、已校验字节与优先级。
    ///
    /// 任务在会话里时取句柄实况；不在会话里（未启动 / 重启后尚未恢复 / 已完成未做种）时由
    /// 落库的种子元数据、选择与优先级表拼出，进度按快速恢复位图折算（已完成任务 = 选中的
    /// 文件全有）。还没有元数据（磁力链接尚未解析完）时为空表。
    ///
    /// # Errors
    /// 任务不存在 / 不是 BT 任务（`NotFound`），或读库失败。
    #[cfg(feature = "bt")]
    pub async fn bt_task_files(
        &self,
        task_id: &str,
    ) -> Result<crate::bt_task_files::BtTaskFiles, crate::bt_task_files::BtTaskOpError> {
        use crate::bt_task_files::{
            BtTaskFiles, BtTaskOpError, build_rows, file_levels, parse_priority_table,
        };
        let task = self
            .db
            .load_task_by_id(task_id)
            .await?
            .ok_or(BtTaskOpError::NotFound)?;
        if !is_bt_url(&task.url) {
            return Err(BtTaskOpError::NotFound);
        }
        let completed = task.status == 3;
        // 文件选择确认之前（选择对话框还开着）不能改：确认会整体覆盖选择。
        let selection = self.db.load_bt_selected_files(task_id).await?;
        let editable = !completed && selection.is_some();
        if let Some(bt) = &self.bt_session
            && let Some(live) = bt.live_task_files(task_id).await
        {
            return Ok(BtTaskFiles {
                editable: editable && !live.finishing,
                files: build_rows(&live.files, &live.levels, &live.progress),
            });
        }
        let Some(layout) = self.stored_bt_layout(&task).await? else {
            return Ok(BtTaskFiles::default());
        };
        let (levels_text, renames_text) = self
            .db
            .get_task_bt_file_state(task_id)
            .await?
            .unwrap_or_default();
        // 行里显示当前路径（含重命名）。
        let current = crate::bt_task_files::with_renames(
            &layout.files,
            &crate::bt_task_files::parse_rename_table(&renames_text),
        );
        let levels = file_levels(
            &layout.files,
            selection.as_deref(),
            &parse_priority_table(&levels_text),
        );
        let progress: Vec<u64> = if completed {
            layout
                .files
                .iter()
                .zip(&levels)
                .map(|(file, level)| if *level > 0 { file.size } else { 0 })
                .collect()
        } else {
            self.stored_bt_progress(&layout).await
        };
        Ok(BtTaskFiles {
            editable,
            files: build_rows(&current, &levels, &progress),
        })
    }

    /// 不在会话里的任务每个文件已校验的字节：按 librqbit 留下的快速恢复位图折算。
    /// 没有位图（从未开始下载）= 全 0；读不出来只影响展示，记日志后同样按 0。
    #[cfg(feature = "bt")]
    async fn stored_bt_progress(&self, layout: &crate::bt_task_files::TorrentLayout) -> Vec<u64> {
        let bitv = crate::bt_partfile::persistence_dir(&self.app_data_dir)
            .join(format!("{}.bitv", layout.info_hash));
        let have = match tokio::fs::read(&bitv).await {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => {
                log_info!(
                    "[manager] fast-resume bitfield {} unreadable: {}",
                    bitv.display(),
                    error
                );
                Vec::new()
            }
        };
        crate::bt_task_files::progress_from_bitfield(&layout.files, layout.piece_length, &have)
    }

    /// 不在会话里的 BT 任务的种子布局：库里的种子字节（.torrent 建的任务），否则会话目录里
    /// librqbit 缓存的 `{info_hash}.torrent`（磁力任务取得元数据后才有，须与任务的 info hash
    /// 一致）。都没有返回 `None`。
    #[cfg(feature = "bt")]
    pub(super) async fn stored_bt_layout(
        &self,
        task: &TaskInfo,
    ) -> Result<Option<Arc<crate::bt_task_files::TorrentLayout>>, DbError> {
        use crate::bt_task_files::layout_from_torrent_bytes;
        let cached = self
            .bt_layout_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .filter(|(task_id, _)| *task_id == task.task_id)
            .map(|(_, layout)| Arc::clone(layout));
        if cached.is_some() {
            return Ok(cached);
        }
        let stored = self
            .db
            .load_torrent_file_bytes(&task.task_id)
            .await?
            .filter(|bytes| !bytes.is_empty());
        let layout = if let Some(bytes) = stored {
            // 解析是纯 CPU，大种子有数 MB：放到阻塞线程。
            tokio::task::spawn_blocking(move || layout_from_torrent_bytes(&bytes))
                .await
                .ok()
                .flatten()
        } else if let Some(expected) = TorrentSource::Magnet(task.url.clone())
            .info_hash_hex()
            .filter(|_| is_magnet(&task.url))
        {
            let path = crate::bt_partfile::persistence_dir(&self.app_data_dir)
                .join(format!("{expected}.torrent"));
            tokio::task::spawn_blocking(move || {
                let bytes = std::fs::read(path).ok()?;
                layout_from_torrent_bytes(&bytes)
                    .filter(|layout| layout.info_hash.eq_ignore_ascii_case(&expected))
            })
            .await
            .ok()
            .flatten()
        } else {
            None
        };
        let layout = layout.map(Arc::new);
        if let Some(layout) = &layout {
            *self
                .bt_layout_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                Some((task.task_id.clone(), Arc::clone(layout)));
        }
        Ok(layout)
    }

    /// 修改 BT 任务的文件优先级（`(文件下标, 级别)`：`0` 不下载、`1` 普通、`6` 高、`7` 最高；
    /// 只改列出的文件）。下载中当即生效；不在会话里的任务只改库，下次启动时带上。选择
    /// （级别是否为 0）与级别分别落在 `bt_selected_files` 与 `bt_file_priorities`。
    ///
    /// # Errors
    /// 任务不存在 / 不是 BT 任务（`NotFound`）；已完成、正在完成收尾、文件选择尚未确认或
    /// 还没有元数据（`StateConflict`）；下标 / 级别无效或改完后没有文件要下载
    /// （`InvalidArgument`，整批不生效）。
    #[cfg(feature = "bt")]
    pub async fn set_task_file_priorities(
        &self,
        task_id: &str,
        changes: &[(u32, u8)],
    ) -> Result<(), crate::bt_task_files::BtTaskOpError> {
        use crate::bt_task_files::{
            BtTaskOpError, apply_priority_changes, file_levels, format_priority_table,
            parse_priority_table, selection_from_levels,
        };
        let task = self
            .db
            .load_task_by_id(task_id)
            .await?
            .ok_or(BtTaskOpError::NotFound)?;
        if !is_bt_url(&task.url) {
            return Err(BtTaskOpError::NotFound);
        }
        if self.bt_move_running(task_id) {
            return Err(BtTaskOpError::StateConflict(
                "the task's data is being moved".to_owned(),
            ));
        }
        if task.status == 3 {
            return Err(BtTaskOpError::StateConflict(
                "the download has already completed".to_owned(),
            ));
        }
        let Some(selection) = self.db.load_bt_selected_files(task_id).await? else {
            return Err(BtTaskOpError::StateConflict(
                "the files to download have not been chosen yet".to_owned(),
            ));
        };
        let live = match &self.bt_session {
            Some(bt) if bt.cached_handle(task_id).await.is_some() => {
                Some(bt.set_file_priorities(task_id, changes).await?)
            }
            _ => None,
        };
        // 不在会话里的任务没有下载循环替它刷新进度：连同已下载量一起按新选择重算。
        let (files, next, stored_progress) = match live {
            Some((files, next)) => (Arc::new(files), next, None),
            None => {
                let layout = self.stored_bt_layout(&task).await?.ok_or_else(|| {
                    BtTaskOpError::StateConflict("the torrent metadata is not known yet".to_owned())
                })?;
                let (levels_text, _renames) = self
                    .db
                    .get_task_bt_file_state(task_id)
                    .await?
                    .unwrap_or_default();
                let current = file_levels(
                    &layout.files,
                    Some(&selection),
                    &parse_priority_table(&levels_text),
                );
                let next = apply_priority_changes(&layout.files, &current, changes)?;
                let progress = self.stored_bt_progress(&layout).await;
                (Arc::new(layout.files.clone()), next, Some(progress))
            }
        };
        let (indices, all) = selection_from_levels(&files, &next);
        self.db
            .save_bt_selected_files(task_id, &indices, all)
            .await?;
        self.db
            .set_task_bt_file_priorities(task_id, &format_priority_table(&next))
            .await?;
        // 任务大小 = 选中文件之和（与启动下载时的口径一致）。
        let wanted = |slot: usize| next.get(slot).is_some_and(|level| *level > 0);
        let selected_total: u64 = files
            .iter()
            .enumerate()
            .filter(|(slot, file)| !file.padding && wanted(*slot))
            .map(|(_, file)| file.size)
            .sum();
        self.db
            .update_task_total_bytes(task_id, i64::try_from(selected_total).unwrap_or(i64::MAX))
            .await?;
        if let Some(progress) = stored_progress {
            let downloaded: u64 = progress
                .iter()
                .enumerate()
                .filter(|(slot, _)| wanted(*slot))
                .map(|(_, bytes)| *bytes)
                .sum();
            self.db
                .update_task_progress(
                    task_id,
                    i64::try_from(downloaded.min(selected_total)).unwrap_or(i64::MAX),
                )
                .await?;
        }
        Ok(())
    }

    /// BT 任务的分享材料：磁力链接（含种子自带与会话追加的 tracker）与可选 `.torrent` 字节。
    /// 优先用库里持久化的种子字节；纯磁力任务只有磁力链接，不返回种子字节。
    ///
    /// # Errors
    /// 任务不存在、不是 BT 任务或读库失败。
    #[cfg(feature = "bt")]
    pub async fn torrent_share(
        &self,
        task_id: &str,
        include_torrent: bool,
    ) -> Result<
        (crate::bt_local_seed::TorrentShare, Option<Vec<u8>>),
        crate::bt_local_seed::LocalSeedError,
    > {
        use crate::bt_local_seed::{LocalSeedError, TorrentShare, torrent_share};
        let db_error =
            |error: crate::error::DbError| LocalSeedError::Operation(format!("{error:#}"));
        let task = self
            .db
            .load_task_by_id(task_id)
            .await
            .map_err(db_error)?
            .ok_or_else(|| LocalSeedError::InvalidArgument("task not found".to_owned()))?;
        let extras = crate::bt_downloader::extra_trackers_for(&self.bt_config);
        let bytes = self
            .db
            .load_torrent_file_bytes(task_id)
            .await
            .map_err(db_error)?
            .filter(|bytes| !bytes.is_empty());
        if let Some(bytes) = bytes {
            let share = torrent_share(&bytes, &extras)?;
            return Ok((share, include_torrent.then_some(bytes)));
        }
        if is_magnet(&task.url) {
            let info_hash = TorrentSource::Magnet(task.url.clone())
                .info_hash_hex()
                .ok_or_else(|| LocalSeedError::InvalidArgument("invalid magnet link".to_owned()))?;
            let info_hash_v2 =
                librqbit::Magnet::parse(&crate::bt_downloader::normalize_magnet(&task.url))
                    .ok()
                    .and_then(|magnet| magnet.as_id32())
                    .map(|hash| hash.as_string())
                    .unwrap_or_default();
            let name = crate::bt_downloader::magnet_display_name(&task.url).unwrap_or_default();
            let magnet = crate::bt_downloader::magnet_with_trackers(&task.url, &extras);
            return Ok((
                TorrentShare {
                    info_hash,
                    info_hash_v2,
                    name,
                    magnet,
                },
                None,
            ));
        }
        Err(LocalSeedError::InvalidArgument(
            "not a BitTorrent task".to_owned(),
        ))
    }

    /// 已完成 BT 任务的完整性校验（`daemon.task.verify`）：按种子 piece 表全量重哈希
    /// 落盘数据，只读、不改任务状态。前置校验与元数据收集在 actor 内完成，返回的
    /// future 在阻塞线程上哈希、可在 actor 之外 `await`；同一任务同时只跑一个，
    /// 删除任务或引擎关停时取消。
    #[cfg(feature = "bt")]
    pub async fn bt_integrity_check_future(
        &self,
        task_id: &str,
    ) -> Result<
        impl Future<
            Output = Result<
                crate::bt_verify::BtIntegrityReport,
                crate::bt_verify::BtIntegrityError,
            >,
        > + Send
        + use<>,
        crate::bt_verify::BtIntegrityError,
    > {
        use crate::bt_verify::{BtIntegrityError, LandedCheck, MetadataSources};

        let db_error = |error: DbError| BtIntegrityError::Internal(format!("{error:#}"));
        let task = self
            .db
            .load_task_by_id(task_id)
            .await
            .map_err(db_error)?
            .ok_or(BtIntegrityError::NotFound)?;
        if task.status != 3 || !is_bt_url(&task.url) {
            return Err(BtIntegrityError::NotEligible);
        }
        // 搬移只完成一半时文件分在两处，校验会误报缺数据。
        if self.bt_move_running(task_id) || self.bt_move_pending(task_id).await {
            return Err(BtIntegrityError::Busy);
        }
        let guard = self
            .integrity_checks
            .begin(task_id)
            .ok_or(BtIntegrityError::Busy)?;

        let live = match &self.bt_session {
            Some(bt) => match bt.cached_handle(task_id).await {
                Some(handle) => match handle.with_metadata(|meta| meta.torrent_bytes.clone()) {
                    Ok(bytes) => Some(bytes),
                    Err(error) => {
                        log_info!(
                            "[manager] integrity check {}: live metadata unavailable: {:#}",
                            task_id,
                            error
                        );
                        None
                    }
                },
                None => None,
            },
            None => None,
        };
        let stored = if live.is_none() {
            self.db
                .load_torrent_file_bytes(task_id)
                .await
                .map_err(db_error)?
                .map(bytes::Bytes::from)
        } else {
            None
        };
        let cached = if is_magnet(&task.url) {
            TorrentSource::Magnet(task.url.clone())
                .info_hash_hex()
                .map(|hash| {
                    (
                        crate::bt_partfile::persistence_dir(&self.app_data_dir)
                            .join(format!("{hash}.torrent")),
                        hash,
                    )
                })
        } else {
            None
        };
        let selection = self
            .db
            .load_bt_selected_files(task_id)
            .await
            .map_err(db_error)?
            .filter(|list| !list.is_empty() && list.iter().all(|&index| index >= 0))
            .map(|list| list.into_iter().map(|index| index as usize).collect());

        let local_work = crate::transfer_activity::LocalWorkGuard::new(self.sink.clone());
        let check = crate::bt_verify::run(
            LandedCheck {
                task_id: task_id.to_owned(),
                save_dir: PathBuf::from(&task.save_dir),
                file_name: task.file_name.clone(),
                selection,
                sidecar_path: crate::bt_partfile::sidecar_path(&self.app_data_dir, task_id),
                metadata: MetadataSources {
                    live,
                    stored,
                    cached,
                },
            },
            guard,
            local_work,
        );
        Ok(check)
    }

    /// `.torrent` 字节到手 → 建**真正的 BT 任务**（见
    /// [`crate::rss::RssDownloadPlan::is_torrent_file`]）。
    ///
    /// 抓取失败时**不**退化成「把 .torrent 当普通文件下下来」——那正是要修的
    /// 老毛病；条目留在 `New` 并进入指数退避，到期后自动重试（临时网络抖动自愈）。
    pub(super) async fn on_rss_torrent_ready(&mut self, outcome: crate::rss::RssTorrentOutcome) {
        let plan = *outcome.plan;
        if !outcome.error.is_empty() {
            log_info!(
                "[rss] torrent fetch failed, item backs off before the next auto attempt: {} ({})",
                plan.title,
                outcome.error
            );
            // 记录失败码与失败次数而非静默：条目保持 New，指数退避期内不参与自动派发，
            // 到期后排在没失败过的条目之后，失效种子不会长期占住 max_per_fetch 的名额。
            self.rss
                .record_torrent_failure(&plan.source_id, &plan.guid)
                .await;
            return;
        }
        let spec = NewTaskSpec {
            // BT 任务的 url 由 create_task 换成 `torrent-file://local` 哨兵，
            // 真正的内容走 torrent_file_bytes 持久化。
            url: plan.url.clone(),
            save_dir: self.resolve_rss_save_dir(&plan.save_dir, &plan.queue_id),
            torrent_file_bytes: outcome.bytes,
            proxy_url: plan.proxy_url.clone(),
            user_agent: plan.user_agent.clone(),
            queue_id: plan.queue_id.clone(),
            start_paused: plan.start_paused,
            unattended_selection: true,
            category_route: Self::rss_category_route(&plan.save_dir),
            ..Default::default()
        };
        let notify = plan.notify;
        let title = plan.title.clone();
        let source_id = plan.source_id.clone();
        if self.finish_rss_task(&plan, spec).await.is_none() {
            return;
        }
        self.rss
            .broadcast_items(&source_id, if notify { vec![title] } else { Vec::new() })
            .await;
        self.rss.broadcast_sources().await;
    }
}
