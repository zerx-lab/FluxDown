//! 分类保存目录路由（外部捕获的「跟随自定义分类」）。
//!
//! 宿主（daemon）对未替用户选定保存目录的建任务请求附带路由规则。引擎在三个时刻按同一规则
//! 定落点，中间过程（`.fdownloading` 临时文件、HLS 顺序写入、DASH / 轨对的 sidecar 与
//! ffmpeg 转封装）一律留在当时的目录，不受影响：
//!
//! 1. 建任务：按初始名（显式名 / URL 末段；解析插件任务只看显式名）选初始目录；
//! 2. 开始写盘前（启动序幕定名之后、「文件已存在」判断与去重之前）：按探测得到的服务器
//!    文件名、按类型推断的名字、插件 resolve 改的名字重选目录，只改任务记录、不移动文件，
//!    多数「名字到开始下载才知道」的任务（脚本地址、查询参数里的类型）因此直接写进分类目录；
//! 3. 完成前（插件 `finalize` 之后、写状态 3 之前）：按最终文件名复核——跳过探测的任务、
//!    按实际响应精修的名、插件替换的产物、HLS 转封装失败留下的 `.ts` 都在此时才确定——
//!    命中另一个分类目录时把产物移过去（同卷 rename，跨卷可中断复制后删除源）。
//!
//! HLS / DASH 的成品是 MP4，前两步按 `<stem>.mp4` 预判（[`output_name`]）。
//!
//! 归档插件（`contributes.archive`）在起跑前给出预测目录，完成后按最终产物重新决策。
//! 内容识别只提供有界本地事实，分类与布局仍由插件决定；完成回调无结果或失败时保留
//! 已保存的选择。合法目录写回 [`CategoryRoute::archive`]，续传沿用已保存的目录。
//! 只改目录、不改文件名；插件失败只记任务活动（`archive_target`）。
//!
//! 普通移动不接管 BT / eD2K、任务组成员、清单子路径与 `out=子目录/名字`。
//! BT 仅在首次完成、恰好一个选中文件时经 `bt_archive_target` 识别，由 BT 存储迁移
//! 整体归档；不会拆分种子目录或直接移动成员文件。
//!
//! 匹配语义与 agent `category_dir.rs`（确认表单预填）逐条对齐，两端共用夹具
//! `fixtures/category_route_cases.json`。`url` 模式按通配符（`*` 任意串、`?` 单字符、
//! 不分大小写、锚定完整匹配整个网址）匹配来源网址；网址规则固定优先于扩展名 / 正则
//! 分类（不看列表位置），网址规则之间与文件名规则之间各自按列表顺序取首条命中。
//!
//! Signed rule packs can additionally match a bounded local file header at completion.

#[cfg(feature = "plugins")]
mod content;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use tokio_util::sync::CancellationToken;

use crate::error::DownloadError;
use crate::events::EngineEvent;
use crate::job::DownloadParams;
use crate::logger::{log_info, log_warn};
use crate::output::{claim_output_name_locked, claim_rename};
use crate::publication::ReusePublication;

/// 任务的分类目录路由（持久化于 `tasks.category_route`，JSON；空串 = 不路由）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CategoryRoute {
    /// 路由未命中时的落点：建任务时解析出的保存目录。任务组与带子路径的清单条目以它为根。
    pub base_dir: String,
    /// 可见普通分类，按显示顺序。
    pub rules: Vec<CategoryRule>,
    /// 「其他」分类的目录；空 = 不兜底。
    pub other_dir: String,
    /// 已选归档目录：续传沿用，完成回调可按最终产物替换，无结果或失败则保留。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archive: Option<ArchiveRoute>,
    /// Source metadata is persisted alongside the authorized route so resume does not
    /// need to rerun the resolver or infer a title from a member filename.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archive_metadata: Option<crate::model::ArchiveMetadata>,
    /// Configured visible builtin category directories from the submitting host.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub archive_categories: std::collections::BTreeMap<String, String>,
}

/// Persisted archive destination chosen for a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveRoute {
    /// Category-root target used by existing `folderName` callbacks.
    pub category_dir: String,
    /// Legacy single-component result, retained for existing plugins.
    pub folder_name: String,
    /// New nested destination relative to the authorized task base directory.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub directories: Vec<String>,
    /// Authorized task base directory for modern `directories` results.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_dir: String,
}

/// [`CategoryRoute::rules`] 的单条普通分类。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CategoryRule {
    /// `regex` = 按正则匹配文件名；`url` = 按通配符匹配来源网址；其余按扩展名。
    pub match_mode: String,
    pub extensions: Vec<String>,
    pub regex_pattern: String,
    /// `url` 模式的通配符模式（[`wildcard_matches`]）。
    pub url_pattern: String,
    /// 空 = 不改变落点，只阻止「其他」兜底。
    pub save_dir: String,
}

impl CategoryRoute {
    /// 文件名命中的分类目录；未命中 / 命中分类未配置目录时为 `None`（留在当前目录）。
    ///
    /// 网址规则固定优先（不看列表位置）：先按列表顺序取首个命中且配置了目录的 `url`
    /// 规则，命中即定落点；扩展名 / 正则分类只处理未被网址规则认领的任务。文件名不含
    /// `.` 时用 `url` 路径末段（百分号解码后含 `.`）匹配；`source` 是网址规则匹配的来源
    /// 地址（`origin_url` 非空取它，否则取任务链接），与文件名推断用的 `url` 分开；文件名为空时扩展名 / 正则规则
    /// 不命中。文件名规则按顺序取首个配置了目录且命中的普通分类；所有普通分类都不
    /// 命中时取「其他」的目录。
    ///
    /// # Examples
    ///
    /// ```
    /// use fluxdown_engine::category_route::{CategoryRoute, CategoryRule};
    ///
    /// let route = CategoryRoute {
    ///     rules: vec![CategoryRule {
    ///         match_mode: "extension".into(),
    ///         extensions: vec!["jpg".into()],
    ///         save_dir: "/pictures".into(),
    ///         ..Default::default()
    ///     }],
    ///     ..Default::default()
    /// };
    /// assert_eq!(route.save_dir_for("a.JPG", "", ""), Some("/pictures"));
    /// assert_eq!(route.save_dir_for("a.zip", "", ""), None);
    /// ```
    #[must_use]
    pub fn save_dir_for(&self, file_name: &str, url: &str, source: &str) -> Option<&str> {
        // 网址规则固定优先（不看列表位置）：先按列表顺序取首个命中且配置了目录的网址
        // 规则，命中即定落点；扩展名 / 正则分类只处理未被网址规则认领的任务。
        if let Some(rule) = self.rules.iter().find(|rule| {
            rule.match_mode == "url"
                && !rule.save_dir.is_empty()
                && wildcard_matches(&rule.url_pattern, source)
        }) {
            return Some(rule.save_dir.as_str());
        }
        let url_name;
        let name = if file_name.contains('.') {
            file_name
        } else {
            url_name = file_name_from_url(url);
            url_name.as_deref().unwrap_or(file_name)
        };
        // 文件名未知时只有网址规则参与：扩展名 / 正则与「其他」兜底保持原语义（不路由）。
        if name.is_empty() {
            return None;
        }
        if let Some(rule) = self
            .rules
            .iter()
            .find(|rule| !rule.save_dir.is_empty() && rule.matches(name, source))
        {
            return Some(rule.save_dir.as_str());
        }
        (!self.other_dir.is_empty() && !self.rules.iter().any(|rule| rule.matches(name, source)))
            .then_some(self.other_dir.as_str())
    }

    /// 解析 `tasks.category_route`；空串为 `None`，损坏的值记日志后按不路由处理。
    pub(crate) fn from_column(task_id: &str, text: &str) -> Option<Self> {
        if text.is_empty() {
            return None;
        }
        match serde_json::from_str::<CategoryRoute>(text) {
            Ok(mut route) => {
                if route.archive.as_ref().is_some_and(|archive| {
                    if archive.directories.is_empty() {
                        !valid_archive_folder(&archive.folder_name)
                    } else {
                        !valid_archive_directories(&archive.directories)
                            || archive.base_dir != route.base_dir
                    }
                }) {
                    log_warn!(
                        "[category-route] task {task_id}: ignoring unsafe stored archive destination"
                    );
                    route.archive = None;
                }
                Some(route)
            }
            Err(error) => {
                log_warn!("[category-route] task {task_id}: ignoring malformed route: {error}");
                None
            }
        }
    }

