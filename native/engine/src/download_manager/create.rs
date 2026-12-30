//! 创建任务：校验、占名、落库与发布。

use super::CreationAnnounce;
use super::DownloadManager;
use super::PrepareOutcome;
use super::QueuedTask;
use super::ReservedTempPath;
#[cfg(feature = "bt")]
use super::bt_session::BT_DISABLED_MESSAGE;
#[cfg(not(feature = "bt"))]
use super::bt_session::BT_DISABLED_MESSAGE;
use super::change_url::ReplayableRequest;
use super::download_temp_path;
use super::egress::SiteAuthSession;
use super::file_state::FILE_SCAN_STAT_TIMEOUT_SECS;
use super::is_ed2k_url;
use super::is_magnet;
use super::lock_reserved;
use super::meta_probe::META_PROBE_WINDOW;
use super::meta_probe::defer_meta_probe;
use super::normalize_url_for_dedup;
use super::resolve::RESOLVER_UNAVAILABLE_MESSAGE;
#[cfg(feature = "bt")]
use crate::bt_downloader;
use crate::db::CreateBatchRecord;
use crate::db::Db;
use crate::db::NewTaskRow;
use crate::downloader;
use crate::error::DbError;
use crate::events::EngineEvent;
use crate::hls_downloader;
use crate::logger::log_info;
use crate::model::MAIN_QUEUE_ID;
use crate::model::TaskInfo;
use crate::naming;
use crate::path_guard::task_target_path;
use crate::protocol_proxy::DownloadProtocol;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use uuid::Uuid;

/// 本构建是否会因 eD2K 被编译期剔除而拒绝该新建任务（含解出 ed2k 地址的
/// thunder 链接）。有 `ed2k` feature 时恒为 `false`。
///
/// 供 daemon 在建任务前预检，以便把 [`UNSUPPORTED_PROTOCOL_MESSAGE`] 回报给
/// 客户端，而不是等 `create_task` 返回无原因的 `None`。BT 的对应预检是
/// [`DownloadManager::rejects_new_bt_task`]。
#[must_use]
pub fn rejects_unsupported_protocol(url: &str) -> bool {
    if cfg!(feature = "ed2k") {
        return false;
    }
    is_ed2k_url(url)
        || (crate::thunder::is_thunder_url(url)
            && crate::thunder::decode_thunder_url(url).is_ok_and(|real| is_ed2k_url(&real)))
}

/// 本构建不支持的链接协议（BT / eD2K 被编译期剔除）的通用拒绝文案。
pub const UNSUPPORTED_PROTOCOL_MESSAGE: &str =
    "unsupported link: protocol not available in this build";

/// 任务地址的换源协议分类：仅 http(s)/ftp 允许 [`DownloadManager::change_task_url`]
/// 换源，其余协议（ed2k/磁力/本地哨兵等）返回 `None`。
pub(super) fn task_url_protocol(url: &str) -> Option<&'static str> {
    let (scheme, _) = url.split_once("://")?;
    if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
        Some("http")
    } else if scheme.eq_ignore_ascii_case("ftp") {
        Some("ftp")
    } else {
        None
    }
}

/// Check the current host for an active duplicate URL and an occupied draft target.
///
/// This does not reserve the target, send requests to the source or alter tasks. A missing
/// filename or a failed path lookup leaves the disk result unknown.
pub async fn preflight_create(
    db: &Db,
    url: &str,
    save_dir: &str,
    file_name: &str,
    name_hint: &str,
    route: Option<&crate::category_route::CategoryRoute>,
) -> Result<(bool, Option<bool>), DbError> {
    let url = normalize_url_for_dedup(url);
    if task_url_protocol(url).is_none() {
        return Ok((false, None));
    }
    let active_duplicate = db
        .active_task_urls()
        .await?
        .iter()
        .any(|(_, existing, _)| normalize_url_for_dedup(existing) == url);
    if file_name.trim().is_empty() {
        return Ok((active_duplicate, None));
    }
    let (directory, file_name) = split_relative_file_name(save_dir, file_name.trim());
    if file_name.is_empty() {
        return Ok((active_duplicate, None));
    }
    let file_name =
        naming::complete_extension_offline(&file_name, name_hint, url).unwrap_or(file_name);
    let output = crate::category_route::output_name(&file_name, url, false);
    let save_dir = route
        .filter(|_| directory == save_dir)
        .and_then(|route| route.save_dir_for(output.as_deref().unwrap_or(&file_name), url, url))
        .unwrap_or(&directory);
    let file_name = if crate::url_kind::is_hls_url(url) {
        hls_downloader::force_ts_extension(&file_name)
    } else if crate::url_kind::is_dash_url(url) && file_name.to_ascii_lowercase().ends_with(".mpd")
    {
        Path::new(&file_name)
            .with_extension("mp4")
            .to_string_lossy()
            .into_owned()
    } else {
        file_name
    };
    let path = Path::new(&save_dir).join(naming::sanitize_filename(&file_name));
    let file_conflict = match tokio::time::timeout(
        std::time::Duration::from_secs(FILE_SCAN_STAT_TIMEOUT_SECS),
        tokio::fs::symlink_metadata(path),
    )
    .await
    {
        Ok(Ok(_)) => Some(true),
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => Some(false),
        Ok(Err(error)) => {
            tracing::debug!(kind = ?error.kind(), "download preflight could not inspect target");
            None
        }
        Err(_) => None,
    };
    Ok((active_duplicate, file_conflict))
}

/// webhook 载荷的临时文件名：探测前任务还没有 `file_name` 时，从来源 URL 推断。
/// http(s)/ftp 取路径末段，磁力取 `dn=`；其余协议（本地哨兵等）给不出可靠名字，
/// 返回空串。ed2k 在建任务时已从链接解析出文件名，不会走到这里。
pub(super) fn webhook_provisional_file_name(url: &str) -> String {
    let name = if is_magnet(url) {
        #[cfg(feature = "bt")]
        {
            bt_downloader::magnet_display_name(url)
        }
        #[cfg(not(feature = "bt"))]
        {
            None
        }
    } else if task_url_protocol(url).is_some() {
        naming::extract_from_url(url)
    } else {
        None
    };
    name.unwrap_or_default()
}

/// aria2 `out` 语义：`file_name` 可带相对 `save_dir` 的子目录（`folder/file.zip`）。
/// 目录部分逐段经 [`naming::sanitize_directory_name`] 清洗后并入 `save_dir`，返回的
/// `file_name` 只剩末段。空段、`.`、`..` 直接丢弃，根 / 盘符前缀（`C:`）被清洗成普通
/// 目录名，结果恒落在 `save_dir` 之内。不含分隔符或 `save_dir` 为空时原样返回。
pub(super) fn split_relative_file_name(save_dir: &str, file_name: &str) -> (String, String) {
    if save_dir.trim().is_empty() || !file_name.contains(['/', '\\']) {
        return (save_dir.to_owned(), file_name.to_owned());
    }
    let mut parts: Vec<&str> = file_name
        .split(['/', '\\'])
        .map(str::trim)
        .filter(|part| !part.is_empty() && *part != "." && *part != "..")
        .collect();
    let Some(base) = parts.pop() else {
        return (save_dir.to_owned(), String::new());
    };
    let mut dir = PathBuf::from(save_dir);
    for part in parts {
        dir.push(naming::sanitize_directory_name(part));
    }
    (dir.to_string_lossy().into_owned(), base.to_owned())
}

/// 删除任务文件前的守卫：两条任务的 `file_name` 指向同一磁盘名（手工改名、历史数据、
/// 插件登记的产物名撞上别的任务）时，删除其一不得带走另一条任务的产物。
/// 查询失败按「被占用」处理——破坏性操作宁可少删。
///
/// 没起跑过的任务也算占名，用于给新文件选名；判断现有文件归谁用 [`file_owned_by_others`]。
pub(super) async fn file_name_claimed_by_others(
    db: &crate::db::Db,
    save_dir: &str,
    file_name: &str,
    exclude: &[String],
) -> bool {
    if file_name.is_empty() {
        return false;
    }
    let owners = db.list_task_ids_by_file(save_dir, file_name).await;
    claimed_or_linked(db, save_dir, file_name, exclude, owners).await
}

