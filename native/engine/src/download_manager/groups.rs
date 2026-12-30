//! 任务组：创建、清单裂变与组级操作。

use super::DownloadManager;
#[cfg(feature = "plugins")]
use super::FISSION_AUTO_START_MAX_TOTAL_BYTES;
#[cfg(feature = "plugins")]
use super::QueuedTask;
use super::create::NewTaskSpec;
use super::group_dirs;
#[cfg(feature = "plugins")]
use super::resolve::manifest_item_resolver_token;
use crate::events::EngineEvent;
use crate::logger::log_info;
#[cfg(feature = "plugins")]
use crate::model::TaskInfo;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::PathBuf;
use uuid::Uuid;

/// [`DownloadManager::create_task_group`] 的单个组成员条目（清单条目的引擎侧
/// 投影；`resolver_item` 拼接规则见设计文档 D5/§7.2，由调用方按
/// `<itemId>` / `<itemId>@<variantId>` 固定规则拼接；或调用方直接给出的成员直链）。
#[derive(Clone, Default)]
pub struct GroupItemSpec {
    /// 二段解析标识（不透明字符串）；成员直链时为空。
    pub resolver_item: String,
    /// 成员直链：非空 = 直接下载该地址（不经插件二段解析、不绑定插件、无人值守）；
    /// 空 = 组来源地址 + `resolver_item`。
    pub url: String,
    /// 只给本成员的额外请求头；与组级 `extra_headers` 同名（不分大小写）时以本值为准。
    pub extra_headers: std::collections::HashMap<String, String>,
    /// 文件名。
    pub file_name: String,
    /// 相对组根目录的子路径（空 = 组根）。
    pub rel_path: String,
    /// 已知大小（字节，0 = 未知），透传为 [`NewTaskSpec::hint_file_size`]。
    pub size: i64,
}

/// [`DownloadManager::create_task_group`] 的建组请求（B3 契约）。
#[derive(Clone, Default)]
pub struct CreateGroupSpec {
    /// 原始分享/清单链接（组行 `source_url`，展示/复制用）。
    pub source_url: String,
    /// 组名（`task_groups.name`；仅用于显示，不参与目录）。成员共享公共目录时由引擎改用
    /// 该目录名。
    pub group_name: String,
    /// 基础保存目录；组根 = 本目录 + 成员公共目录，成员按去掉公共目录后的 `rel_path` 落在其下。
    pub base_save_dir: String,
    pub queue_id: String,
    pub segments: i32,
    pub cookies: String,
    pub referrer: String,
    pub user_agent: String,
    pub proxy_url: String,
    pub extra_headers: std::collections::HashMap<String, String>,
    pub ignore_tls_errors: bool,
    /// 稍后下载：透传给每个成员的 [`NewTaskSpec::start_paused`]。
    pub start_paused: bool,
    /// Display-only browser provenance shared by all selected members.
    pub browser_source: Option<crate::model::BrowserSource>,
    pub items: Vec<GroupItemSpec>,
    /// 预览时产出清单的插件 identity（`ResolvePreviewOutcome::plugin_id`），逐成员透传为
    /// [`NewTaskSpec::resolver_plugin_id`]。空 = 旧客户端，成员按预览同款规则
    /// （`match_multi_resolver`）选插件。
    pub resolver_plugin_id: String,
    /// Shared source metadata for archive routing of the group as a whole.
    pub archive_metadata: Option<crate::model::ArchiveMetadata>,
    /// Optional caller-authorized category routing.
    pub category_route: Option<crate::category_route::CategoryRoute>,
}

/// [`DownloadManager::create_task_group`] 的结果：单条目不成组，直接建普通任务。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupCreation {
    /// 多条目：新组 ID 与成员任务 ID（与清单同序；某条目落库失败时为 `None`）。
    Group {
        group_id: String,
        task_ids: Vec<Option<String>>,
    },
    /// 单条目：新任务 ID（不建组行）。
    Task(String),
}