    /// 编码为 `tasks.category_route` 列值。
    pub(crate) fn to_column(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }
}
/// Persist source metadata in the existing route JSON, including route-less tasks.
/// A route-less JSON object has an empty base directory and therefore cannot redirect.
#[cfg(feature = "plugins")]
pub(crate) async fn persist_archive_metadata(
    db: &crate::db::Db,
    task_id: &str,
    metadata: &crate::model::ArchiveMetadata,
) -> Result<(), crate::error::DbError> {
    let column = db.load_task_category_route(task_id).await?;
    let mut route = match CategoryRoute::from_column(task_id, &column) {
        Some(route) => route,
        None if column.is_empty() => CategoryRoute::default(),
        None => return Ok(()),
    };
    route.archive_metadata = Some(metadata.clone());
    let column = route.to_column().map_err(|error| {
        crate::error::DbError::InvalidConfig(format!(
            "category route serialization failed: {error}"
        ))
    })?;
    db.set_task_category_route(task_id, &column).await
}

/// Route a complete group at one root. The group name is display-only: it is passed to archive
/// plugins as context but never becomes a directory. Modern callback destinations use the
/// authorized fallback directory regardless of category matches; legacy folderName results keep
/// category-child behavior.
pub(crate) async fn archive_group_root(
    fallback: &str,
    group_name: &str,
    item_names: &[(&str, &str)],
    source_url: &str,
    metadata: Option<&crate::model::ArchiveMetadata>,
    route: &CategoryRoute,
    interceptor: &dyn crate::intercept_port::TaskInterceptor,
) -> String {
    let mut categories = item_names
        .iter()
        .map(|(name, url)| route.save_dir_for(name, url, source_url).map(str::to_owned));
    let category_dir = categories
        .next()
        .flatten()
        .filter(|dir| categories.all(|category| category.as_deref() == Some(dir.as_str())));
    let result = if interceptor.has_archivers() {
        match interceptor
            .archive_directories(crate::model::ArchiveContext {
                file_name: group_name.to_owned(),
                metadata: metadata.cloned(),
                is_group: true,
                phase: crate::model::ArchivePhase::Start,
                created_date: chrono::Utc::now().format("%Y-%m-%d").to_string(),
                detected_type: None,
                category_routing: true,
                header_hex: None,
            })
            .await
        {
            Ok(Some(result)) if valid_archive_directories(&result.components) => Some(result),
            Ok(Some(_)) => {
                log_warn!("[category-route] group archive plugin returned unsafe directories");
                None
            }
            Ok(None) => None,
            Err(error) => {
                log_warn!("[category-route] group archive plugin failed open: {error}");
                None
            }
        }
    } else {
        None
    };
    if let Some(result) = result
        && (!result.legacy || category_dir.is_some())
    {
        let base = if result.legacy {
            category_dir.as_deref().unwrap_or(fallback)
        } else if route.base_dir.is_empty() {
            fallback
        } else {
            &route.base_dir
        };
        let components = result.components;
        if valid_archive_directories(&components) {
            let archive = ArchiveRoute {
                category_dir: base.to_owned(),
                folder_name: String::new(),
                directories: components,
                base_dir: base.to_owned(),
            };
            match ensure_archive_target(&archive).await {
                Ok(target) => return target,
                Err(error) => {
                    log_warn!("[category-route] group archive destination rejected: {error:#}")
                }
            }
        }
    }
    category_dir.unwrap_or_else(|| fallback.to_owned())
}

impl CategoryRule {
    /// `extension` / `regex` 匹配文件名，`url` 匹配来源网址；规则按顺序求值，
    /// 同一规则只按自己的模式参与。
    fn matches(&self, name: &str, url: &str) -> bool {
        match self.match_mode.as_str() {
            "url" => wildcard_matches(&self.url_pattern, url),
            "regex" => {
                !self.regex_pattern.is_empty()
                    && regex::RegexBuilder::new(&self.regex_pattern)
                        .case_insensitive(true)
                        .build()
                        .is_ok_and(|regex| regex.is_match(name))
            }
            _ => {
                let Some((_, extension)) = name.rsplit_once('.') else {
                    return false;
                };
                !extension.is_empty()
                    && self.extensions.iter().any(|candidate| {
                        candidate
                            .trim_start_matches('.')
                            .eq_ignore_ascii_case(extension)
                    })
            }
        }
    }
}

/// 通配符网址匹配：`*` 匹配任意长度任意字符、`?` 匹配恰好一个字符，其余字面；不分
/// 大小写；模式须完整匹配整个网址（锚定，非子串）。空 / 非法模式不命中。与正则模式
/// 一致即时编译；agent `category_dir.rs` 与 Web `categoryRoute.ts` 镜像同一语义。
#[must_use]
pub fn wildcard_matches(pattern: &str, url: &str) -> bool {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return false;
    }
    let mut source = String::with_capacity(pattern.len() + 2);
    source.push('^');
    for ch in pattern.chars() {
        match ch {
            '*' => source.push_str(".*"),
            '?' => source.push('.'),
            other => source.push_str(&regex::escape(&other.to_string())),
        }
    }
    source.push('$');
    regex::RegexBuilder::new(&source)
        .case_insensitive(true)
        .build()
        .is_ok_and(|regex| regex.is_match(url))
}

/// 网址规则匹配的来源地址：捕获来源（`origin_url`，如 thunder 原链接）非空优先，否则任务链接。
/// 建任务、开始写盘前、完成前三个时刻必须用同一口径，落点才不会来回跳。
pub(crate) fn source_address<'a>(origin_url: &'a str, url: &'a str) -> &'a str {
    if origin_url.is_empty() {
        url
    } else {
        origin_url
    }
}