/// 磁盘上的现有文件是否归其他任务。没起跑过的任务只有候选名，不算。
pub(super) async fn file_owned_by_others(
    db: &crate::db::Db,
    save_dir: &str,
    file_name: &str,
    exclude: &[String],
) -> bool {
    if file_name.is_empty() {
        return false;
    }
    let owners = db.list_file_owners(save_dir, file_name).await;
    claimed_or_linked(db, save_dir, file_name, exclude, owners).await
}

async fn claimed_or_linked(
    db: &crate::db::Db,
    save_dir: &str,
    file_name: &str,
    exclude: &[String],
    owners: Result<Vec<String>, DbError>,
) -> bool {
    match owners {
        Ok(owners) if owners.iter().any(|id| !exclude.contains(id)) => true,
        Ok(_) => match task_target_path(save_dir, file_name) {
            Some(path) => crate::publication::is_linked_path(db, &path, exclude).await,
            None => false,
        },
        Err(e) => {
            log_info!(
                "[manager] file owner lookup failed for {}/{}: {} — skipping delete",
                save_dir,
                file_name,
                e
            );
            true
        }
    }
}

/// `dedup_filename` 的同步版本，供任务启动序幕与 HLS 误判回退使用。
///
/// Checks both the on-disk state and the `reserved` in-flight set so that
/// the chosen name does not collide with files already being downloaded by
/// sibling tasks in the same batch.
///
/// **本函数不持任何锁、不整目录扫描**：磁盘冲突逐候选 `symlink_metadata`
/// 探测（由文件系统裁决大小写；重度冲突才退化为一次扫描，见
/// [`crate::output::dedup_name_by_probe`]），`reserved` 由调用方传入快照。需要
/// 「选名 + 预订」原子性的调用方用 [`reserve_deduped_name`]。
/// `overwrite` 允许替换 `name` 时:磁盘上**仅最终文件**存在不算冲突——保留
/// 原名,完成时由 finalize 覆盖旧文件;`.fdownloading` 临时文件(在途下载)与
/// `reserved` 预订命中仍是硬冲突,照旧编号改名,绝不覆盖其他任务的在途/产物。
/// 目录同名也照旧改名(文件不能覆盖目录)。
///
/// `companion_mp4`:HLS 的成品是 `<stem>.mp4`(由 `.ts` remux 而来),同 stem 的
/// `.mp4` 已存在时同样视为冲突(除非 `overwrite` 允许替换),选出的 stem 对
/// `.ts` 与 `.mp4` 同时空闲。
///
/// 探测遇到无法判定的 I/O 错误时返回 UUID 后缀名（保守：绝不可能覆盖已有文件）。
pub(super) fn dedup_filename_sync(
    dir: &std::path::Path,
    name: &str,
    reserved: &HashSet<std::path::PathBuf>,
    overwrite: &crate::file_exists::OverwritePolicy,
    companion_mp4: bool,
    companion_audio: bool,
) -> String {
    let rules = crate::output::DedupRules {
        reserved: Some(reserved),
        avoid: None,
        allow_overwrite: overwrite.permits(name),
        companion_mp4,
        companion_audio,
    };
    match crate::output::dedup_name_by_probe(dir, name, &rules) {
        Ok(chosen) => chosen,
        Err(error) => {
            crate::logger::report_warning("download-manager", "probe filename collisions", &error);
            crate::output::uuid_suffixed_name(name)
        }
    }
}

/// 选出不冲突的名字并在 `reserved` 里预订其 `.fdownloading` 路径（同步，须在阻塞
/// 线程上调用）。
///
/// **锁内无任何文件 I/O**，只做 `HashSet::insert` / `remove`：
///   1. 锁外用 [`crate::output::DedupCursor`] 按编号升序探测磁盘，取下一个磁盘空闲候选；
///   2. 锁内 `insert`——已被兄弟任务抢先预订（`insert` 返回 false）就在同一游标上
///      继续取下一个候选，不从头重探，因此任意并发度下都线性收敛；
///   3. 预订公开后锁外复核磁盘：兄弟任务在「探测 → 预订」窗口内完成并释放预订
///      时其最终文件已在磁盘上，复核命中则撤销预订、继续取下一个候选。
///
/// 编号耗尽或磁盘探测出错时用 UUID 后缀名（不可能与任何条目冲突）兜底。
pub(super) fn reserve_deduped_name_blocking(
    reserved: &Arc<Mutex<HashSet<PathBuf>>>,
    dir: &std::path::Path,
    name: &str,
    overwrite: &crate::file_exists::OverwritePolicy,
    companion_mp4: bool,
    companion_audio: bool,
) -> (String, ReservedTempPath) {
    let temp_of = |chosen: &str| dir.join(format!("{chosen}{}", crate::path_guard::TEMP_EXT));
    let allow_overwrite = overwrite.permits(name);
    let rules = crate::output::DedupRules {
        reserved: None,
        avoid: None,
        allow_overwrite,
        companion_mp4,
        companion_audio,
    };
    let mut cursor = crate::output::DedupCursor::new(dir, name, rules);
    loop {
        let chosen = match cursor.next_free() {
            Ok(Some(chosen)) => chosen,
            Ok(None) => break,
            Err(error) => {
                crate::logger::report_warning(
                    "download-manager",
                    "probe filename collisions",
                    &error,
                );
                break;
            }
        };
        let Some(reservation) = ReservedTempPath::try_new(reserved, temp_of(&chosen)) else {
            continue;
        };
        let overwrite_final = allow_overwrite && chosen == name;
        match downloader::name_free_on_disk(dir, &chosen, &rules, overwrite_final) {
            Ok(true) => return (chosen, reservation),
            Ok(false) => {}
            Err(error) => {
                // 刚刚探测成功过，复核失败属瞬时故障：保守地改选 UUID 名。
                crate::logger::report_warning(
                    "download-manager",
                    "recheck reserved filename",
                    &error,
                );
                break;
            }
        }
    }
    loop {
        let unique = crate::output::uuid_suffixed_name(name);
        if let Some(reservation) = ReservedTempPath::try_new(reserved, temp_of(&unique)) {
            return (unique, reservation);
        }
    }
}

/// [`reserve_deduped_name_blocking`] 的 async 包装：放进阻塞池执行，磁盘探测
/// 不占 async 工作线程，也不在持锁状态下做任何 I/O。
pub(super) async fn reserve_deduped_name(
    reserved: &Arc<Mutex<HashSet<std::path::PathBuf>>>,
    dir: &std::path::Path,
    name: &str,
    overwrite: &crate::file_exists::OverwritePolicy,
    companion_mp4: bool,
    companion_audio: bool,
) -> Result<(String, ReservedTempPath), tokio::task::JoinError> {
    let reserved = Arc::clone(reserved);
    let dir = dir.to_path_buf();
    let name = name.to_string();
    let overwrite = overwrite.clone();
    tokio::task::spawn_blocking(move || {
        reserve_deduped_name_blocking(
            &reserved,
            &dir,
            &name,
            &overwrite,
            companion_mp4,
            companion_audio,
        )
    })
    .await
}

pub(super) fn provisional_name(
    url: &str,
    file_name: &str,
    protocol: DownloadProtocol,
) -> Option<(String, bool)> {
    if !file_name.is_empty() || !(url.starts_with("http://") || url.starts_with("https://")) {
        return None;
    }
    let resolved = naming::name_from_url(url)?;
    // HLS 根清单的响应头优先于签名查询名，解析前两种 URL 来源都只是占位。
    let inferred = protocol == DownloadProtocol::Hls
        || resolved.source != naming::NameSource::QueryDisposition;
    Some((resolved.name, inferred))
}