/// 清单 item 的相对子目录拼进 `base`（`rel_path` 空 = 根，落盘目标不变）。
#[cfg(feature = "plugins")]
pub(super) fn join_manifest_path(base: &str, rel_path: &str) -> String {
    if rel_path.is_empty() {
        base.to_string()
    } else {
        PathBuf::from(base)
            .join(rel_path)
            .to_string_lossy()
            .into_owned()
    }
}

/// 把插件清单条目转换为宿主可展示的 [`crate::model::ManifestItemInfo`]
/// （[`DownloadManager::begin_resolve_preview`] 用）。
#[cfg(feature = "plugins")]
pub(super) fn manifest_item_to_info(
    item: crate::plugin::ManifestItem,
) -> crate::model::ManifestItemInfo {
    crate::model::ManifestItemInfo {
        id: item.id,
        name: item.name,
        path: item.path,
        size: item.size.unwrap_or(0).max(0),
        variants: item
            .variants
            .into_iter()
            .map(|v| crate::model::ManifestVariantInfo {
                id: v.id,
                label: v.label,
                size: v.size.unwrap_or(0).max(0),
            })
            .collect(),
    }
}

impl GroupItemSpec {
    /// 成员直链：不经插件二段解析。
    fn is_direct(&self) -> bool {
        !self.url.is_empty()
    }

    /// 成员下载地址：直链优先，否则组来源地址（交插件按 `resolver_item` 解析）。
    fn member_url(&self, spec: &CreateGroupSpec) -> String {
        if self.is_direct() {
            self.url.clone()
        } else {
            spec.source_url.clone()
        }
    }

    /// 组级请求头叠加本成员请求头（同名不分大小写，以成员为准）。
    fn member_headers(&self, spec: &CreateGroupSpec) -> std::collections::HashMap<String, String> {
        let mut headers = spec.extra_headers.clone();
        if self.extra_headers.is_empty() {
            return headers;
        }
        headers.retain(|name, _| {
            !self
                .extra_headers
                .keys()
                .any(|own| own.eq_ignore_ascii_case(name))
        });
        headers.extend(
            self.extra_headers
                .iter()
                .map(|(name, value)| (name.clone(), value.clone())),
        );
        headers
    }
}

impl GroupCreation {
    /// 新组 ID；单条目建普通任务时为 `None`。
    pub fn group_id(&self) -> Option<&str> {
        match self {
            Self::Group { group_id, .. } => Some(group_id),
            Self::Task(_) => None,
        }
    }

    /// 新任务 ID；建组时为 `None`。
    pub fn task_id(&self) -> Option<&str> {
        match self {
            Self::Group { .. } => None,
            Self::Task(id) => Some(id),
        }
    }

    /// 建组时的成员任务 ID（与清单同序）；单条目时为空。
    pub fn member_task_ids(&self) -> &[Option<String>] {
        match self {
            Self::Group { task_ids, .. } => task_ids,
            Self::Task(_) => &[],
        }
    }
}

impl DownloadManager {
    /// 清单展开中途出错：任务已让出登记，仍停在「准备中」，要记为失败才能重试。
    #[cfg(feature = "plugins")]
    async fn fail_manifest(&mut self, task: &TaskInfo, message: String) {
        self.fail_start(&task.task_id, message, &task.queue_id, false)
            .await;
        self.drain_queue().await;
    }