/// URL 路径末段（百分号解码）且含 `.` 时作为文件名。
fn file_name_from_url(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url.trim()).ok()?;
    let last = parsed.path_segments()?.next_back()?;
    let decoded = percent_decode(last);
    decoded.contains('.').then_some(decoded)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let Some(byte) = bytes
                .get(index + 1..index + 3)
                .and_then(|hex| std::str::from_utf8(hex).ok())
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(byte);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 完成前按最终文件名复核落点（见模块文档第 2 步）；移动后无论是否改名都返回
/// `(最终文件名, 大小)`，供交付核验和完成帧上报。任何失败都只记日志与任务活动、产物
/// 留在原目录，绝不让已下载完成的任务失败。
pub(crate) async fn relocate_completed(
    p: &DownloadParams,
    source_lease: Option<Arc<Path>>,
) -> Option<(String, i64)> {
    let mut route = match p.db.load_task_category_route(&p.task_id).await {
        Ok(text) => CategoryRoute::from_column(&p.task_id, &text)?,
        Err(error) => {
            crate::logger::report_warning("category-route", "load task route", &error);
            return None;
        }
    };
    if route.base_dir.is_empty() {
        return None;
    }
    let row = match p.db.load_task_by_id(&p.task_id).await {
        Ok(Some(row)) => row,
        Ok(None) => return None,
        Err(error) => {
            crate::logger::report_warning("category-route", "load completed task", &error);
            return None;
        }
    };
    if !row.group_id.is_empty() {
        return None;
    }
    let source = source_address(&row.origin_url, &row.url);
    let category_dir = route
        .save_dir_for(&row.file_name, &row.url, source)
        .map(str::to_owned);
    let notes = crate::intercept::ActivityNotes::of(p);
    let mut target = category_dir
        .clone()
        .unwrap_or_else(|| route.base_dir.clone());
    let mut route_changed = false;
    if let Some(mut archive) = route.archive.clone() {
        if archive.directories.is_empty()
            && let Some(category_dir) = category_dir.as_ref()
            && archive.category_dir != *category_dir
        {
            archive.category_dir.clone_from(category_dir);
            route_changed = true;
        }
        target = archive_target(&archive);
        route.archive = Some(archive);
    }
    if p.interceptor.has_archivers() {
        let context = completed_archive_context(p, &row, route.archive_metadata.clone()).await;
        match p.interceptor.archive_directories(context).await {
            Ok(Some(result)) if !result.category.is_empty() => {
                let directory = route.archive_categories.get(&result.category)?;
                target.clone_from(directory);
                route.archive = None;
                route_changed = true;
            }
            Ok(Some(result))
                if valid_archive_directories(&result.components)
                    && (!result.legacy || category_dir.is_some()) =>
            {
                let modern = !result.legacy;
                let archive = ArchiveRoute {
                    category_dir: category_dir
                        .clone()
                        .unwrap_or_else(|| route.base_dir.clone()),
                    folder_name: if modern {
                        String::new()
                    } else {
                        result.components[0].clone()
                    },
                    directories: if modern {
                        result.components
                    } else {
                        Vec::new()
                    },
                    base_dir: if modern {
                        route.base_dir.clone()
                    } else {
                        String::new()
                    },
                };
                target = archive_target(&archive);
                route.archive = Some(archive);
                route_changed = true;
            }
            Ok(Some(_)) => {
                notes.add("忽略不安全或不适用的归档目录".to_owned()).await;
            }
            Ok(None) => {}
            Err(error) => notes.add(format!("归档插件未能识别文件名：{error}")).await,
        }
    }
    if route_changed && let Err(error) = persist_route(p, &route).await {
        crate::logger::report_error("category-route", "persist archive route", &error);
        return None;
    }
    let recording = match p.db.recording_journal(&p.task_id).await {
        Ok(journal) => journal.is_some(),
        Err(error) => {
            crate::logger::report_warning("category-route", "verify recording delivery", &error);
            return None;
        }
    };
    if let Some(archive) = route.archive.as_ref() {
        match ensure_archive_target_with_durability(archive, recording).await {
            Ok(verified) => target = verified,
            Err(error) => {
                log_warn!(
                    "[category-route] task {} rejected archive destination: {error}",
                    p.task_id
                );
                return None;
            }
        }
    }
    if same_dir(&target, &row.save_dir).await {
        return None;
    }
    let src = Path::new(&row.save_dir).join(&row.file_name);
    let notes = crate::intercept::ActivityNotes::of(p);
    // mux 降级留下独立音轨（DASH / HLS 音频组 / 轨对）时产物是两个文件：不拆散，整体
    // 留在原目录。无法确认是否存在时同样保守处理。
    match p.db.load_cleanup_task(&p.task_id).await {
        Ok(Some(task)) => {
            let mut separate = !task.audio_output_name.is_empty();
            if !separate && !task.audio_partial_name.is_empty() {
                let path = Path::new(&row.save_dir).join(task.audio_partial_name);
                match p.db.recording_owns_audio_input(&p.task_id, &path).await {
                    Ok(owned) => separate = !owned,
                    Err(error) => {
                        crate::logger::report_warning(
                            "category-route",
                            "verify recording input",
                            &error,
                        );
                        return None;
                    }
                }
            }
            if separate {
                notes
                    .add("存在独立音轨文件，未移入分类目录".to_string())
                    .await;
                return None;
            }
        }
        Ok(None) => return None,
        Err(error) => {
            crate::logger::report_error(
                "category-route",
                "load audio ownership before move",
                &error,
            );
            return None;
        }
    }
    let sidecar = crate::output::build_audio_path(&src);
    let has_artifacts = match p.db.load_task_artifacts(&p.task_id).await {
        Ok(names) => !names.is_empty(),
        Err(error) => {
            crate::logger::report_warning("category-route", "load task artifacts", &error);
            true
        }
    };
    if has_artifacts || tokio::fs::try_exists(&sidecar).await.unwrap_or(true) {
        notes
            .add("存在独立音轨文件，未移入分类目录".to_string())
            .await;
        return None;
    }
    let target_dir = Path::new(&target);
    if recording
        && let Err(error) =
            crate::recording::journal::ensure_parent(&target_dir.join(&row.file_name)).await
    {
        notes
            .add(format!(
                "未能同步录制目标目录 {target}（{error}），文件保留在原目录"
            ))
            .await;
        return None;
    }
    // 全局「覆盖」对目标目录同样生效；逐任务覆盖答复只绑定询问时的目录与名字，不外推。
    let overwrite = match p.overwrite {
        crate::file_exists::OverwritePolicy::Any => crate::file_exists::OverwritePolicy::Any,
        _ => crate::file_exists::OverwritePolicy::Never,
    };
    // 跨盘复制可能很久。
    crate::landed_output::note(p, &src).await;
    let disk_move = match move_into(
        &p.db,
        &src,
        target_dir,
        &row.file_name,
        &overwrite,
        &p.cancel_token,
        source_lease,
    )
    .await
    {
        Ok(result) => result,
        Err(error) => {
            log_warn!(
                "[category-route] task {} could not move into {}: {error:#}",
                p.task_id,
                target_dir.display()
            );
            notes
                .add(format!(
                    "未能移入分类目录 {target}（{error}），文件保留在原目录"
                ))
                .await;
            return None;
        }
    };
    let chosen = match disk_move
        .store_location(&p.db, &p.task_id, &src, &target)
        .await
    {
        Ok(chosen) => chosen,
        Err(error) => {
            crate::logger::report_error("category-route", "persist relocated task", &error);
            return None;
        }
    };
    let moved = target_dir.join(&chosen);
    crate::landed_output::note(p, &moved).await;
    log_info!(
        "[category-route] task {} moved into category dir {}",
        p.task_id,
        target_dir.display()
    );
    notes.add(format!("已按分类移至 {target}")).await;
    publish_location(p).await;
    let size = match tokio::fs::metadata(&moved).await {
        Ok(meta) => i64::try_from(meta.len()).unwrap_or(i64::MAX),
        Err(error) => {
            crate::logger::report_warning("category-route", "stat relocated file", &error);
            row.total_bytes
        }
    };
    Some((chosen, size))
}

/// 新位置随完整任务事实广播（进度帧不携带保存目录）；与整表快照互斥，见 `Db::lock_event_order`。
async fn publish_location(p: &DownloadParams) {
    let _order = p.db.lock_event_order().await;
    match p.db.load_task_by_id(&p.task_id).await {
        Ok(Some(task)) => p.sink.emit(EngineEvent::TaskChanged(Box::new(task))),
        Ok(None) => {}
        Err(error) => {
            crate::logger::report_warning("category-route", "load relocated task", &error)
        }
    }
}

/// 分类判断用的成品名：HLS 一律转封装为 MP4，DASH 的空名 / `.mpd` 名合流为 MP4（与启动
/// 序幕的命名归一化一致），按 `<stem>.mp4` 预判；其余返回 `None`（用原名）。
pub(crate) fn output_name(file_name: &str, url: &str, hls_hint: bool) -> Option<String> {
    let hls = hls_hint || crate::url_kind::is_hls_url(url);
    let dash = crate::url_kind::is_dash_url(url)
        && (file_name.is_empty() || file_name.to_ascii_lowercase().ends_with(".mpd"));
    if !hls && !dash {
        return None;
    }
    let base = if file_name.is_empty() {
        crate::naming::extract_from_url(url)?
    } else {
        file_name.to_owned()
    };
    let stem = Path::new(&base).file_stem()?.to_str()?;
    Some(format!("{stem}.mp4"))
}