/// 新建下载任务的完整描述（[`DownloadManager::create_task`] 入参）。
///
/// 全字段带默认值，调用方只填关心的字段，后续新增字段不再震荡全部调用点：
///
/// ```
/// use fluxdown_engine::download_manager::NewTaskSpec;
///
/// let spec = NewTaskSpec {
///     url: "https://example.com/file.bin".to_string(),
///     save_dir: "/tmp".to_string(),
///     ..Default::default()
/// };
/// assert!(!spec.start_paused);
/// ```
#[derive(Clone, Default)]
pub struct NewTaskSpec {
    /// 下载 URL（http/https/ftp/magnet/ed2k/…）。
    pub url: String,
    /// 保存目录。
    pub save_dir: String,
    /// 文件名（空 = 探测/URL 推断）。
    pub file_name: String,
    /// 参照文件名（浏览器捕获时浏览器定下的原始名；空 = 无）。`file_name` 是缺类型
    /// 扩展名的显式名时借它的扩展名补全，见 [`naming::complete_extension_offline`]。
    pub name_hint: String,
    /// Explicit Re-download: fetch new bytes even when a verified copy already exists.
    pub fresh_download: bool,
    /// The supplied name was inferred by the capture source, not chosen by the user.
    pub name_is_hint: bool,
    /// Browser navigation metadata; not used as a request header.
    pub browser_source: Option<crate::model::BrowserSource>,
    /// 分段数（<=0 = 自动）。
    pub segments: i32,
    /// 浏览器 cookies（空 = 无）。
    pub cookies: String,
    /// Referrer（空 = 无）。
    pub referrer: String,
    /// 已知文件大小 hint（0 = 未知；-1 = 未知且跳过 probe）。
    pub hint_file_size: i64,
    /// 浏览器识别出的 HLS 播放列表。仅用于单 URL 的 HTTP(S) GET。
    pub hls_hint: bool,
    /// Record a direct HTTP(S) FLV stream, not an ordinary file download.
    pub record_flv: bool,
    /// `.torrent` 文件内容（非空 = 种子任务）。
    pub torrent_file_bytes: Vec<u8>,
    /// 单任务代理（空 = 全局）。
    pub proxy_url: String,
    /// 单任务 User-Agent（空 = 队列/全局）。
    pub user_agent: String,
    /// 目标队列 ID；空 = 内置主队列（[`MAIN_QUEUE_ID`]）。
    pub queue_id: String,
    /// Checksum spec `algo=hexhash`（空 = 跳过校验）。
    pub checksum: String,
    /// 忽略 HTTPS 证书错误（默认 false；仅由用户为当前任务显式启用）。
    pub ignore_tls_errors: bool,
    /// 额外请求头。
    pub extra_headers: std::collections::HashMap<String, String>,
    /// BT 文件预选（空 = 全部文件）。
    pub selected_file_indices: Vec<i32>,
    /// 无人值守创建：跳过一切需要用户介入的二次选择——BT 任务直接按
    /// 「全部文件」落库（**不弹文件选择框**），HLS/DASH 画质与插件 resolve
    /// 变体在 start/resume 时静默取默认值（持久化于 `tasks.unattended`）。
    ///
    /// RSS 订阅这类自动化入口必须置 true——半夜抓到 5 集就弹 5 次对话框是
    /// 不可接受的，而且用户点「取消」后条目已被标记「已下载」，状态就撒谎了。
    /// 外部接管入口（浏览器扩展/脚本/aria2 免打扰路径）由宿主按
    /// 「免打扰跳过二次选择」设置（config `silent_skip_selection`）决定。
    /// 手动新建下载保持 false，用户仍然自己挑文件/画质。
    pub unattended_selection: bool,
    /// Trusted folder import. Requires an enabled rule and unattended BT input.
    pub bt_rule_import: bool,
    /// 自定义 HTTP method（None = GET）。
    pub method: Option<String>,
    /// 捕获的请求体（POST 接管）。
    pub body: Option<crate::request_spec::CapturedRequestBody>,
    /// 音频轨 URL（「视频轨+音频轨」离散下载对）。
    pub audio_url: Option<String>,
    /// 稍后下载：true = 建任务后不启动（paused 入库），待「启动队列」
    /// 按序恢复或用户手动恢复。
    pub start_paused: bool,
    /// 所属任务组 ID（空 = 不属于任何组）。由 [`DownloadManager::create_task_group`]
    /// 传入；`create_task` 落库后调用 [`crate::db::Db::set_task_group`]。
    pub group_id: String,
    /// 二段解析标识（不透明字符串，对应清单条目 `id`/`id@variantId`）。非空但
    /// 未命中 resolver 插件 → fail-closed，任务直接 status=4（不发起下载
    /// `source_url`，绝不把网页 HTML 当直链保存）。
    pub resolver_item: String,
    /// 显式 resolver 绑定（任务组成员：预览时产出清单的插件）。非空 = 只绑定该插件；它当前
    /// 未启用或不带 resolver 时任务 fail-closed（status=4，「解析插件不可用」），绝不回退到
    /// 其它插件。空 = 自动路由：普通任务按 `route_resolver`，带 `resolver_item` 的成员按
    /// `match_multi_resolver`（与预览同一规则）。
    pub resolver_plugin_id: String,
    /// HTTP Basic 认证用户名（空 = 未提供；非空时引擎生成
    /// `Authorization: Basic` 头注入 extra_headers，覆盖同名捕获头）。
    pub http_user: String,
    /// HTTP Basic 认证密码（仅 `http_user` 非空时有意义，允许为空串）。
    pub http_password: String,
    /// 为此网站保存凭据：true 且 `http_user` 非空时按站点键存入
    /// config（[`crate::site_auth::SITE_AUTH_CONFIG_KEY`]），后续同站点
    /// 建任务未显式提供凭据时自动套用。
    pub save_site_auth: bool,
    /// 分类目录路由（外部捕获未替用户选定保存目录时由宿主传入）：建任务按初始名选初始
    /// 目录、完成前按最终文件名复核，`save_dir` 是未命中时的基准目录。BT / eD2K、任务组
    /// 成员与 `out=子目录/名字` 不路由，见 [`crate::category_route`]。
    pub category_route: Option<crate::category_route::CategoryRoute>,
}

/// 单个任务被拒绝创建的原因（逐项拒绝，不影响同批其它任务；也是批量创建
/// 幂等记录的一部分，故可序列化）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CreateRejection {
    /// BT 被用户禁用（magnet / 种子字节 / 解出 BT 地址的 thunder 链接）。
    BtDisabled,
    /// 链接协议在本构建中不可用（eD2K 被编译期剔除）。BT 被编译期剔除时沿用
    /// [`Self::BtDisabled`]（其文案即通用「不支持的链接」）。
    UnsupportedProtocol,
    /// thunder:// 链接解码失败。
    InvalidThunderLink(String),
    /// checksum spec 畸形（未知算法 / 哈希非十六进制 / 长度不符）。
    InvalidChecksum(String),
    /// 请求头无法序列化落库。
    InvalidHeaders(String),
    /// The requested rule policy is disabled or inconsistent with this task.
    InvalidBtRule,
}

/// [`DownloadManager::create_tasks_batch`] 的单项结果（与入参同序）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum BatchItemOutcome {
    /// A newly inserted task.
    Created(String),
    /// An existing active task matched the URL.
    Existing(String),
    /// 该项被拒绝，未创建任务。
    Rejected(CreateRejection),
}