    /// resolve 结果携带 [`crate::plugin::ResolveManifest`] 时的裂变分派（外部无
    /// UI 入口的自动展开，D6）：单条目原地改写落盘目标（不建组）；多条目单事务
    /// 裂变为任务组。`identity` 为命中的 resolver 插件 ID（复制进裂变出的兄弟
    /// 任务的 `resolver_plugin_id`，保证二段解析走同一插件）。
    ///
    /// 守卫：`task.downloaded_bytes != 0`（任务已有下载数据）→ 拒绝改写（避免
    /// 摧毁已下载分段），置 status=4。
    #[cfg(feature = "plugins")]
    pub(super) async fn apply_manifest_fission(
        &mut self,
        task: TaskInfo,
        identity: String,
        res: crate::plugin::ResolveResult,
    ) {
        let task_id = task.task_id.clone();
        let Some(manifest) = res.manifest else {
            self.drain_queue().await;
            return;
        };
        if task.downloaded_bytes != 0 {
            let msg = "任务已有数据，拒绝清单改写".to_string();
            if let Err(error) = self.db.update_task_status(&task_id, 4, &msg).await {
                crate::logger::report_error("download-manager", "persist task state", &error);
            }
            self.sink.emit(EngineEvent::TaskProgress {
                task_id: task_id.clone(),
                status: 4,
                downloaded_bytes: task.downloaded_bytes,
                total_bytes: task.total_bytes,
                speed: 0,
                file_name: task.file_name.clone(),
                save_dir: task.save_dir.clone(),
                url: task.url.clone(),
                error_message: msg,
                upload_speed_bps: 0,
                uploaded_bytes: task.uploaded_bytes,
                seeding_status: task.seeding_status,
                seeding_message: task.seeding_message.clone(),
                seeding_time_secs: task.seeding_time_secs,
            });
            self.announce_failure(&task_id).await;
            self.drain_queue().await;
            return;
        }
        if manifest.items.is_empty() {
            // 校验器已 fail-closed 挡空 items；理论不可达，防御性放行不改写。
            self.drain_queue().await;
            return;
        }

        let context = match self.db.load_task_request_context(&task_id).await {
            Ok(context) => context,
            Err(error) => {
                crate::logger::report_error(
                    "download-manager",
                    "load manifest request context",
                    &error,
                );
                self.fail_manifest(&task, format!("database error: {error}"))
                    .await;
                return;
            }
        };
        let (cookies, referrer, extra_headers) = match context {
            None => (String::new(), String::new(), HashMap::new()),
            Some((cookies, referrer, headers)) => {
                let headers = if headers.is_empty() {
                    HashMap::new()
                } else {
                    match serde_json::from_str(&headers) {
                        Ok(headers) => headers,
                        Err(error) => {
                            crate::logger::report_error(
                                "download-manager",
                                "decode manifest request headers",
                                &error,
                            );
                            self.fail_manifest(
                                &task,
                                format!("decode saved request headers: {error}"),
                            )
                            .await;
                            return;
                        }
                    }
                };
                (cookies, referrer, headers)
            }
        };
        // 分类目录路由（外部捕获）：初始目录是按解析前的来源地址选的，不代表清单内容，
        // 清单一律以基准目录展开。单个无子路径的条目按条目名路由并保留复核；任务组与
        // 带子路径的条目保持来源结构，不再路由。
        let route_column = match self.db.load_task_category_route(&task_id).await {
            Ok(column) => column,
            Err(error) => {
                crate::logger::report_error("download-manager", "load category route", &error);
                self.fail_manifest(&task, format!("database error: {error}"))
                    .await;
                return;
            }
        };
        let route = crate::category_route::CategoryRoute::from_column(&task_id, &route_column)
            .filter(|route| !route.base_dir.is_empty());
        let manifest_base = route
            .as_ref()
            .map_or(task.save_dir.as_str(), |route| route.base_dir.as_str());

        if manifest.items.len() == 1 {
            let item = &manifest.items[0];
            let file_name = if task.properties.name_explicit && !task.file_name.is_empty() {
                // The resolved variant, not the manifest's display name, determines the extension.
                task.file_name.clone()
            } else {
                item.name.clone()
            };
            let resolver_item = manifest_item_resolver_token(item);
            let (new_save_dir, item_route) = match &route {
                Some(route) if item.path.is_empty() => (
                    route
                        .save_dir_for(
                            &file_name,
                            &task.url,
                            crate::category_route::source_address(&task.origin_url, &task.url),
                        )
                        .unwrap_or(manifest_base)
                        .to_owned(),
                    route_column.as_str(),
                ),
                _ => (join_manifest_path(manifest_base, &item.path), ""),
            };
            if let Err(e) = self
                .db
                .rewrite_task_for_item(
                    &task_id,
                    &new_save_dir,
                    &file_name,
                    item.size.unwrap_or(0).max(0),
                    item_route,
                )
                .await
            {
                crate::logger::report_error("download-manager", "rewrite manifest task", &e);
                self.fail_manifest(&task, format!("database error: {e}"))
                    .await;
                return;
            }
            if let Err(error) = self
                .db
                .set_task_resolver_item(&task_id, &resolver_item)
                .await
            {
                crate::logger::report_error("download-manager", "persist task state", &error);
                if let Err(rollback_error) = self
                    .db
                    .rewrite_task_for_item(
                        &task_id,
                        &task.save_dir,
                        &task.file_name,
                        task.total_bytes,
                        &route_column,
                    )
                    .await
                {
                    crate::logger::report_error(
                        "download-manager",
                        "roll back manifest task rewrite",
                        &rollback_error,
                    );
                }
                self.fail_manifest(&task, format!("database error: {error}"))
                    .await;
                return;
            }
            let new_queued = QueuedTask {
                task_id: task_id.clone(),
                url: task.url.clone(),
                save_dir: new_save_dir,
                file_name: item.name.clone(),
                segments: task.segments,
                is_resume: false,
                cookies,
                referrer,
                hint_file_size: 0,
                hls_hint: false,
                record_flv: false,
                torrent_file_bytes: Vec::new(),
                proxy_url: task.proxy_url.clone(),
                user_agent: String::new(),
                initial_captured_user_agent: false,
                queue_id: task.queue_id.clone(),
                checksum: String::new(),
                ignore_tls_errors: task.ignore_tls_errors,
                extra_headers,
                selected_file_indices: Vec::new(),
                method: None,
                body: None,
                audio_url: None,
                resolver_plugin_id: identity,
                resolved: false,
                range_supported: false,
                resolver_item,
                source_url: task.url.clone(),
                resolver_patch: None,
            };
            self.begin_resolve_start(new_queued).await;
            self.send_tasks_snapshot().await;
            self.broadcast_queue_positions();
            return;
        }

        // 多条目：单事务裂变为组（Db::fission_into_group，失败整体回滚）。组根 = 基准目录 +
        // 成员公共目录（组名不建目录）；有公共目录时组名就是该目录名。
        let group_id = Uuid::new_v4().to_string();
        let common_dir =
            group_dirs::common_member_dir(manifest.items.iter().map(|item| item.path.as_str()));
        let group_name = if let Some(dir) = common_dir.last() {
            (*dir).to_owned()
        } else if !manifest.name.is_empty() {
            manifest.name.clone()
        } else if !task.file_name.is_empty() {
            task.file_name.clone()
        } else {
            manifest
                .items
                .first()
                .map_or_else(String::new, |item| item.name.clone())
        };
        let fallback_group_dir = manifest_base.to_owned();
        let group_items: Vec<(&str, &str)> = manifest
            .items
            .iter()
            .map(|item| (item.name.as_str(), task.url.as_str()))
            .collect();
        let root_metadata = manifest.archive_metadata.as_ref().or_else(|| {
            route
                .as_ref()
                .and_then(|route| route.archive_metadata.as_ref())
        });
        let group_base_dir = if let Some(route) = route.as_ref() {
            let interceptor = self.task_interceptor(&task_id, &task.url, &task.url).await;
            crate::category_route::archive_group_root(
                &fallback_group_dir,
                &group_name,
                &group_items,
                &task.url,
                root_metadata,
                route,
                interceptor.as_ref(),
            )
            .await
        } else {
            fallback_group_dir
        };
        let group_save_dir = group_dirs::join_member_dir(&group_base_dir, &common_dir);
        let member_dir = |path: &str| {
            let rel = group_dirs::strip_member_dir(path, common_dir.len());
            join_manifest_path(&group_save_dir, &rel)
        };

        let total_size: i64 = manifest
            .items
            .iter()
            .map(|it| it.size.unwrap_or(0).max(0))
            .sum();
        let over_threshold = total_size > FISSION_AUTO_START_MAX_TOTAL_BYTES;
        let status = if over_threshold { 2 } else { 0 };

        let mother_item = &manifest.items[0];
        let mother_resolver_item = manifest_item_resolver_token(mother_item);
        let mother_save_dir = member_dir(&mother_item.path);
        let mother_file_name = mother_item.name.clone();
        let mother_total_bytes = mother_item.size.unwrap_or(0).max(0);

        let siblings: Vec<crate::db::GroupSiblingSpec> = manifest.items[1..]
            .iter()
            .map(|item| crate::db::GroupSiblingSpec {
                id: Uuid::now_v7().to_string(),
                file_name: item.name.clone(),
                save_dir: member_dir(&item.path),
                resolver_item: manifest_item_resolver_token(item),
                total_bytes: item.size.unwrap_or(0).max(0),
                status,
            })
            .collect();

        let spec = crate::db::FissionSpec {
            group_id,
            group_name,
            group_save_dir,
            group_base_dir,
            group_source_url: task.url.clone(),
            mother_task_id: task_id.clone(),
            mother_resolver_item,
            mother_file_name,
            mother_save_dir,
            mother_total_bytes,
            mother_status: status,
            siblings,
        };

        if let Err(e) = self.db.fission_into_group(&spec).await {
            self.fail_manifest(&task, format!("裂变失败: {e}")).await;
            return;
        }

        let crate::db::FissionSpec {
            mother_file_name,
            mother_save_dir,
            mother_resolver_item,
            siblings,
            ..
        } = spec;

        // over_threshold：全员（含母）已由 fission_into_group 落库为 paused，
        // 不启动、也不逐成员广播——尾部 send_tasks_snapshot 的快照一次性
        // 覆盖全部成员状态（消除 N 成员 N 条 TaskProgress 的事件风暴）。
        if !over_threshold {
            let mother_queued = QueuedTask {
                task_id: task_id.clone(),
                url: task.url.clone(),
                save_dir: mother_save_dir,
                file_name: mother_file_name,
                segments: task.segments,
                is_resume: false,
                cookies: cookies.clone(),
                referrer: referrer.clone(),
                hint_file_size: 0,
                hls_hint: false,
                record_flv: false,
                torrent_file_bytes: Vec::new(),
                proxy_url: task.proxy_url.clone(),
                user_agent: String::new(),
                initial_captured_user_agent: false,
                queue_id: task.queue_id.clone(),
                checksum: String::new(),
                ignore_tls_errors: task.ignore_tls_errors,
                extra_headers: extra_headers.clone(),
                selected_file_indices: Vec::new(),
                method: None,
                body: None,
                audio_url: None,
                resolver_plugin_id: identity.clone(),
                resolved: false,
                range_supported: false,
                resolver_item: mother_resolver_item,
                source_url: task.url.clone(),
                resolver_patch: None,
            };
            self.begin_resolve_start(mother_queued).await;

            // 抑制逐兄弟入队广播（每入队一个就全量广播一次队列位置 = O(N²)
            // 载荷），尾部统一 broadcast_queue_positions + 快照。
            self.suppress_bulk_broadcasts = true;
            for sib in siblings {
                let sib_queued = QueuedTask {
                    task_id: sib.id,
                    url: task.url.clone(),
                    save_dir: sib.save_dir,
                    file_name: sib.file_name,
                    segments: task.segments,
                    is_resume: false,
                    cookies: cookies.clone(),
                    referrer: referrer.clone(),
                    hint_file_size: 0,
                    hls_hint: false,
                    record_flv: false,
                    torrent_file_bytes: Vec::new(),
                    proxy_url: task.proxy_url.clone(),
                    user_agent: String::new(),
                    initial_captured_user_agent: false,
                    queue_id: task.queue_id.clone(),
                    checksum: String::new(),
                    ignore_tls_errors: task.ignore_tls_errors,
                    extra_headers: extra_headers.clone(),
                    selected_file_indices: Vec::new(),
                    method: None,
                    body: None,
                    audio_url: None,
                    resolver_plugin_id: identity.clone(),
                    resolved: false,
                    range_supported: false,
                    resolver_item: sib.resolver_item,
                    source_url: task.url.clone(),
                    resolver_patch: None,
                };
                self.enqueue_persisted_task(sib_queued, true).await;
            }
            self.suppress_bulk_broadcasts = false;
        } else {
            // 全员暂停，解析占住的槽位让给排队任务。
            self.drain_queue().await;
        }

        self.send_tasks_snapshot().await;
        self.send_all_groups().await;
        self.broadcast_queue_positions();
    }