/// 开始写盘前按当前最佳文件名重选目录（见模块文档）：启动序幕定名（探测得到的服务器
/// 文件名、按类型推断的名字、插件 resolve 改的名字）之后、「文件已存在」判断与去重
/// 之前调用，只改任务记录，不移动任何文件。HLS 按转封装后的 `.mp4` 预判；未命中任何
/// 分类时回到基准目录。路由选中分类目录（命中的分类或「其他」兜底）时经
/// [`archive_target`] 叠加归档插件选定的子目录，并持久化选择以便续传与完成收尾复用。
pub(crate) async fn route_before_start(
    p: &mut DownloadParams,
) -> Result<(), crate::error::DbError> {
    if p.file_name.is_empty() {
        return Ok(());
    }
    let column = p.db.load_task_category_route(&p.task_id).await?;
    let Some(mut route) = CategoryRoute::from_column(&p.task_id, &column) else {
        return Ok(());
    };
    if route.base_dir.is_empty() {
        return Ok(());
    }
    let Some(row) = p.db.load_task_by_id(&p.task_id).await? else {
        return Ok(());
    };
    let source = source_address(&row.origin_url, &row.url);
    let output = output_name(&p.file_name, &p.url, row.hls_hint);
    let name = output.as_deref().unwrap_or(&p.file_name);
    let category_dir = route.save_dir_for(name, &p.url, source).map(str::to_owned);
    let mut target = category_dir
        .clone()
        .unwrap_or_else(|| route.base_dir.clone());
    let mut route_changed = false;
    if let Some(archive) = route.archive.as_mut() {
        if archive.directories.is_empty()
            && let Some(category_dir) = category_dir.as_ref()
            && archive.category_dir != *category_dir
        {
            archive.category_dir.clone_from(category_dir);
            route_changed = true;
        }
        target = archive_target(archive);
    } else if p.interceptor.has_archivers() {
        match p
            .interceptor
            .archive_directories(crate::model::ArchiveContext {
                file_name: name.to_owned(),
                metadata: route.archive_metadata.clone(),
                is_group: !row.group_id.is_empty(),
                phase: crate::model::ArchivePhase::Start,
                created_date: creation_date(&row.created_at),
                detected_type: None,
                category_routing: true,
                header_hex: None,
            })
            .await
        {
            Ok(Some(result))
                if valid_archive_directories(&result.components)
                    && (!result.legacy || category_dir.is_some()) =>
            {
                let modern = !result.legacy;
                let archive = ArchiveRoute {
                    category_dir: category_dir
                        .clone()
                        .unwrap_or_else(|| route.base_dir.clone()),
                    folder_name: if modern {
                        String::new()
                    } else {
                        result.components[0].clone()
                    },
                    directories: if modern {
                        result.components
                    } else {
                        Vec::new()
                    },
                    base_dir: if modern {
                        route.base_dir.clone()
                    } else {
                        String::new()
                    },
                };
                target = archive_target(&archive);
                route.archive = Some(archive);
                route_changed = true;
                crate::intercept::ActivityNotes::of(p)
                    .add(format!("归档插件选定目录「{target}」"))
                    .await;
            }
            Ok(Some(_)) => log_warn!(
                "[category-route] task {} ignored unsafe or inapplicable archive directories",
                p.task_id
            ),
            Ok(None) => {}
            Err(error) => {
                log_warn!(
                    "[category-route] task {} archive plugin failed open: {error}",
                    p.task_id
                );
                crate::intercept::ActivityNotes::of(p)
                    .add(format!("归档插件未选定目录，文件留在原目录（{error}）"))
                    .await;
            }
        }
    }
    if route_changed {
        persist_route(p, &route).await?;
    }
    if let Some(archive) = route.archive.as_ref() {
        match ensure_archive_target(archive).await {
            Ok(verified) => target = verified,
            Err(error) => {
                log_warn!(
                    "[category-route] task {} rejected archive destination: {error}",
                    p.task_id
                );
                return Ok(());
            }
        }
    }
    if same_dir(&target, &p.save_dir).await {
        return Ok(());
    }
    p.db.set_task_location(&p.task_id, &target, &p.file_name)
        .await?;
    log_info!(
        "[category-route] task {} starts in category dir {target}",
        p.task_id
    );
    p.save_dir = target;
    publish_location(p).await;
    Ok(())
}

async fn persist_route(
    p: &DownloadParams,
    route: &CategoryRoute,
) -> Result<(), crate::error::DbError> {
    let column = route.to_column().map_err(|error| {
        crate::error::DbError::InvalidConfig(format!(
            "category route serialization failed: {error}"
        ))
    })?;
    p.db.set_task_category_route(&p.task_id, &column).await
}

/// Normalize new nested output and legacy `folderName` into validated path components.
#[cfg(any(feature = "plugins", test))]
pub(crate) fn normalize_archive_directories(
    directories: &[String],
    legacy_folder: &str,
) -> Option<Vec<String>> {
    if directories.is_empty() {
        return valid_archive_folder(legacy_folder).then(|| vec![legacy_folder.to_owned()]);
    }
    valid_archive_directories(directories).then(|| directories.to_vec())
}

fn valid_archive_directories(directories: &[String]) -> bool {
    !directories.is_empty()
        && directories.len() <= 8
        && directories.iter().all(|part| valid_archive_folder(part))
        && directories.iter().map(String::len).sum::<usize>() + directories.len() - 1 <= 180
}

fn archive_target(archive: &ArchiveRoute) -> String {
    let (base, parts): (&str, &[String]) = if !archive.directories.is_empty() {
        (&archive.base_dir, &archive.directories)
    } else {
        (
            &archive.category_dir,
            std::slice::from_ref(&archive.folder_name),
        )
    };
    parts
        .iter()
        .fold(Path::new(base).to_path_buf(), |path, part| path.join(part))
        .to_string_lossy()
        .into_owned()
}
pub(crate) fn valid_archive_folder(folder: &str) -> bool {
    !folder.is_empty()
        && folder.len() <= 180
        && !folder.starts_with('.')
        && !folder.contains(['/', '\\', ':'])
        && !folder.chars().any(char::is_control)
        && crate::naming::sanitize_filename(folder) == folder
}

/// 两个目录是否同一处：字面相同，或都存在且规范化后相同（大小写不敏感的文件系统、
/// 符号链接、`..`）。同一目录内「移动」会被占名协议当成冲突而编号改名，必须先排除。
pub(crate) async fn same_dir(a: &str, b: &str) -> bool {
    if Path::new(a) == Path::new(b) {
        return true;
    }
    match (
        tokio::fs::canonicalize(a).await,
        tokio::fs::canonicalize(b).await,
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Rename directly or copy to a private file on the destination volume.
/// Return the publication gate with the result for the location update and rollback.
///
/// `cancel` only interrupts a cross-volume copy. Stopping a live recording cancels its run and
/// still completes the task, so the finished file must move whenever a rename is enough.
pub(crate) async fn move_into<'a>(
    db: &'a crate::db::Db,
    src: &Path,
    dir: &Path,
    name: &str,
    overwrite: &crate::file_exists::OverwritePolicy,
    cancel: &CancellationToken,
    source_lease: Option<Arc<Path>>,
) -> Result<CategoryMove<'a>, DownloadError> {
    let publication = ReusePublication::lock(db).await;
    move_locked(
        db,
        publication,
        src,
        dir,
        name,
        overwrite,
        cancel,
        source_lease,
    )
    .await
}

/// [`move_into`] without replacing anything, and without touching the source once `cancel` fired
/// before the publication gate was acquired.
pub(crate) async fn move_unless_cancelled<'a>(
    db: &'a crate::db::Db,
    src: &Path,
    dir: &Path,
    name: &str,
    cancel: &CancellationToken,
) -> Result<CategoryMove<'a>, DownloadError> {
    let publication = ReusePublication::lock(db).await;
    if cancel.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }
    let overwrite = crate::file_exists::OverwritePolicy::Never;
    move_locked(db, publication, src, dir, name, &overwrite, cancel, None).await
}

#[allow(clippy::too_many_arguments)]
async fn move_locked<'a>(
    db: &'a crate::db::Db,
    publication: ReusePublication<'a>,
    src: &Path,
    dir: &Path,
    name: &str,
    overwrite: &crate::file_exists::OverwritePolicy,
    cancel: &CancellationToken,
    source_lease: Option<Arc<Path>>,
) -> Result<CategoryMove<'a>, DownloadError> {
    // Ignore only our own lease. A reuse search may still hold a snapshot of it.
    if publication
        .is_protected_except(src, source_lease.as_ref())
        .await
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "file is used by another download",
        )
        .into());
    }
    crate::path_guard::ensure_parent(&dir.join(name)).await?;
    match rename_output(&publication, src, dir, name, overwrite).await {
        Ok(name) => {
            return Ok(CategoryMove {
                name,
                copied: false,
                _publication: publication,
            });
        }
        Err(DownloadError::Io(error)) if error.kind() == std::io::ErrorKind::CrossesDevices => {}
        Err(error) => return Err(error),
    }
    let staged = prepare_cross_volume_copy(db, publication, src, dir, cancel).await?;
    staged.publish(db, dir, name, overwrite, cancel).await
}

pub(crate) struct CategoryMove<'a> {
    name: String,
    copied: bool,
    _publication: ReusePublication<'a>,
}

impl CategoryMove<'_> {
    pub(crate) async fn store_location(
        self,
        db: &crate::db::Db,
        task_id: &str,
        src: &Path,
        target: &str,
    ) -> Result<String, crate::error::DbError> {
        self.record_location(db, task_id, src, target).await?;
        Ok(self.name)
    }

    /// 写入新位置并继续持有发布锁；写库失败或任务行已删除时把文件还原到 `src`。
    pub(crate) async fn record_location(
        &self,
        db: &crate::db::Db,
        task_id: &str,
        src: &Path,
        target: &str,
    ) -> Result<(), crate::error::DbError> {
        let stored = match db.set_task_location(task_id, target, &self.name).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(sqlx::Error::RowNotFound.into()),
            Err(error) => Err(error),
        };
        if let Err(error) = stored {
            let moved = Path::new(target).join(&self.name);
            // A cross-volume move leaves the authoritative source in place
            // until commit. Roll back by deleting only our copy, not recopying.
            let restore = if self.copied {
                tokio::fs::remove_file(&moved).await
            } else {
                claim_rename(&moved, src).await
            };
            if let Err(back) = restore {
                crate::logger::report_error("category-route", "restore relocated file", &back);
            }
            return Err(error);
        }
        if self.copied
            && let Err(error) = tokio::fs::remove_file(src).await
        {
            crate::logger::report_warning("category-route", "remove moved source", &error);
        }
        Ok(())
    }
}