/// 创建流水线「准备」阶段的产物：落库行与发布动作所需的全部内存事实。
pub(super) struct PreparedTask {
    pub(super) task_id: String,
    /// 真实下载地址（thunder 已解码）。
    url: String,
    /// 落库 URL：种子文件任务为 `torrent-file://local` 哨兵。
    db_url: String,
    /// 展示用原始来源（thunder 原链接 / 种子任务的 http 来源）；空 = 无。
    origin_url: String,
    save_dir: String,
    file_name: String,
    manifest_singleton: bool,
    fresh_download: bool,
    name_explicit: bool,
    browser_source: Option<crate::model::BrowserSource>,
    /// hint 稍后下载任务的 URL 推断占位名及其「推断」标记；随创建行一并落库。
    provisional_name: Option<(String, bool)>,
    segments: i32,
    hint_file_size: i64,
    hls_hint: bool,
    record_flv: bool,
    torrent_file_bytes: Vec<u8>,
    proxy_url: String,
    user_agent: String,
    initial_captured_user_agent: bool,
    queue_id: String,
    checksum: String,
    ignore_tls_errors: bool,
    cookies: String,
    referrer: String,
    extra_headers: HashMap<String, String>,
    extra_headers_json: String,
    selected_file_indices: Vec<i32>,
    method: Option<String>,
    body: Option<crate::request_spec::CapturedRequestBody>,
    audio_url: Option<String>,
    start_paused: bool,
    group_id: String,
    resolver_item: String,
    unattended_selection: bool,
    bt_rule_state: String,
    resolver_plugin_id: String,
    /// 多插件同时匹配且站点无确认过的默认插件（见 `plugin::routing`）。
    resolver_choice_pending: bool,
    /// 显式绑定的插件建档时不可用（见 [`DownloadManager::plugin_bind_resolver`]）。
    resolver_fail_closed: bool,
    is_bt: bool,
    /// BT 任务建档时按设置落选片方式（`bt_piece_order` / `bt_first_last_pieces_first`）。
    bt_sequential: bool,
    bt_first_last_pieces_first: bool,
    /// `tasks.category_route` 列值（空串 = 不路由）。
    category_route: String,
    /// `tasks.request_method` 列值（空串 = GET；见 `crate::request_spec::persisted_request_method`）。
    request_method: String,
}

/// 一次创建调用内共享的只读/累积上下文：去重候选与站点凭据库各只读一次。
pub(super) struct CreateBatchContext {
    pub(super) folder_import: bool,
    bt_rule: Result<crate::bt_file_rule::Policy, String>,
    /// 归一化 URL → 活跃任务 ID；`None` = 去重关闭（或本批无可比较 URL）。
    /// 新接受的任务即时并入，批内重复链接因此解析为首项的 ID。
    dedup: Option<HashMap<String, String>>,
    site_auth: SiteAuthSession,
}

impl std::fmt::Display for CreateRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BtDisabled => formatter.write_str(BT_DISABLED_MESSAGE),
            Self::UnsupportedProtocol => formatter.write_str(UNSUPPORTED_PROTOCOL_MESSAGE),
            Self::InvalidThunderLink(reason) => write!(formatter, "invalid thunder link: {reason}"),
            Self::InvalidChecksum(reason) => write!(formatter, "invalid checksum: {reason}"),
            Self::InvalidHeaders(reason) => write!(formatter, "invalid request headers: {reason}"),
            Self::InvalidBtRule => formatter.write_str("invalid BT file selection policy"),
        }
    }
}

impl PreparedTask {
    fn has_resolver(&self) -> bool {
        !self.resolver_plugin_id.is_empty()
    }

    /// fail-closed 建档：`resolver_item` 非空但未命中插件，或显式绑定的插件当前不可用。
    /// 任务直接以 error 落库（显式绑定的插件 ID 仍保留，插件恢复后手动恢复即可解析）。
    fn resolver_unavailable(&self) -> bool {
        self.resolver_fail_closed || (!self.resolver_item.is_empty() && !self.has_resolver())
    }

    /// 稍后下载以 paused(2) 落库；正常创建 pending(0)。
    fn initial_status(&self) -> i32 {
        if self.start_paused { 2 } else { 0 }
    }

    pub(super) fn row(&self) -> NewTaskRow<'_> {
        let (status, error_message) = if self.resolver_unavailable() {
            (4, RESOLVER_UNAVAILABLE_MESSAGE)
        } else {
            (self.initial_status(), "")
        };
        let (file_name, name_inferred) = match &self.provisional_name {
            Some((name, inferred)) => (name.as_str(), *inferred),
            None => (self.file_name.as_str(), false),
        };
        NewTaskRow {
            id: &self.task_id,
            url: &self.db_url,
            file_name,
            name_inferred,
            manifest_singleton: self.manifest_singleton,
            fresh_download: self.fresh_download,
            name_explicit: self.name_explicit,
            browser_source: self.browser_source.as_ref(),
            save_dir: &self.save_dir,
            segments: self.segments,
            status,
            error_message,
            proxy_url: &self.proxy_url,
            queue_id: &self.queue_id,
            checksum: &self.checksum,
            ignore_tls_errors: self.ignore_tls_errors,
            cookies: &self.cookies,
            referrer: &self.referrer,
            extra_headers_json: &self.extra_headers_json,
            origin_url: &self.origin_url,
            audio_url: self
                .audio_url
                .as_deref()
                .filter(|audio| !audio.is_empty())
                .unwrap_or(""),
            resolver_plugin_id: &self.resolver_plugin_id,
            resolver_choice_pending: self.resolver_choice_pending,
            group_id: &self.group_id,
            resolver_item: &self.resolver_item,
            unattended: self.unattended_selection,
            // 无人值守的 BT 任务按「全部文件」落库（三态语义见 `save_bt_selected_files`）。
            bt_rule_state: &self.bt_rule_state,
            bt_selected_files: if self.unattended_selection
                && self.is_bt
                && self.bt_rule_state.is_empty()
            {
                "all"
            } else {
                ""
            },
            category_route: &self.category_route,
            request_method: &self.request_method,
            hls_hint: self.hls_hint,
            record_flv: self.record_flv,
            torrent_file_bytes: &self.torrent_file_bytes,
            bt_sequential: self.bt_sequential,
            bt_first_last_pieces_first: self.bt_first_last_pieces_first,
            ..Default::default()
        }
    }
}

impl CreateBatchContext {
    /// 登记已接受的任务，使同批后续重复项命中它。创建即失败（status=4）
    /// 的任务不属于活跃集合，与逐条创建时 `active_task_urls` 的状态过滤一致。
    pub(super) fn note_accepted(&mut self, task: &PreparedTask) {
        if let Some(active) = self.dedup.as_mut()
            && !task.record_flv
            && !task.resolver_unavailable()
        {
            register_active_url(active, &task.db_url, &task.resolver_item, &task.task_id);
        }
    }
}

/// 同一分享里的不同条目地址相同，条目标识要并进去重键。归一化后的地址不含 `#`，不会混淆。
fn member_dedup_key(url: &str, resolver_item: &str) -> String {
    format!("{}#{resolver_item}", normalize_url_for_dedup(url))
}

/// 条目任务同时登记分享地址本身：直接再贴一次分享链接仍命中既有任务。
fn register_active_url(
    active: &mut HashMap<String, String>,
    url: &str,
    resolver_item: &str,
    task_id: &str,
) {
    active
        .entry(normalize_url_for_dedup(url).to_owned())
        .or_insert_with(|| task_id.to_owned());
    if !resolver_item.is_empty() {
        active
            .entry(member_dedup_key(url, resolver_item))
            .or_insert_with(|| task_id.to_owned());
    }
}