    // -----------------------------------------------------------------------
    // Task group management（多文件任务组，B3/B4 契约）
    // -----------------------------------------------------------------------

    /// 广播全部任务组快照（组建/删除/改名/回收后调用，照 [`Self::send_all_queues`]
    /// 模式）。
    pub async fn send_all_groups(&self) {
        match self.db.load_all_groups().await {
            Ok(groups) => self.sink.emit(EngineEvent::GroupsChanged(groups)),
            Err(e) => log_info!("[manager] load_all_groups error: {}", e),
        }
    }

    /// 按清单选择建任务：多条目建组，单条目直接建普通任务（不成组）。
    ///
    /// 组根 = 基础保存目录（或分类 / 插件归档结果）+ 成员公共目录，成员按去掉公共目录后的
    /// 相对路径落在组根下，磁盘布局与 `rel_path` 一致；有公共目录时组名改用该目录名。
    /// `category_route` 只授权自动目录规划；显式保存目录不附带路由。
    /// `archive_metadata` 为组级来源信息，插件只在组根调用一次。
    /// 清单为空或持久化失败时返回 `None`。
    pub async fn create_task_group(&mut self, spec: CreateGroupSpec) -> Option<GroupCreation> {
        if let [item] = spec.items.as_slice() {
            return self
                .create_manifest_task(&spec, item)
                .await
                .map(GroupCreation::Task);
        }
        if spec.items.is_empty() {
            return None;
        }
        let common_dir =
            group_dirs::common_member_dir(spec.items.iter().map(|item| item.rel_path.as_str()));
        let group_name = common_dir
            .last()
            .map_or_else(|| spec.group_name.clone(), |dir| (*dir).to_owned());
        let mut group_save_dir = spec.base_save_dir.clone();
        let item_names: Vec<(&str, &str)> = spec
            .items
            .iter()
            .map(|item| (item.file_name.as_str(), spec.source_url.as_str()))
            .collect();
        if let Some(route) = spec.category_route.as_ref() {
            let mut route = route.clone();
            route.base_dir.clone_from(&spec.base_save_dir);
            let interceptor = self
                .task_interceptor("", &spec.source_url, &spec.source_url)
                .await;
            group_save_dir = crate::category_route::archive_group_root(
                &group_save_dir,
                &group_name,
                &item_names,
                &spec.source_url,
                spec.archive_metadata.as_ref(),
                &route,
                interceptor.as_ref(),
            )
            .await;
        }
        let group_base_dir = group_save_dir;
        let group_save_dir = group_dirs::join_member_dir(&group_base_dir, &common_dir);
        let group_id = Uuid::new_v4().to_string();
        if let Err(e) = self
            .db
            .insert_group(
                &group_id,
                &group_name,
                &spec.source_url,
                &group_save_dir,
                &group_base_dir,
            )
            .await
        {
            log_info!("[manager] insert_group error: {}", e);
            return None;
        }
        // 抑制逐成员广播：N 成员的 create_task 各发一条 TaskProgress + 每次
        // 排队一条全量队列位置（O(N²) 载荷）；尾部快照 + 单次位置广播覆盖。
        self.suppress_bulk_broadcasts = true;
        let mut task_ids = Vec::with_capacity(spec.items.len());
        for item in &spec.items {
            let rel_path = group_dirs::strip_member_dir(&item.rel_path, common_dir.len());
            let save_dir = if rel_path.is_empty() {
                group_save_dir.clone()
            } else {
                PathBuf::from(&group_save_dir)
                    .join(&rel_path)
                    .to_string_lossy()
                    .into_owned()
            };
            let direct = item.is_direct();
            let task_id = self
                .create_task(NewTaskSpec {
                    url: item.member_url(&spec),
                    save_dir,
                    file_name: item.file_name.clone(),
                    segments: spec.segments,
                    cookies: spec.cookies.clone(),
                    referrer: spec.referrer.clone(),
                    hint_file_size: item.size,
                    proxy_url: spec.proxy_url.clone(),
                    user_agent: spec.user_agent.clone(),
                    queue_id: spec.queue_id.clone(),
                    ignore_tls_errors: spec.ignore_tls_errors,
                    extra_headers: item.member_headers(&spec),
                    start_paused: spec.start_paused,
                    browser_source: spec.browser_source.clone(),
                    group_id: group_id.clone(),
                    resolver_item: if direct {
                        String::new()
                    } else {
                        item.resolver_item.clone()
                    },
                    resolver_plugin_id: if direct {
                        String::new()
                    } else {
                        spec.resolver_plugin_id.clone()
                    },
                    // 组成员不逐个弹选择框（A1 契约）：清单成员走二段解析的静默收敛，直链成员
                    // 在这里显式无人值守。
                    unattended_selection: direct,
                    ..Default::default()
                })
                .await;
            task_ids.push(task_id);
        }
        self.suppress_bulk_broadcasts = false;
        // 成员全部去重到既有任务时没有新成员，不留空组。
        if let Err(error) = self.db.gc_empty_groups().await {
            crate::logger::report_error("download-manager", "drop empty group", &error);
        }
        // 逐成员抑制后统一广播一次队列位置（此前每入队一个成员就全量广播一次）。
        self.broadcast_queue_positions();
        self.send_tasks_snapshot().await;
        self.send_all_groups().await;
        Some(GroupCreation::Group { group_id, task_ids })
    }