impl StagedCopy {
    async fn publish<'a>(
        mut self,
        db: &'a crate::db::Db,
        dir: &Path,
        name: &str,
        overwrite: &crate::file_exists::OverwritePolicy,
        cancel: &CancellationToken,
    ) -> Result<CategoryMove<'a>, DownloadError> {
        let publication = ReusePublication::lock(db).await;
        if cancel.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        // Hand the staging lease to the short global publication gate.
        self.staging_lease = None;
        let chosen = rename_output(&publication, &self.path, dir, name, overwrite).await?;
        self.published = true;
        Ok(CategoryMove {
            name: chosen,
            copied: true,
            _publication: publication,
        })
    }
}

async fn rename_output(
    publication: &ReusePublication<'_>,
    src: &Path,
    dir: &Path,
    name: &str,
    overwrite: &crate::file_exists::OverwritePolicy,
) -> Result<String, DownloadError> {
    let dst = dir.join(name);
    publication.ensure_not_moving(&dst).await?;
    if overwrite.permits(name)
        && tokio::fs::symlink_metadata(&dst)
            .await
            .is_ok_and(|meta| meta.is_file())
        && !publication.is_protected(&dst).await
    {
        // Try atomic replacement rather than removing an old destination
        // before knowing whether this is a cross-volume rename.
        match tokio::fs::rename(src, &dst).await {
            Ok(()) => return Ok(name.to_owned()),
            Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => {
                return Err(error.into());
            }
            Err(_) => {}
        }
    }
    claim_output_name_locked(
        publication,
        src,
        dir,
        name,
        &crate::file_exists::OverwritePolicy::Never,
        &std::collections::HashSet::new(),
        false,
    )
    .await
}

struct StagedCopy {
    path: PathBuf,
    _source_lease: Arc<Path>,
    staging_lease: Option<Arc<Path>>,
    published: bool,
}

impl Drop for StagedCopy {
    fn drop(&mut self) {
        if !self.published
            && let Err(error) = std::fs::remove_file(&self.path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::logger::report_warning("category-route", "remove move staging", &error);
        }
    }
}

async fn prepare_cross_volume_copy(
    db: &crate::db::Db,
    publication: ReusePublication<'_>,
    src: &Path,
    dir: &Path,
    cancel: &CancellationToken,
) -> Result<StagedCopy, DownloadError> {
    crate::publication::ensure_no_path_edits(db, std::iter::once(src))
        .await
        .map_err(DownloadError::Other)?;
    let source = db.moving_outputs.protect(src.to_owned());
    let staging = dir.join(format!(".{}.fdmoving", uuid::Uuid::new_v4()));
    let staging_lease = db.moving_outputs.protect(staging.clone());
    drop(publication);

    let cancel = cancel.clone();
    tokio::task::spawn_blocking(move || {
        if cancel.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        let mut writer = std::fs::File::create_new(&staging)?;
        // Own both leases in the worker so aborting the awaiting task cannot
        // expose the source or a half-written staging file to another task.
        let staged = StagedCopy {
            path: staging,
            _source_lease: source,
            staging_lease: Some(staging_lease),
            published: false,
        };
        let copied = copy_cancellable(&staged._source_lease, &mut writer, &cancel);
        drop(writer);
        copied?;
        Ok(staged)
    })
    .await
    .map_err(std::io::Error::other)?
}

async fn ensure_archive_target(archive: &ArchiveRoute) -> std::io::Result<String> {
    ensure_archive_target_with_durability(archive, false).await
}

async fn ensure_archive_target_with_durability(
    archive: &ArchiveRoute,
    recording: bool,
) -> std::io::Result<String> {
    let base = if archive.directories.is_empty() {
        Path::new(&archive.category_dir)
    } else {
        Path::new(&archive.base_dir)
    };
    if recording {
        crate::recording::journal::ensure_parent(&base.join(".recording-parent"))
            .await
            .map_err(std::io::Error::other)?;
    } else {
        tokio::fs::create_dir_all(base).await?;
    }
    let canonical_base = tokio::fs::canonicalize(base).await?;
    let parts: &[String] = if archive.directories.is_empty() {
        std::slice::from_ref(&archive.folder_name)
    } else {
        &archive.directories
    };
    let mut path = base.to_path_buf();
    for part in parts {
        path.push(part);
        match tokio::fs::symlink_metadata(&path).await {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "archive destination contains a symbolic link",
                ));
            }
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "archive destination component is not a directory",
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match tokio::fs::create_dir(&path).await {
                    Ok(()) => {
                        if recording {
                            crate::recording::journal::sync_parents(&path)
                                .await
                                .map_err(std::io::Error::other)?;
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        // Another task may create the same author/collection directory.
                        let metadata = tokio::fs::symlink_metadata(&path).await?;
                        if metadata.file_type().is_symlink() || !metadata.is_dir() {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::PermissionDenied,
                                "archive destination changed to a non-directory or symbolic link",
                            ));
                        }
                        if recording {
                            crate::recording::journal::sync_parents(&path)
                                .await
                                .map_err(std::io::Error::other)?;
                        }
                    }
                    Err(error) => return Err(error),
                }
            }
            Err(error) => return Err(error),
        }
        if !tokio::fs::canonicalize(&path)
            .await?
            .starts_with(&canonical_base)
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "archive destination escapes its authorized base directory",
            ));
        }
    }
    Ok(path.to_string_lossy().into_owned())
}

/// Copy in cancellable chunks and preserve the download's server mtime.
fn copy_cancellable(
    src: &Path,
    writer: &mut std::fs::File,
    cancel: &CancellationToken,
) -> Result<(), DownloadError> {
    use std::io::{Read, Write};

    let mut reader = std::fs::File::open(src)?;
    let modified = reader.metadata()?.modified().ok();
    let mut buffer = vec![0u8; COPY_CHUNK_BYTES];
    loop {
        if cancel.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        writer.write_all(&buffer[..read])?;
    }
    if let Some(modified) = modified {
        writer.set_modified(modified)?;
    }
    crate::output::flush_all_blocking(writer)?;
    Ok(())
}

/// 跨卷复制的分块大小。
const COPY_CHUNK_BYTES: usize = 1024 * 1024;

fn creation_date(timestamp: &str) -> String {
    timestamp
        .parse::<i64>()
        .ok()
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        .map(|date| date.format("%Y-%m-%d").to_string())
        .filter(|date| date.len() == 10)
        .unwrap_or_default()
}

/// Decide a single selected BT file's destination; moving remains owned by the BT engine.
#[cfg(all(feature = "bt", feature = "plugins"))]
pub(crate) async fn bt_archive_target(
    row: &crate::model::TaskInfo,
    route: &CategoryRoute,
    path: std::path::PathBuf,
    interceptor: &dyn crate::intercept_port::TaskInterceptor,
    cancel: CancellationToken,
) -> Result<Option<String>, String> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "BT archive file has no UTF-8 filename".to_owned())?;
    let category = route.save_dir_for(name, &row.url, source_address(&row.origin_url, &row.url));
    let mut context = crate::model::ArchiveContext {
        file_name: name.to_owned(),
        metadata: route.archive_metadata.clone(),
        phase: crate::model::ArchivePhase::Complete,
        created_date: creation_date(&row.created_at),
        category_routing: true,
        ..Default::default()
    };
    let facts = content::inspect(path, cancel)
        .await
        .map_err(|error| format!("{error:#}"))?;
    context.header_hex = facts.header_hex;
    context.detected_type = facts.detected_type;
    let Some(result) = interceptor.archive_directories(context).await? else {
        return Ok(None);
    };
    if !result.category.is_empty() {
        return Ok(route.archive_categories.get(&result.category).cloned());
    }
    if !valid_archive_directories(&result.components) || (result.legacy && category.is_none()) {
        return Err("unsafe or inapplicable BT archive destination".to_owned());
    }
    let archive = ArchiveRoute {
        category_dir: category.unwrap_or(&route.base_dir).to_owned(),
        folder_name: if result.legacy {
            result.components[0].clone()
        } else {
            String::new()
        },
        directories: if result.legacy {
            Vec::new()
        } else {
            result.components
        },
        base_dir: route.base_dir.clone(),
    };
    ensure_archive_target(&archive)
        .await
        .map(Some)
        .map_err(|error| format!("{error:#}"))
}