impl DownloadManager {
    /// 创建下载任务，返回新任务 ID（被拒绝或落库失败时 `None`）。
    ///
    /// `spec.start_paused` = 稍后下载：任务以 paused(2) 落库，不占并发、
    /// 不进等待队列，由「启动队列」按序恢复或用户手动恢复；后台元数据
    /// 探测照常进行，UI 能立即显示文件名/大小。
    ///
    /// 与 [`Self::create_tasks_batch`] 共用同一条「准备 → 落库 → 发布」流水线，
    /// 单个创建就是只含一项、无幂等记录的批次，创建事实以 `TaskChanged` 发布。
    pub async fn create_task(&mut self, spec: NewTaskSpec) -> Option<String> {
        self.create_task_with_receipt(spec).await.map(|(id, _)| id)
    }

    /// Return the task ID and whether this request created it.
    pub async fn create_task_with_receipt(&mut self, spec: NewTaskSpec) -> Option<(String, bool)> {
        self.create_single_task(spec, false, None).await
    }

    pub(super) async fn create_single_task(
        &mut self,
        spec: NewTaskSpec,
        manifest_singleton: bool,
        feed: Option<&crate::rss::RssDownloadPlan>,
    ) -> Option<(String, bool)> {
        match self
            .create_tasks_inner(
                None,
                vec![spec],
                CreationAnnounce::Single,
                manifest_singleton,
                feed,
            )
            .await
        {
            Ok(outcomes) => match outcomes.into_iter().next() {
                Some(BatchItemOutcome::Created(task_id)) => Some((task_id, true)),
                Some(BatchItemOutcome::Existing(task_id)) => Some((task_id, false)),
                Some(BatchItemOutcome::Rejected(reason)) => {
                    log_info!("[manager] task creation rejected: {}", reason);
                    None
                }
                None => None,
            },
            Err(error) => {
                crate::logger::report_error("download-manager", "create task", &error);
                None
            }
        }
    }

    /// 批量创建任务（幂等）。返回与 `specs` 同序的逐项结果；逐项拒绝（thunder
    /// 解码失败 / BT 被禁用 / checksum 畸形…）不影响同批其它项。
    ///
    /// - 同一 `batch_id` 已提交过 → 原样返回首次结果，不创建任何任务；
    ///   客户端可对状态不明的批次原样重发。
    /// - 全部任务行与幂等记录在**一个事务**内落库；失败整体回滚并返回 `Err`。
    /// - 去重候选与站点凭据库每批只读一次；`dedup_same_url` 开启时批内重复
    ///   链接解析为首项的任务 ID（与逐条创建的结果一致）。
    /// - 先发一条 [`EngineEvent::TasksChanged`]（整批创建事实），随后才逐项
    ///   发 webhook / 解析失败进度 / 探测 / 入队；队列位置广播仍由脏标记合并。
    pub async fn create_tasks_batch(
        &mut self,
        batch_id: &str,
        specs: Vec<NewTaskSpec>,
    ) -> Result<Vec<BatchItemOutcome>, DbError> {
        if specs.is_empty() {
            return Ok(Vec::new());
        }
        self.create_tasks_inner(Some(batch_id), specs, CreationAnnounce::Batch, false, None)
            .await
    }

    /// 单个 / 批量创建的唯一实现：读上下文 → 逐项准备 → 单事务落库 → 发布。
    async fn create_tasks_inner(
        &mut self,
        batch_id: Option<&str>,
        specs: Vec<NewTaskSpec>,
        announce: CreationAnnounce,
        manifest_singleton: bool,
        feed: Option<&crate::rss::RssDownloadPlan>,
    ) -> Result<Vec<BatchItemOutcome>, DbError> {
        if let Some(batch_id) = batch_id
            && let Some(stored) = self.db.load_create_batch_results(batch_id).await?
        {
            log_info!(
                "[manager] create batch {} already committed — replaying stored results",
                batch_id
            );
            return serde_json::from_str(&stored).map_err(|error| {
                DbError::InvalidConfig(format!("stored task create batch {batch_id}: {error}"))
            });
        }

        // (a) 准备：纯内存判定，不触库（上下文只读一次）。
        let mut context = self.begin_create_context(&specs).await?;
        let mut outcomes = Vec::with_capacity(specs.len());
        let mut prepared: Vec<PreparedTask> = Vec::with_capacity(specs.len());
        for spec in specs {
            if batch_id.is_some() && spec.record_flv {
                outcomes.push(BatchItemOutcome::Rejected(
                    CreateRejection::UnsupportedProtocol,
                ));
                continue;
            }
            match self
                .prepare_new_task(spec, &mut context, manifest_singleton)
                .await
            {
                PrepareOutcome::Ready(task) => {
                    context.note_accepted(&task);
                    outcomes.push(BatchItemOutcome::Created(task.task_id.clone()));
                    prepared.push(*task);
                }
                PrepareOutcome::Deduped(existing_id) => {
                    outcomes.push(BatchItemOutcome::Existing(existing_id));
                }
                PrepareOutcome::Rejected(reason) => {
                    outcomes.push(BatchItemOutcome::Rejected(reason));
                }
            }
        }
        self.flush_site_auth(&mut context.site_auth).await;

        // (b) 落库：全部行 + 幂等记录同事务。没有新行且无需记录时不开事务。
        let tasks = if prepared.is_empty() && batch_id.is_none() {
            Vec::new()
        } else {
            let results = match batch_id {
                Some(_) => Some(serde_json::to_string(&outcomes).map_err(|error| {
                    DbError::InvalidConfig(format!("serialize task create outcomes: {error}"))
                })?),
                None => None,
            };
            let rows: Vec<NewTaskRow<'_>> = prepared.iter().map(PreparedTask::row).collect();
            let record = batch_id
                .zip(results.as_deref())
                .map(|(batch_id, results)| CreateBatchRecord { batch_id, results });
            let receipt = if let (Some(plan), Some(task)) = (feed, prepared.first()) {
                let source = self
                    .rss
                    .source(&plan.source_id)
                    .ok_or_else(|| DbError::InvalidConfig("subscription removed".into()))?;
                Some(crate::db::import_receipt::SubscriptionReceipt {
                    task: &task.task_id,
                    source,
                    item: (&plan.source_id, &plan.guid),
                    url: &plan.url,
                    login: None,
                })
            } else {
                None
            };
            self.db
                .insert_with_drop_receipt(&rows, record, None, receipt)
                .await?
        };

        // (c) 发布。
        self.publish_created_tasks(prepared, tasks, announce).await;
        Ok(outcomes)
    }

    /// 读取本次创建调用的共享上下文。去重开关与活跃 URL 集合各至多读一次，
    /// 且仅当存在可比较 URL（非种子上传、URL 非空）时才读。
    pub(super) async fn begin_create_context(
        &self,
        specs: &[NewTaskSpec],
    ) -> Result<CreateBatchContext, DbError> {
        let comparable = specs.iter().any(|spec| {
            !spec.fresh_download && spec.torrent_file_bytes.is_empty() && !spec.url.is_empty()
        });
        let dedup = if comparable
            && self.db.get_config("dedup_same_url").await?.as_deref() == Some("true")
        {
            let candidates = self.db.active_task_urls().await?;
            let mut active = HashMap::with_capacity(candidates.len());
            for (task_id, url, resolver_item) in candidates {
                register_active_url(&mut active, &url, &resolver_item, &task_id);
            }
            Some(active)
        } else {
            None
        };
        let bt_rule = if specs.iter().any(|s| {
            s.bt_rule_import
                || (self.selector.supports_bt_file_rules()
                    && !s.unattended_selection
                    && s.selected_file_indices.is_empty()
                    && (!s.torrent_file_bytes.is_empty()
                        || is_magnet(&s.url)
                        || crate::thunder::is_thunder_url(&s.url)))
        }) {
            super::bt_rules::current_policy(&self.db).await?
        } else {
            Ok(crate::bt_file_rule::Policy::default())
        };
        Ok(CreateBatchContext {
            folder_import: false,
            bt_rule,
            dedup,
            site_auth: SiteAuthSession::default(),
        })
    }