    /// 清单只选了一个条目：建普通任务，落在 `基础目录/rel_path`。无子路径时沿用分类路由
    /// （按条目名选目录、完成前复核，来源元数据随路由保存）；带子路径的条目保持来源结构，
    /// 不再路由——与引擎自动裂变的单条目语义一致。
    async fn create_manifest_task(
        &mut self,
        spec: &CreateGroupSpec,
        item: &GroupItemSpec,
    ) -> Option<String> {
        let rel_path = group_dirs::strip_member_dir(&item.rel_path, 0);
        let category_route = if rel_path.is_empty() {
            spec.category_route.clone().map(|mut route| {
                route.base_dir.clone_from(&spec.base_save_dir);
                if spec.archive_metadata.is_some() {
                    route.archive_metadata.clone_from(&spec.archive_metadata);
                }
                route
            })
        } else {
            None
        };
        let save_dir = if rel_path.is_empty() {
            spec.base_save_dir.clone()
        } else {
            PathBuf::from(&spec.base_save_dir)
                .join(&rel_path)
                .to_string_lossy()
                .into_owned()
        };
        // 清单条目归产出清单的插件：未显式给出时按预览同款规则选 multi resolver（与组成员
        // 一致），不走普通任务的 `route_resolver`，免得交给不认识该条目标识的插件。成员直链
        // 不绑定插件。
        let direct = item.is_direct();
        #[cfg(feature = "plugins")]
        let resolver_plugin_id = if direct {
            String::new()
        } else if spec.resolver_plugin_id.is_empty() && !item.resolver_item.is_empty() {
            self.plugin_auto_resolver(&spec.source_url, true).await.0
        } else {
            spec.resolver_plugin_id.clone()
        };
        #[cfg(not(feature = "plugins"))]
        let resolver_plugin_id = if direct {
            String::new()
        } else {
            spec.resolver_plugin_id.clone()
        };
        let task = NewTaskSpec {
            url: item.member_url(spec),
            save_dir,
            file_name: item.file_name.clone(),
            name_is_hint: true,
            segments: spec.segments,
            cookies: spec.cookies.clone(),
            referrer: spec.referrer.clone(),
            hint_file_size: item.size,
            proxy_url: spec.proxy_url.clone(),
            user_agent: spec.user_agent.clone(),
            queue_id: spec.queue_id.clone(),
            ignore_tls_errors: spec.ignore_tls_errors,
            extra_headers: item.member_headers(spec),
            start_paused: spec.start_paused,
            browser_source: spec.browser_source.clone(),
            resolver_item: if direct {
                String::new()
            } else {
                item.resolver_item.clone()
            },
            resolver_plugin_id,
            unattended_selection: direct,
            category_route,
            ..Default::default()
        };
        self.create_single_task(task, true, None)
            .await
            .map(|(id, _)| id)
    }