async fn completed_archive_context(
    p: &DownloadParams,
    row: &crate::model::TaskInfo,
    metadata: Option<crate::model::ArchiveMetadata>,
) -> crate::model::ArchiveContext {
    let path = Path::new(&row.save_dir).join(&row.file_name);
    let mut context = crate::model::ArchiveContext {
        file_name: row.file_name.clone(),
        metadata,
        phase: crate::model::ArchivePhase::Complete,
        created_date: creation_date(&row.created_at),
        category_routing: true,
        ..Default::default()
    };
    #[cfg(feature = "plugins")]
    // 停止直播录制也走到这里，任务令牌已取消；读取自带字节与时间上限，不靠它打断。
    match content::inspect(path, tokio_util::sync::CancellationToken::new()).await {
        Ok(facts) => {
            context.header_hex = facts.header_hex;
            context.detected_type = facts.detected_type;
        }
        Err(error) => {
            crate::logger::report_warning("category-route", "recognize archive content", &error);
            crate::intercept::ActivityNotes::of(p)
                .add(format!("未能识别文件内容，归档规则使用其余线索（{error}）"))
                .await;
        }
    }
    #[cfg(not(feature = "plugins"))]
    match read_archive_header_hex(&path).await {
        Ok(header) => context.header_hex = header,
        Err(error) => {
            crate::logger::report_warning("category-route", "read archive header", &error);
            crate::intercept::ActivityNotes::of(p)
                .add(format!("未能读取归档文件头（{error}）"))
                .await;
        }
    }
    context
}

/// Read at most 4 KiB from the finished file for signed rule matching.
#[cfg(not(feature = "plugins"))]
async fn read_archive_header_hex(path: &Path) -> Result<Option<String>, std::io::Error> {
    use tokio::io::AsyncReadExt;

    let file = tokio::fs::File::open(path).await?;
    let mut bytes = Vec::with_capacity(4096);
    file.take(4096).read_to_end(&mut bytes).await?;
    if bytes.is_empty() {
        return Ok(None);
    }
    let mut header = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        write!(header, "{byte:02x}").map_err(std::io::Error::other)?;
    }
    Ok(Some(header))
}

pub(crate) async fn record_audio_output(
    p: &DownloadParams,
    audio: &Path,
) -> Result<(), DownloadError> {
    let name = audio
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            DownloadError::Other(format!("invalid audio output: {}", audio.display()))
        })?;
    p.db.add_task_artifact(&p.task_id, name).await?;
    Ok(())
}

/// 完成前的插件后处理（`finalize` 阶段）。产物位于任务行的 `save_dir/file_name`；
/// 返回插件替换后的 `(文件名, 大小)`，未替换为 `None`。插件 `fail` 或
/// `onFailure: "fail"` 的出错返回错误，任务随之失败。
pub(crate) async fn finalize_with_interceptors(
    p: &DownloadParams,
    protocol: crate::url_kind::ProtocolKind,
    lease: &mut Option<Arc<Path>>,
) -> Result<Option<(String, i64)>, DownloadError> {
    use crate::intercept::{ActivityNotes, ctx, drive, wants};
    use crate::intercept_port::InterceptStage;

    if !wants(p.interceptor.as_ref(), InterceptStage::Finalize) {
        return Ok(None);
    }
    let notes = ActivityNotes::of(p);
    let row = match p.db.load_task_by_id(&p.task_id).await {
        Ok(Some(row)) => row,
        Ok(None) => return Ok(None),
        Err(e) => {
            log_warn!(
                "[intercept] task {} finalize skipped, failed to load task row: {e}",
                p.task_id
            );
            notes
                .add("插件后处理已跳过：读取任务信息失败".to_string())
                .await;
            return Ok(None);
        }
    };
    let save_dir = PathBuf::from(&row.save_dir);
    let path = save_dir.join(&row.file_name);
    let total_bytes = match tokio::fs::metadata(&path).await {
        Ok(meta) if meta.is_file() => i64::try_from(meta.len()).unwrap_or(i64::MAX),
        _ => {
            notes
                .add("插件后处理已跳过：找不到下载文件".to_string())
                .await;
            return Ok(None);
        }
    };
    crate::landed_output::note(p, &path).await;
    let audio_path = if p.audio_url.is_some() {
        let audio = crate::output::build_audio_path(&path);
        tokio::fs::try_exists(&audio)
            .await
            .unwrap_or(false)
            .then(|| audio.to_string_lossy().into_owned())
    } else {
        None
    };
    notes.add("正在执行插件下载后处理".to_string()).await;
    let task = ctx::task_ctx(p, protocol);
    drive::run_finalize(
        p.interceptor.as_ref(),
        &notes,
        &p.cancel_token,
        drive::FinalizeInput {
            task: &task,
            db: &p.db,
            task_id: &p.task_id,
            save_dir,
            file_name: row.file_name,
            total_bytes,
            audio_path,
        },
        lease,
    )
    .await
    .map_err(DownloadError::from)
}

