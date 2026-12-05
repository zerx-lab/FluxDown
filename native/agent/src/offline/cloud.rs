//! FluxCloud `/api/v1/offline/*` 的响应形态与到本机 wire（`fluxdown_protocol::cloud_offline`）的转换。
//!
//! 云端数值是有符号整数（数据库列），负值只可能来自损坏数据：一律钳到 0，序号非法的文件丢弃，
//! 不让一个坏字段拖垮整页。

use std::collections::BTreeMap;

use fluxdown_protocol::{
    OfflineFileDto, OfflinePhase, OfflineQuotaDto, OfflineSourceDto, OfflineSourceKind,
    OfflineTaskDto, OfflineTaskErrorDto,
};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CloudSource {
    pub kind: OfflineSourceKind,
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CloudTaskError {
    pub code: String,
    #[serde(default)]
    pub message: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CloudFile {
    pub idx: i64,
    pub path: String,
    #[serde(default)]
    pub size: i64,
    #[serde(default)]
    pub ready: bool,
}

impl CloudFile {
    /// 合法的任务内序号；负数 / 越界视为坏数据。
    pub(super) fn index(&self) -> Option<u32> {
        u32::try_from(self.idx).ok()
    }

    pub(super) fn bytes(&self) -> u64 {
        u64::try_from(self.size).unwrap_or(0)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CloudTask {
    pub id: String,
    pub name: String,
    pub source: CloudSource,
    pub phase: OfflinePhase,
    #[serde(default)]
    pub bytes_total: Option<i64>,
    #[serde(default)]
    pub bytes_done: i64,
    #[serde(default)]
    pub cache_hit: bool,
    #[serde(default)]
    pub error: Option<CloudTaskError>,
    #[serde(default)]
    pub files: Vec<CloudFile>,
    pub created_at: String,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub finished_at: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
    /// 已登记的文件数（列表不带 `files` 时也有）；旧云端不发送。
    #[serde(default)]
    pub file_count: i64,
    /// 最近一次刷新进度的时间；旧云端不发送。
    #[serde(default)]
    pub updated_at: Option<String>,
    /// 已开始的取源次数（含正在进行的这次）；旧云端不发送。
    #[serde(default)]
    pub attempts: i64,
    /// 失败后退避期的重试时刻（仅排队中出现）；旧云端不发送。
    #[serde(default)]
    pub retry_at: Option<String>,
    /// 视频 + 音频分轨任务（0 号文件为视频、1 号为音频）；旧云端不发送。
    #[serde(default)]
    pub track_pair: bool,
}

/// `POST tasks` 响应：任务视图 + 是否新建（旧云端没有该字段时按新建处理）。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CloudCreated {
    #[serde(flatten)]
    pub task: CloudTask,
    #[serde(default = "created_by_default")]
    pub created: bool,
}

fn created_by_default() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CloudPage {
    #[serde(default)]
    pub items: Vec<CloudTask>,
    #[serde(default)]
    pub next_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CloudQuota {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub quota_bytes: i64,
    #[serde(default)]
    pub used_bytes: i64,
    #[serde(default)]
    pub retention_days: i64,
    #[serde(default)]
    pub max_concurrent: i64,
    #[serde(default)]
    pub delivery_monthly_bytes: i64,
    #[serde(default)]
    pub delivery_used_bytes: i64,
    /// 旧版服务端没有每月取回额度：缺省为空。
    #[serde(default)]
    pub delivery_resets_at: Option<String>,
}

/// `GET tasks/{id}/url` 响应。签名地址与密钥头都是下载凭据：刻意不实现 `Debug`，不进日志，
/// 只交给 daemon 建 / 改任务。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CloudFileUrl {
    pub url: String,
    #[serde(default)]
    pub size: i64,
    #[serde(default)]
    pub domain_id: Option<String>,
    /// 每次请求下载地址都必须带上的请求头（防盗链密钥）；为空 = 不需要。
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

pub(super) fn quota_dto(quota: CloudQuota) -> OfflineQuotaDto {
    OfflineQuotaDto {
        signed_in: true,
        enabled: quota.enabled,
        quota_bytes: u64::try_from(quota.quota_bytes).unwrap_or(0),
        used_bytes: u64::try_from(quota.used_bytes).unwrap_or(0),
        retention_days: u32::try_from(quota.retention_days).unwrap_or(0),
        max_concurrent: u32::try_from(quota.max_concurrent).unwrap_or(0),
        delivery_monthly_bytes: u64::try_from(quota.delivery_monthly_bytes).unwrap_or(0),
        delivery_used_bytes: u64::try_from(quota.delivery_used_bytes).unwrap_or(0),
        delivery_resets_at: quota.delivery_resets_at,
    }
}

/// 云端任务 → 本机 wire。`local` = 本机仍在的取回任务（文件序号 → 本机任务 id）。
pub(super) fn task_dto(task: CloudTask, local: Option<&BTreeMap<u32, String>>) -> OfflineTaskDto {
    let fetched_files = local.map_or(0, |local| u32::try_from(local.len()).unwrap_or(u32::MAX));
    let files: Vec<OfflineFileDto> = task
        .files
        .into_iter()
        .filter_map(|file| {
            let idx = file.index()?;
            Some(OfflineFileDto {
                idx,
                size: file.bytes(),
                ready: file.ready,
                local_task_id: local.and_then(|local| local.get(&idx).cloned()),
                path: file.path,
            })
        })
        .collect();
    OfflineTaskDto {
        id: task.id,
        name: task.name,
        source: OfflineSourceDto {
            kind: task.source.kind,
            url: task.source.url,
            torrent_base64: None,
            audio_url: None,
        },
        phase: task.phase,
        bytes_total: task.bytes_total.and_then(|total| u64::try_from(total).ok()),
        bytes_done: u64::try_from(task.bytes_done).unwrap_or(0),
        cache_hit: task.cache_hit,
        error: task.error.map(|error| OfflineTaskErrorDto {
            code: error.code,
            message: error.message,
        }),
        // 旧云端不发送 `fileCount`：详情 / 新建带着清单时按清单计数。
        file_count: u32::try_from(task.file_count)
            .ok()
            .filter(|count| *count > 0)
            .unwrap_or_else(|| u32::try_from(files.len()).unwrap_or(u32::MAX)),
        files,
        fetched_files,
        created_at: task.created_at,
        started_at: task.started_at,
        finished_at: task.finished_at,
        expires_at: task.expires_at,
        updated_at: task.updated_at,
        attempts: u32::try_from(task.attempts).unwrap_or(0),
        retry_at: task.retry_at,
        track_pair: task.track_pair,
    }
}