    /// 暂停组内成员（批量路径：排队成员批量摘除落库、活跃成员逐个取消，
    /// 尾部一次快照广播，见 [`Self::batch_pause`]；对非活跃成员是安全的空操作）。
    pub async fn pause_group(&mut self, group_id: &str) {
        let ids = self.db.group_member_ids(group_id).await.unwrap_or_default();
        self.batch_pause(&ids).await;
    }

    /// 恢复组内成员（暂停/出错/排队状态的成员会被重新启动；已完成成员跳过，
    /// 不会被重新下载）。批量路径：一次载入成员行 + 尾部一次快照广播。
    pub async fn resume_group(&mut self, group_id: &str) {
        let ids = self.db.group_member_ids(group_id).await.unwrap_or_default();
        let rows = match self.db.load_tasks_by_ids(&ids).await {
            Ok(rows) => rows,
            Err(e) => {
                log_info!("[manager] resume_group: load members error: {}", e);
                return;
            }
        };
        let status: HashMap<&str, i32> = rows
            .iter()
            .map(|t| (t.task_id.as_str(), t.status))
            .collect();
        // 按 group_member_ids 的启动顺序过滤，保持队列顺序稳定。
        let resumable: Vec<String> = ids
            .into_iter()
            .filter(|id| status.get(id.as_str()).is_some_and(|s| *s != 3))
            .collect();
        self.batch_resume(&resumable).await;
    }

    /// 仅重试组内失败（status=4）成员，跳过其余状态的成员。批量路径：
    /// 一次载入成员行取代逐成员 N+1 查询。
    pub async fn retry_group_failed(&mut self, group_id: &str) {
        let ids = self.db.group_member_ids(group_id).await.unwrap_or_default();
        let rows = match self.db.load_tasks_by_ids(&ids).await {
            Ok(rows) => rows,
            Err(e) => {
                log_info!("[manager] retry_group_failed: load members error: {}", e);
                return;
            }
        };
        let failed: HashSet<&str> = rows
            .iter()
            .filter(|t| t.status == 4)
            .map(|t| t.task_id.as_str())
            .collect();
        let to_retry: Vec<String> = ids
            .into_iter()
            .filter(|id| failed.contains(id.as_str()))
            .collect();
        self.batch_resume(&to_retry).await;
    }

    /// 重命名任务组。`name` trim 后为空则忽略（不清空组名）。
    pub async fn rename_group(&mut self, group_id: &str, name: &str) {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Err(e) = self.db.rename_group(group_id, trimmed).await {
            log_info!("[manager] rename_group error: {}", e);
            return;
        }
        self.send_all_groups().await;
    }
}