/// 完成前收尾（写状态 3 之前）：插件后处理（[`finalize_with_interceptors`]）→ 按最终
/// 文件名复核分类目录（[`crate::category_route::relocate_completed`]）。返回需随完成帧
/// 上报的 `(文件名, 大小)`——插件替换了产物，或移入分类目录（含同名移动）；`None` = 不变。
pub(crate) async fn finalize_output(
    p: &DownloadParams,
    protocol: crate::url_kind::ProtocolKind,
    lease: Option<Arc<Path>>,
) -> Result<Option<(String, i64)>, DownloadError> {
    let mut lease = lease;
    let replaced = match finalize_with_interceptors(p, protocol, &mut lease).await {
        Ok(replaced) => replaced,
        Err(error) => {
            // 插件判定成品无效：重试要重新下载，不能反复处理同一份文件。
            if !matches!(error, DownloadError::Cancelled) {
                crate::landed_output::forget(&p.db, &p.task_id).await;
            }
            return Err(error);
        }
    };
    Ok(
        match crate::category_route::relocate_completed(p, lease).await {
            Some(relocated) => Some(relocated),
            None => replaced,
        },
    )
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::ensure_archive_target;
    use super::{
        ArchiveRoute, CategoryRoute, normalize_archive_directories, valid_archive_directories,
        valid_archive_folder,
    };

    #[test]
    fn archive_creation_date_is_utc_and_independent_of_completion_time() {
        assert_eq!(super::creation_date("1582934400"), "2020-02-29");
        assert_eq!(super::creation_date("1583020799"), "2020-02-29");
        assert_eq!(super::creation_date("1583020800"), "2020-03-01");
        assert_eq!(super::creation_date("invalid legacy value"), "");
        assert_eq!(super::creation_date("9223372036854775807"), "");
    }

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Case {
        name: String,
        route: CategoryRoute,
        file_name: String,
        url: String,
        expected: Option<String>,
    }

    #[test]
    fn shared_cases() {
        let cases: Vec<Case> =
            serde_json::from_str(include_str!("fixtures/category_route_cases.json"))
                .expect("category route fixture");
        assert!(!cases.is_empty());
        for case in cases {
            assert_eq!(
                case.route
                    .save_dir_for(&case.file_name, &case.url, &case.url),
                case.expected.as_deref(),
                "{}",
                case.name
            );
        }
    }

    #[test]
    fn url_rules_match_the_source_address_not_the_decoded_link() {
        use super::{CategoryRule, source_address};
        let route = CategoryRoute {
            rules: vec![CategoryRule {
                match_mode: "url".into(),
                url_pattern: "thunder://*".into(),
                save_dir: "/thunder".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let decoded = "https://cdn.test/files/a.zip";
        let origin = "thunder://QUFodHRwczovL2Nkbi50ZXN0L2ZpbGVzL2EuemlwWlo=";
        // 建任务 / 开始写盘前 / 完成前三个时刻都传 `source_address(origin, url)`。
        let source = source_address(origin, decoded);
        assert_eq!(source, origin);
        assert_eq!(
            route.save_dir_for("a.zip", decoded, source),
            Some("/thunder")
        );
        // 无来源地址时回落任务链接，不命中 thunder 规则。
        assert_eq!(
            route.save_dir_for("a.zip", decoded, source_address("", decoded)),
            None
        );
    }

    #[test]
    fn wildcard_url_semantics() {
        use super::wildcard_matches;
        assert!(wildcard_matches(
            "https://example.com/*",
            "https://example.com/a/b.zip?token=1"
        ));
        assert!(wildcard_matches(
            "HTTPS://X.TEST/file?.zip",
            "https://x.test/fileA.zip"
        ));
        assert!(!wildcard_matches(
            "https://x.test/file?.zip",
            "https://x.test/file12.zip"
        ));
        // 锚定：子串出现不算命中。
        assert!(!wildcard_matches("x.test/*", "https://x.test/a"));
        assert!(!wildcard_matches(
            "https://*.example.com/*",
            "https://example.com/a"
        ));
        assert!(!wildcard_matches("", "https://x.test/a"));
        assert!(!wildcard_matches("   ", "https://x.test/a"));
    }

    #[test]
    fn column_round_trips_and_tolerates_corruption() {
        let route = CategoryRoute {
            base_dir: "/downloads".into(),
            other_dir: "/other".into(),
            archive_metadata: Some(crate::model::ArchiveMetadata {
                platform: "bilibili".into(),
                media_kind: "series".into(),
                series_id: "42".into(),
                series_title: "Series".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let text = route.to_column().expect("encode route");
        assert_eq!(CategoryRoute::from_column("t", &text), Some(route));
        assert_eq!(CategoryRoute::from_column("t", ""), None);
        assert_eq!(CategoryRoute::from_column("t", "{"), None);
    }

    #[test]
    fn streaming_outputs_are_classified_as_mp4() {
        use super::output_name;
        assert_eq!(
            output_name("clip.ts", "https://cdn.test/encfile?sign=abc", true).as_deref(),
            Some("clip.mp4")
        );
        assert_eq!(
            output_name("clip.ts", "https://cdn.test/live/index.m3u8", false).as_deref(),
            Some("clip.mp4")
        );
        assert_eq!(
            output_name("", "https://cdn.test/live/index.m3u8", false).as_deref(),
            Some("index.mp4")
        );
        assert_eq!(
            output_name("manifest.mpd", "https://cdn.test/v/manifest.mpd", false).as_deref(),
            Some("manifest.mp4")
        );
        // DASH 的显式非 .mpd 名原样使用；普通链接不预判。
        assert_eq!(
            output_name("movie.mkv", "https://cdn.test/v/manifest.mpd", false),
            None
        );
        assert_eq!(output_name("a.ts", "https://cdn.test/a.ts", false), None);
    }
    #[test]
    fn archive_folder_is_one_safe_filesystem_component() {
        assert!(valid_archive_folder("The Expanse"));
        assert!(valid_archive_folder("季节 2"));
        assert!(!valid_archive_folder(""));
        assert!(!valid_archive_folder("."));
        assert!(!valid_archive_folder(".."));
        assert!(!valid_archive_folder(".git"));
        assert!(!valid_archive_folder("../outside"));
        assert!(!valid_archive_folder("a\\b"));
        assert!(!valid_archive_folder("a:b"));
        assert!(!valid_archive_folder("bad\u{0000}name"));
    }

    #[test]
    fn archive_directories_are_bounded_safe_components() {
        let safe = vec!["视频".to_owned(), "哔哩哔哩".to_owned(), "作者".to_owned()];
        assert!(valid_archive_directories(&safe));
        assert!(normalize_archive_directories(&safe, "").is_some());
        assert!(normalize_archive_directories(&[], "Legacy").is_some());
        assert!(normalize_archive_directories(&["..".to_owned()], "").is_none());
        assert!(normalize_archive_directories(&vec!["x".into(); 9], "").is_none());
        assert!(normalize_archive_directories(&["x".repeat(181)], "").is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn archive_destinations_can_be_created_concurrently() {
        let root = std::env::temp_dir().join(format!(
            "fluxdown-archive-parallel-{}",
            uuid::Uuid::new_v4()
        ));
        let archive = ArchiveRoute {
            base_dir: root.to_string_lossy().into_owned(),
            category_dir: String::new(),
            folder_name: String::new(),
            directories: vec!["视频".into(), "作者".into(), "合集".into()],
        };
        let mut jobs = tokio::task::JoinSet::new();
        for _ in 0..8 {
            let archive = archive.clone();
            jobs.spawn(async move { super::ensure_archive_target(&archive).await });
        }
        let expected = root.join("视频/作者/合集");
        while let Some(result) = jobs.join_next().await {
            let path = result
                .expect("creation task joins")
                .expect("shared path creation succeeds");
            assert_eq!(std::path::Path::new(&path), expected.as_path());
        }
        assert!(
            tokio::fs::metadata(&expected)
                .await
                .expect("created directory")
                .is_dir()
        );
        tokio::fs::remove_dir_all(root)
            .await
            .expect("remove shared destination");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn archive_destination_rejects_symlink_escape() {
        let root =
            std::env::temp_dir().join(format!("fluxdown-archive-symlink-{}", uuid::Uuid::new_v4()));
        let base = root.join("authorized");
        let outside = root.join("outside");
        tokio::fs::create_dir_all(&base).await.expect("create base");
        tokio::fs::create_dir_all(&outside)
            .await
            .expect("create outside");
        std::os::unix::fs::symlink(&outside, base.join("link")).expect("create symlink");
        let archive = ArchiveRoute {
            category_dir: base.to_string_lossy().into_owned(),
            folder_name: String::new(),
            directories: vec!["link".into(), "escape".into()],
            base_dir: base.to_string_lossy().into_owned(),
        };
        assert!(ensure_archive_target(&archive).await.is_err());
        assert!(!outside.join("escape").exists());
        tokio::fs::remove_dir_all(root).await.expect("cleanup");
    }

    #[test]
    fn stored_archive_route_rejects_path_components() {
        let route = CategoryRoute {
            archive: Some(ArchiveRoute {
                category_dir: "/downloads/video".into(),
                folder_name: "../outside".into(),
                directories: Vec::new(),
                base_dir: String::new(),
            }),
            ..Default::default()
        };
        let text = route.to_column().expect("encode route");
        let restored = CategoryRoute::from_column("unsafe", &text).expect("valid route data");
        assert!(restored.archive.is_none());
    }

    #[tokio::test]
    async fn category_move_keeps_existing_files_and_copy_preserves_mtime_and_scope() {
        let root =
            std::env::temp_dir().join(format!("fluxdown_route_move_{}", uuid::Uuid::new_v4()));
        let source_dir = root.join("base");
        let target_dir = root.join("pictures");
        tokio::fs::create_dir_all(&source_dir)
            .await
            .expect("source dir");
        tokio::fs::create_dir_all(&target_dir)
            .await
            .expect("target dir");
        tokio::fs::write(target_dir.join("a.jpg"), b"existing")
            .await
            .expect("existing file");
        let source = source_dir.join("a.jpg");
        tokio::fs::write(&source, b"payload")
            .await
            .expect("source file");
        let never = crate::file_exists::OverwritePolicy::Never;
        let cancel = tokio_util::sync::CancellationToken::new();

        let db = crate::db::Db::connect("sqlite::memory:")
            .await
            .expect("database");
        let source_lease = super::ReusePublication::lock(&db)
            .await
            .protect_intermediate(source.clone());
        let moved = super::move_into(
            &db,
            &source,
            &target_dir,
            "a.jpg",
            &never,
            &cancel,
            Some(source_lease),
        )
        .await
        .expect("move");
        assert!(!moved.copied);
        let chosen = moved.name.clone();
        drop(moved);
        assert_eq!(chosen, "a (1).jpg");
        assert_eq!(
            tokio::fs::read(target_dir.join("a.jpg"))
                .await
                .expect("kept"),
            b"existing"
        );
        assert_eq!(
            tokio::fs::read(target_dir.join(&chosen))
                .await
                .expect("moved"),
            b"payload"
        );
        assert!(!tokio::fs::try_exists(&source).await.expect("stat source"));

        // Exercise the cross-volume phase without requiring another volume.
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        let copy_src = target_dir.join(&chosen);
        std::fs::File::options()
            .write(true)
            .open(&copy_src)
            .and_then(|file| file.set_modified(old))
            .expect("set source mtime");
        let publication = super::ReusePublication::lock(&db).await;
        let staged =
            super::prepare_cross_volume_copy(&db, publication, &copy_src, &source_dir, &cancel)
                .await
                .expect("prepare copy");
        let staging_path = staged.path.clone();
        let competing = root.join("competing.part");
        std::fs::write(&competing, b"other download").expect("stage other download");
        let avoid = std::collections::HashSet::new();
        let publish = |dir, name| {
            crate::downloader::claim_final_name(&db, &competing, dir, name, &never, &avoid)
        };
        let other_name = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            publish(&source_dir, "other.jpg"),
        )
        .await
        .expect("unrelated publisher must not wait for category copy")
        .expect("publish other download");
        assert_eq!(
            std::fs::read(source_dir.join(other_name)).expect("other output"),
            b"other download"
        );
        assert!(matches!(
            publish(&target_dir, &chosen).await,
            Err(super::DownloadError::Io(error))
                if error.kind() == std::io::ErrorKind::WouldBlock
        ));
        assert!(matches!(
            publish(
                &source_dir,
                staging_path
                    .file_name()
                    .expect("staging name")
                    .to_str()
                    .expect("UTF-8 name"),
            )
            .await,
            Err(super::DownloadError::Io(error))
                if error.kind() == std::io::ErrorKind::WouldBlock
        ));

        let moved = staged
            .publish(&db, &source_dir, "copy.jpg", &never, &cancel)
            .await
            .expect("publish copy");
        let copy_dst = source_dir.join(&moved.name);
        assert_eq!(std::fs::read(&copy_dst).expect("copied"), b"payload");
        let copied = std::fs::metadata(&copy_dst).expect("stat copy");
        assert_eq!(copied.modified().expect("mtime"), old);
        assert!(
            copy_src.exists(),
            "source remains until the DB update succeeds"
        );
        assert!(!staging_path.exists());

        let source_dir_text = source_dir.to_str().expect("UTF-8 source directory");
        let target_dir_text = target_dir.to_str().expect("UTF-8 target directory");
        db.insert_task(
            "copy",
            "https://example.test/a",
            &chosen,
            target_dir_text,
            1,
            7,
            "",
            "",
            "",
            1,
        )
        .await
        .expect("source task");
        sqlx::query(
            "CREATE TRIGGER reject_category_move BEFORE UPDATE OF save_dir ON tasks
             WHEN NEW.id = 'copy' BEGIN SELECT RAISE(FAIL, 'location write rejected'); END",
        )
        .execute(db.pool())
        .await
        .expect("inject failed location update");
        assert!(
            moved
                .store_location(&db, "copy", &copy_src, source_dir_text)
                .await
                .is_err()
        );
        let row = db
            .load_task_by_id("copy")
            .await
            .expect("load task")
            .expect("task");
        assert_eq!(row.save_dir, target_dir_text);
        assert_eq!(row.file_name, chosen);
        assert_eq!(
            std::fs::read(&copy_src).expect("original payload kept"),
            b"payload"
        );
        assert!(!copy_dst.exists(), "uncommitted copy removed");

        let publication = super::ReusePublication::lock(&db).await;
        let staged =
            super::prepare_cross_volume_copy(&db, publication, &copy_src, &source_dir, &cancel)
                .await
                .expect("prepare second copy");
        let staging_path = staged.path.clone();
        cancel.cancel();
        let cancelled = staged
            .publish(&db, &source_dir, "x.jpg", &never, &cancel)
            .await;
        assert!(matches!(cancelled, Err(super::DownloadError::Cancelled)));
        assert!(!source_dir.join("x.jpg").exists());
        assert!(!staging_path.exists());

        if let Err(error) = tokio::fs::remove_dir_all(&root).await {
            tracing::warn!(%error, "test directory cleanup failed");
        }
    }

    #[tokio::test]
    async fn move_keeps_refined_source_linked_by_another_task() {
        let root =
            std::env::temp_dir().join(format!("fluxdown_route_reused_{}", uuid::Uuid::new_v4()));
        let source_dir = root.join("base");
        let nested = source_dir.join("nested");
        tokio::fs::create_dir_all(&nested)
            .await
            .expect("source dir");
        let name = "refined.jpg";
        let source = source_dir.join(name);
        tokio::fs::write(&source, b"payload")
            .await
            .expect("source file");

        let db = crate::db::Db::connect("sqlite::memory:").await.expect("db");
        let aliased_dir = nested.join("..");
        let aliased_dir = aliased_dir.to_str().expect("UTF-8 path");
        db.insert_task(
            "other",
            "https://example.test/asset",
            "unrelated.bin",
            aliased_dir,
            1,
            7,
            "",
            "",
            "",
            1,
        )
        .await
        .expect("new task");
        assert!(
            db.complete_reused_file(
                "other",
                (aliased_dir, name),
                7,
                &format!("sha256={}", "0".repeat(64)),
                crate::file_exists::ExistsDecision::None,
                &tokio_util::sync::CancellationToken::new(),
            )
            .await
            .expect("link refined source")
        );

        let target = root.join("pictures");
        let error = super::move_into(
            &db,
            &source,
            &target,
            name,
            &crate::file_exists::OverwritePolicy::Any,
            &tokio_util::sync::CancellationToken::new(),
            None,
        )
        .await
        .err()
        .expect("reused source may not be moved");
        assert!(matches!(
            error,
            super::DownloadError::Io(error) if error.kind() == std::io::ErrorKind::AlreadyExists
        ));
        assert!(!target.join(name).exists());
        assert_eq!(
            tokio::fs::read(source).await.expect("kept source"),
            b"payload"
        );
        tokio::fs::remove_dir_all(root).await.expect("cleanup");
    }

    /// 停机取消归档后不会再有人把任务记为完成：同卷搬移也不得再落位。
    #[tokio::test]
    async fn a_cancelled_move_leaves_the_source_in_place() -> Result<(), Box<dyn std::error::Error>>
    {
        let root = tempfile::tempdir()?;
        let source = root.path().join("a.bin");
        std::fs::write(&source, b"payload")?;
        let target = root.path().join("target");
        let db = crate::db::Db::connect("sqlite::memory:").await?;
        let cancel = tokio_util::sync::CancellationToken::new();
        cancel.cancel();
        let moved = super::move_unless_cancelled(&db, &source, &target, "a.bin", &cancel).await;
        assert!(matches!(moved, Err(super::DownloadError::Cancelled)));
        assert!(source.exists());
        assert!(!target.join("a.bin").exists());
        Ok(())
    }

    /// 停止直播录制会取消本次运行，录好的文件仍要移入分类目录。
    #[tokio::test]
    async fn a_stopped_recording_is_still_filed() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let source = root.path().join("live.ts");
        std::fs::write(&source, b"payload")?;
        let target = root.path().join("target");
        let db = crate::db::Db::connect("sqlite::memory:").await?;
        let cancel = tokio_util::sync::CancellationToken::new();
        cancel.cancel();
        let moved = super::move_into(
            &db,
            &source,
            &target,
            "live.ts",
            &crate::file_exists::OverwritePolicy::Never,
            &cancel,
            None,
        )
        .await?;
        assert_eq!(moved.name, "live.ts");
        assert!(!source.exists());
        assert_eq!(std::fs::read(target.join("live.ts"))?, b"payload");
        Ok(())
    }

    #[tokio::test]
    async fn groups_route_only_when_every_member_has_the_same_category() {
        let route = CategoryRoute {
            rules: vec![
                super::CategoryRule {
                    extensions: vec!["mp4".into()],
                    save_dir: "/video".into(),
                    ..Default::default()
                },
                super::CategoryRule {
                    extensions: vec!["srt".into()],
                    save_dir: "/subtitles".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let interceptor = crate::intercept::NoopInterceptor;
        let common = super::archive_group_root(
            "/base",
            "group",
            &[
                ("a.mp4", "https://host/a.mp4"),
                ("b.mp4", "https://host/b.mp4"),
            ],
            "https://host/list",
            None,
            &route,
            &interceptor,
        )
        .await;
        assert_eq!(common, "/video");
        let mixed = super::archive_group_root(
            "/base",
            "group",
            &[
                ("a.mp4", "https://host/a.mp4"),
                ("b.srt", "https://host/b.srt"),
            ],
            "https://host/list",
            None,
            &route,
            &interceptor,
        )
        .await;
        assert_eq!(mixed, "/base");
    }
    #[tokio::test]
    async fn archive_header_read_is_bounded_to_four_kibibytes() {
        let path = std::env::temp_dir().join(format!(
            "fluxdown-archive-header-{}.bin",
            uuid::Uuid::new_v4()
        ));
        tokio::fs::write(&path, vec![0xab; 4096 + 128])
            .await
            .expect("write header fixture");
        #[cfg(feature = "plugins")]
        let header =
            super::content::inspect(path.clone(), tokio_util::sync::CancellationToken::new())
                .await
                .expect("read bounded archive content")
                .header_hex
                .expect("nonempty file header");
        #[cfg(not(feature = "plugins"))]
        let header = super::read_archive_header_hex(&path)
            .await
            .expect("read bounded archive header")
            .expect("nonempty file header");
        assert_eq!(header.len(), 4096 * 2);
        assert!(
            header
                .chars()
                .all(|character| character == 'a' || character == 'b')
        );
        tokio::fs::remove_file(path)
            .await
            .expect("remove header fixture");
    }
}