    /// 「准备」阶段：把一份 [`NewTaskSpec`] 变成可落库/可发布的 [`PreparedTask`]，
    /// 或判定为去重命中 / 被拒绝。除站点凭据库首次读取与 resolver 插件匹配外
    /// 不做任何 I/O。
    pub(super) async fn prepare_new_task(
        &self,
        spec: NewTaskSpec,
        context: &mut CreateBatchContext,
        manifest_singleton: bool,
    ) -> PrepareOutcome {
        let NewTaskSpec {
            mut url,
            save_dir,
            file_name,
            name_hint,
            fresh_download,
            name_is_hint,
            browser_source,
            segments,
            cookies,
            referrer,
            hint_file_size,
            hls_hint,
            record_flv,
            torrent_file_bytes,
            proxy_url,
            user_agent,
            queue_id,
            checksum,
            ignore_tls_errors,
            mut extra_headers,
            selected_file_indices,
            unattended_selection,
            bt_rule_import,
            method,
            body,
            audio_url,
            start_paused,
            group_id,
            resolver_item,
            resolver_plugin_id: explicit_resolver,
            http_user,
            http_password,
            save_site_auth,
            category_route,
        } = spec;
        if record_flv {
            super::normalize_task_url_scheme(&mut url);
        }
        if record_flv
            && (!reqwest::Url::parse(&url).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
                || url.chars().any(char::is_whitespace)
                || method
                    .as_deref()
                    .is_some_and(|m| !m.eq_ignore_ascii_case("GET"))
                || body.is_some()
                || audio_url.is_some()
                || hls_hint
                || !torrent_file_bytes.is_empty()
                || !checksum.is_empty()
                || !explicit_resolver.is_empty()
                || !resolver_item.is_empty()
                || !selected_file_indices.is_empty()
                || !group_id.is_empty()
                || browser_source.is_some()
                || unattended_selection
                || extra_headers
                    .keys()
                    .any(|k| k.eq_ignore_ascii_case("range") || k.eq_ignore_ascii_case("if-range")))
        {
            return PrepareOutcome::Rejected(CreateRejection::UnsupportedProtocol);
        }
        let fresh_download = fresh_download || record_flv;
        let name_explicit = !name_is_hint && !file_name.trim().is_empty() && group_id.is_empty();
        // thunder:// 是迅雷专有的 base64 封装协议，真实下载地址被包裹在
        // `AA`…`ZZ` 之间。先于站点鉴权匹配和协议判定解出真实地址，后续
        // 全部按解出的真实协议处理；显示仍用原始 thunder 链接（写入
        // origin_url）方便用户核对来源。解码失败直接拒绝建任务。
        let thunder_origin_url = if crate::thunder::is_thunder_url(&url) {
            match crate::thunder::decode_thunder_url(&url) {
                Ok(decoded) => Some(std::mem::replace(&mut url, decoded)),
                Err(e) => {
                    log_info!("[manager] thunder link decode failed: {}", e);
                    return PrepareOutcome::Rejected(CreateRejection::InvalidThunderLink(
                        e.to_string(),
                    ));
                }
            }
        } else {
            None
        };
        if crate::url_kind::remote_url(&url) && !context.folder_import {
            return PrepareOutcome::Rejected(CreateRejection::UnsupportedProtocol);
        }
        // BT 禁用门禁：BT 被用户显式禁用时，拒绝创建 magnet 链接或种子文件任务。
        // 调用方（daemon）可用 `rejects_new_bt_task` 预检；这里是兜底，
        // 保证绕过预检的调用方也不会落库。
        if self.rejects_new_bt_task(&url, &torrent_file_bytes) {
            log_info!(
                "[manager] BitTorrent download rejected: {}",
                BT_DISABLED_MESSAGE
            );
            return PrepareOutcome::Rejected(CreateRejection::BtDisabled);
        }
        // 无 eD2K 后端（编译期剔除）：ed2k:// 链接同样明确拒绝，不落库。
        #[cfg(not(feature = "ed2k"))]
        if is_ed2k_url(&url) {
            log_info!(
                "[manager] ed2k download rejected: {}",
                UNSUPPORTED_PROTOCOL_MESSAGE
            );
            return PrepareOutcome::Rejected(CreateRejection::UnsupportedProtocol);
        }
        let is_bt = is_magnet(&url) || !torrent_file_bytes.is_empty();
        let source = if bt_rule_import {
            if !is_bt
                || !unattended_selection
                || thunder_origin_url.is_some()
                || !selected_file_indices.is_empty()
            {
                return PrepareOutcome::Rejected(CreateRejection::InvalidBtRule);
            }
            Some(super::bt_rules::Source::FolderImport)
        } else if is_bt
            && !unattended_selection
            && selected_file_indices.is_empty()
            && self.selector.supports_bt_file_rules()
        {
            Some(super::bt_rules::Source::Interactive)
        } else {
            None
        };
        let policy = if let Some(source) = source {
            let Ok(config) = &context.bt_rule else {
                return PrepareOutcome::Rejected(CreateRejection::InvalidBtRule);
            };
            super::bt_rules::select_policy(config, source)
        } else {
            None
        };
        if bt_rule_import && policy.is_none() {
            return PrepareOutcome::Rejected(CreateRejection::InvalidBtRule);
        }
        // URL 去重（config `dedup_same_url`，默认关闭）：种子上传没有真实 URL 可比较。
        if !fresh_download
            && torrent_file_bytes.is_empty()
            && !url.is_empty()
            && let Some(active) = &context.dedup
            && let Some(existing_id) = if resolver_item.is_empty() {
                active.get(normalize_url_for_dedup(&url))
            } else {
                active.get(&member_dedup_key(&url, &resolver_item))
            }
        {
            log_info!(
                "[manager] create_task: URL already active as task {} — dedup_same_url returns existing task instead of creating a duplicate",
                existing_id
            );
            return PrepareOutcome::Deduped(existing_id.clone());
        }
        // BUG-CHECKSUM-PREFIX：畸形 checksum spec（未知算法 / 哈希非十六进制 /
        // 长度不符）此前要等一次完整下载结束后 verify_checksum 才报错。提前
        // 到任务创建入口校验，用户能立即得到反馈而不是白等一次下载。
        if !checksum.is_empty()
            && let Err(e) = crate::downloader::normalize_checksum_spec(&checksum)
        {
            log_info!(
                "[manager] invalid checksum spec rejected at task creation: {}",
                e
            );
            return PrepareOutcome::Rejected(CreateRejection::InvalidChecksum(e.to_string()));
        }
        // HTTP Basic 认证：显式凭据 → 生成 Authorization 头
        // （覆盖捕获到的同名头）并按需保存到站点凭据库；未显式提供且头中
        // 无 Authorization → 自动套用该站点已保存的凭据。注入发生在请求
        // 上下文持久化之前，resume / probe 全链路自动携带。
        if !context.folder_import {
            self.apply_site_auth(
                &mut context.site_auth,
                &url,
                &mut extra_headers,
                &http_user,
                &http_password,
                save_site_auth,
            )
            .await;
        }
        // 单任务 UA 也属于请求身份。将显式覆盖值并入已持久化请求头，使暂停、
        // 进程重启后的 resume 与首次请求一致；调用方已捕获的 User-Agent 优先。
        let initial_captured_user_agent =
            crate::http_request::snapshot_task_user_agent(&mut extra_headers, &user_agent);
        // resolver 可能整表替换请求头。客户端默认 UA 与恢复时一样取基础快照。
        let user_agent = crate::http_request::selected_user_agent(&extra_headers)
            .filter(|captured| *captured != user_agent)
            .map_or(user_agent, str::to_owned);
        // 任务必属队列：未指定时归入内置主队列（'' 不再是有效归属，统一
        // 覆盖旧客户端信号 / aria2 / REST / CLI 等所有创建入口）。
        let queue_id = if queue_id.is_empty() {
            MAIN_QUEUE_ID.to_string()
        } else {
            queue_id
        };
        // ED2K 链接自带文件名/大小/root hash：调用方未显式给名时从链接回填，
        // 并把 hint_file_size 设为链接声明的大小（run_ed2k_download 以链接为准）。
        #[cfg(feature = "ed2k")]
        let (file_name, hint_file_size) = if is_ed2k_url(&url) {
            match crate::ed2k::link::parse_ed2k_link(&url) {
                Ok(link) => {
                    let name = if file_name.trim().is_empty() {
                        link.file_name.clone()
                    } else {
                        file_name
                    };
                    (name, link.total_bytes as i64)
                }
                Err(_) => (file_name, hint_file_size),
            }
        } else {
            (file_name, hint_file_size)
        };
        // aria2 `out` / REST / 新建对话框 `out=` 允许 `子目录/文件名`（相对 save_dir）。
        // 下载器只把 file_name 当单个组件清洗（防穿越），子目录必须在落库前并入
        // save_dir，否则会被压平成 `子目录_文件名`（#716）。BT 的名字另有语义，不拆。
        let Ok(bt_rule_state) = super::bt_rules::new_state(policy, bt_rule_import) else {
            return PrepareOutcome::Rejected(CreateRejection::InvalidBtRule);
        };
        let (save_dir, file_name, has_subdir) = if is_bt {
            (save_dir, file_name, false)
        } else {
            let (split_dir, file_name) = split_relative_file_name(&save_dir, &file_name);
            let has_subdir = split_dir != save_dir;
            // 显式名（用户改名 / `out=`）缺类型扩展名：先用无需联网的确定性参照补全，
            // 建任务即定名——列表、「文件已存在」询问与下载中都显示带扩展名的名字，
            // hint 任务（一次性 URL，启动期不探测）也不必等到完成期。
            let file_name = if record_flv {
                let name = file_name.trim();
                if name.is_empty() {
                    "live.flv".to_owned()
                } else if name
                    .rsplit('.')
                    .next()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("flv"))
                    && name.contains('.')
                {
                    file_name
                } else {
                    format!("{name}.flv")
                }
            } else {
                naming::complete_extension_offline(&file_name, &name_hint, &url)
                    .unwrap_or(file_name)
            };
            (split_dir, file_name, has_subdir)
        };
        // When segments <= 0 ("auto"), store 0 in DB and let the downloader
        // dynamically calculate the optimal count after probing file size,
        // CPU cores, and bandwidth.
        let segments = if record_flv { 1 } else { segments.max(0) };

        // Determine the URL to store in DB.  For .torrent file tasks, use a
        // sentinel URL since the actual content is in torrent_file_bytes.
        let db_url = if !torrent_file_bytes.is_empty() {
            "torrent-file://local".to_string()
        } else {
            url.clone()
        };
        // 展示用原始来源：thunder 原链接优先；其次是被哨兵替换掉的 http(s) 来源。
        let origin_url = if let Some(origin) = thunder_origin_url {
            origin
        } else if db_url != url && (url.starts_with("http://") || url.starts_with("https://")) {
            url.clone()
        } else {
            String::new()
        };
        let extra_headers_json = if extra_headers.is_empty() {
            String::new()
        } else {
            match serde_json::to_string(&extra_headers) {
                Ok(json) => json,
                Err(error) => {
                    return PrepareOutcome::Rejected(CreateRejection::InvalidHeaders(
                        error.to_string(),
                    ));
                }
            }
        };
        let (resolver_plugin_id, choice_pending, resolver_fail_closed) =
            if record_flv || context.folder_import {
                (String::new(), false, false)
            } else {
                self.plugin_bind_resolver(&url, &explicit_resolver, &group_id, &resolver_item)
                    .await
            };
        // 二段解析任务（resolver_item 非空）不进入多插件选择：组成员由预览同款规则 / 显式
        // 绑定定案，RSS 条目沿用 `route_resolver` 的首选。
        let resolver_choice_pending = choice_pending && resolver_item.is_empty();
        // 捕获的类型只描述原请求；解析器的输出、POST 和独立轨对各有自己的协议。
        let hls_hint = hls_hint
            && (db_url.starts_with("https://") || db_url.starts_with("http://"))
            && method
                .as_deref()
                .is_none_or(|m| m.eq_ignore_ascii_case("GET"))
            && body.is_none()
            && audio_url.is_none()
            && resolver_plugin_id.is_empty()
            && !resolver_choice_pending
            && !crate::url_kind::is_dash_url(&db_url);
        let protocol = DownloadProtocol::for_source(&db_url, audio_url.is_some(), hls_hint);
        let hint_file_size = if record_flv {
            -1
        } else if protocol == DownloadProtocol::Hls {
            0
        } else {
            hint_file_size
        };
        // 稍后下载时将占位名随任务一并写入，恢复后仍可区分用户定名。
        let provisional_name = if start_paused
            && !record_flv
            && resolver_plugin_id.is_empty()
            && resolver_item.is_empty()
            && !is_bt
            && defer_meta_probe(protocol, hint_file_size)
        {
            provisional_name(&db_url, &file_name, protocol)
        } else {
            None
        };
        // 分类目录路由：按初始名选初始目录（常见情形直接写进分类目录，完成时零移动），
        // 开始写盘前与完成前再按更确定的名字复核。BT 仅保留授权，首次完成后
        // 恰好一个选中文件时经 BT 存储迁移归档；eD2K、组成员与 out 子路径不路由。
        // 解析插件只看显式名；HLS / DASH 按成品 `.mp4` 预判。
        let routable = !is_ed2k_url(&url) && group_id.is_empty() && !has_subdir;
        let (save_dir, category_route) = match category_route.filter(|_| routable) {
            None => (save_dir, String::new()),
            Some(mut route) => {
                let link = if resolver_plugin_id.is_empty() {
                    url.as_str()
                } else {
                    ""
                };
                let known = match &provisional_name {
                    Some((name, _)) if file_name.is_empty() => name.as_str(),
                    _ => file_name.as_str(),
                };
                let output = crate::category_route::output_name(known, link, hls_hint);
                let initial = (!is_bt)
                    .then(|| {
                        route
                            .save_dir_for(
                                output.as_deref().unwrap_or(known),
                                link,
                                crate::category_route::source_address(&origin_url, &db_url),
                            )
                            .map(str::to_owned)
                    })
                    .flatten();
                route.base_dir = save_dir;
                let column = match route.to_column() {
                    Ok(column) => column,
                    Err(error) => {
                        crate::logger::report_warning(
                            "download-manager",
                            "encode category route",
                            &error,
                        );
                        String::new()
                    }
                };
                (initial.unwrap_or(route.base_dir), column)
            }
        };
        let request_method = crate::request_spec::persisted_request_method(method.as_deref());
        PrepareOutcome::Ready(Box::new(PreparedTask {
            task_id: Uuid::now_v7().to_string(),
            url,
            db_url,
            origin_url,
            save_dir,
            file_name,
            manifest_singleton,
            fresh_download,
            name_explicit,
            browser_source,
            provisional_name,
            segments,
            hint_file_size,
            hls_hint,
            record_flv,
            torrent_file_bytes,
            proxy_url,
            user_agent,
            initial_captured_user_agent,
            queue_id,
            checksum,
            ignore_tls_errors,
            cookies,
            referrer,
            extra_headers,
            extra_headers_json,
            selected_file_indices,
            method,
            body,
            audio_url,
            start_paused,
            group_id,
            resolver_item,
            unattended_selection,
            bt_rule_state,
            resolver_plugin_id,
            resolver_choice_pending,
            resolver_fail_closed,
            is_bt,
            bt_sequential: is_bt && self.bt_config.sequential,
            bt_first_last_pieces_first: is_bt && self.bt_config.first_last_pieces_first,
            category_route,
            request_method,
        }))
    }

    /// 「发布」阶段。创建事实先于所有进度帧——尚未 spawn/probe，完整事实必定
    /// 先于任何进度帧；不用完成后再读库补发，也就不会把已完成任务退回 pending。
    /// 建组/裂变仍在尾部统一快照（`suppress_bulk_broadcasts`）。
    pub(super) async fn publish_created_tasks(
        &mut self,
        prepared: Vec<PreparedTask>,
        tasks: Vec<TaskInfo>,
        announce: CreationAnnounce,
    ) {
        match announce {
            CreationAnnounce::Single => {
                if !self.suppress_bulk_broadcasts {
                    for task in tasks {
                        self.sink.emit(EngineEvent::TaskChanged(Box::new(task)));
                    }
                }
            }
            CreationAnnounce::Batch => {
                if !tasks.is_empty() {
                    self.sink.emit(EngineEvent::TasksChanged(tasks));
                }
            }
        }
        for task in prepared {
            self.publish_created_task(task).await;
        }
    }

    /// 单个已落库任务的后续发布：webhook、解析失败进度、稍后下载探测、入队。
    async fn publish_created_task(&mut self, task: PreparedTask) {
        let has_resolver = task.has_resolver();
        let resolver_unavailable = task.resolver_unavailable();
        let initial_status = task.initial_status();
        let PreparedTask {
            task_id,
            url,
            db_url,
            save_dir,
            file_name,
            provisional_name,
            segments,
            hint_file_size,
            hls_hint,
            record_flv,
            torrent_file_bytes,
            proxy_url,
            user_agent,
            initial_captured_user_agent,
            queue_id,
            checksum,
            ignore_tls_errors,
            cookies,
            referrer,
            extra_headers,
            selected_file_indices,
            method,
            body,
            audio_url,
            start_paused,
            resolver_item,
            resolver_plugin_id,
            is_bt,
            request_method,
            ..
        } = task;
        if !request_method.is_empty() {
            self.replayable_requests.insert(
                task_id.clone(),
                ReplayableRequest {
                    method: request_method,
                    body: body.clone(),
                },
            );
        }

        // Webhook：task.created（落库成功后，早于任何早退分支；`url` 用真实
        // 来源而非 torrent-file:// 哨兵）。
        let created_event = self.webhook_task_event(
            crate::model::WebhookEventKind::TaskCreated,
            crate::model::WebhookTask {
                id: task_id.clone(),
                file_name: file_name.clone(),
                url,
                save_dir: save_dir.clone(),
                total_bytes: hint_file_size,
                status: initial_status,
                error_message: String::new(),
            },
            &queue_id,
        );
        self.emit_task_event(created_event);

        // fail-closed：resolver_item 非空但未命中插件（或 plugins feature 关，
        // has_resolver 恒空）→ 任务已以 error 落库，绝不发起对 source_url 的下载
        // （那会把网页 HTML/分享页当直链保存）。
        if resolver_unavailable {
            self.sink.emit(EngineEvent::TaskProgress {
                task_id,
                status: 4,
                downloaded_bytes: 0,
                total_bytes: 0,
                speed: 0,
                file_name,
                save_dir,
                url: db_url,
                error_message: RESOLVER_UNAVAILABLE_MESSAGE.to_string(),
                upload_speed_bps: 0,
                uploaded_bytes: 0,
                seeding_status: 0,
                seeding_message: String::new(),
                seeding_time_secs: 0,
            });
            return;
        }
        if start_paused {
            if record_flv {
                return;
            }
            // 稍后下载：不启动、不排队。后台 probe 让 UI 尽快拿到文件名/
            // 大小；带 resolver（探测原始页面 URL 无意义）或 BT（无 HTTP
            // 元数据可探）任务跳过，语义与排队/直启分支一致。
            let protocol = DownloadProtocol::for_source(&db_url, audio_url.is_some(), hls_hint);
            if !has_resolver && !is_bt && defer_meta_probe(protocol, hint_file_size) {
                // 占位名已随创建行落库，这里只通知宿主刷新显示。
                if let Some((name, _)) = provisional_name {
                    self.sink.emit(EngineEvent::TaskMetaProbed {
                        task_id,
                        file_name: name,
                        total_bytes: 0,
                    });
                }
            } else if !has_resolver
                && !is_bt
                && self.probes_outstanding.load(Ordering::Relaxed) < META_PROBE_WINDOW
            {
                self.proxy_config.warm_system_proxy(&proxy_url).await;
                let egress = self.task_http_context(
                    (&db_url, protocol, None),
                    &proxy_url,
                    &user_agent,
                    &queue_id,
                    ignore_tls_errors,
                    None,
                );
                let egress = match egress {
                    Ok(egress) => egress,
                    Err(error) => {
                        crate::logger::report_warning(
                            "download-manager",
                            "metadata probe egress",
                            &error,
                        );
                        return;
                    }
                };
                let mut probe_spec = crate::request_spec::RequestSpec::from_captured(
                    method.as_deref(),
                    cookies,
                    referrer,
                    extra_headers,
                    body,
                );
                probe_spec.egress = egress.router.clone();
                probe_spec.site_request_headers = self.site_request_headers.clone();
                probe_spec.explicit_user_agent = !user_agent.trim().is_empty();
                probe_spec.initial_captured_user_agent = initial_captured_user_agent;
                if probe_spec.initial_captured_user_agent {
                    probe_spec.initial_capture_fallback_ua =
                        Some(self.resolved_task_ua("", &queue_id).to_owned());
                }
                if !probe_spec.explicit_user_agent {
                    probe_spec.site_user_agent_rules = self.site_user_agent_rules.clone();
                }
                let (probe_client, probe_proxy) = (egress.client, egress.proxy);
                let (interceptor, task_ctx, run_meta) = self
                    .meta_probe_extras(
                        &task_id,
                        &db_url,
                        &file_name,
                        &save_dir,
                        &proxy_url,
                        ignore_tls_errors,
                        &user_agent,
                        &queue_id,
                    )
                    .await;
                self.spawn_meta_probe(
                    task_id,
                    db_url,
                    file_name,
                    probe_spec,
                    probe_client,
                    probe_proxy,
                    interceptor,
                    task_ctx,
                    run_meta,
                );
            }
            return;
        }

        let queued = QueuedTask {
            task_id,
            url: db_url.clone(),
            save_dir,
            file_name,
            segments,
            is_resume: false,
            cookies,
            referrer,
            hint_file_size,
            hls_hint,
            record_flv,
            torrent_file_bytes,
            proxy_url,
            user_agent,
            initial_captured_user_agent,
            queue_id,
            checksum,
            ignore_tls_errors,
            extra_headers,
            selected_file_indices,
            method,
            body,
            audio_url,
            resolver_plugin_id,
            resolved: false,
            range_supported: false,
            resolver_item,
            source_url: db_url,
            resolver_patch: None,
        };
        self.enqueue_persisted_task(queued, has_resolver).await;
    }

    // 等待调度期间只展示本地推断的占位名。
    pub(super) async fn fill_provisional_name(
        &self,
        task_id: &str,
        url: &str,
        file_name: &str,
        protocol: DownloadProtocol,
    ) {
        let Some((name, inferred)) = provisional_name(url, file_name, protocol) else {
            return;
        };
        if let Err(error) = self
            .db
            .update_task_file_name(task_id, &name, inferred)
            .await
        {
            crate::logger::report_error(
                "download-manager",
                "persist provisional task name",
                &error,
            );
            return;
        }
        self.sink.emit(EngineEvent::TaskMetaProbed {
            task_id: task_id.to_owned(),
            file_name: name,
            total_bytes: 0,
        });
    }

    pub(super) fn output_name_reserved(&self, save_dir: &str, name: &str) -> bool {
        lock_reserved(&self.reserved_temp_paths).contains(&download_temp_path(save_dir, name))
    }
}
