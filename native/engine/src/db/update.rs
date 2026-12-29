//! 任务属性更新。

use super::Db;
use super::FileTrackingRow;
use super::clear_hls_checkpoints;
use super::dash::DashRawVideo;
use crate::error::DbError;
use crate::events::TaskDirectoryUpdate;
use crate::model::TaskInfo;
use sqlx::Any;
use sqlx::Row;
use std::path::Path;

// source_changed 保存换源前的续传约束。HLS 需要验证清单，不能拿清单长度比较媒体大小。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SourceChange {
    Unchanged,
    File,
    Hls,
}

/// Source metadata for the failed attempt selected by offline renewal.
pub struct OfflineRenewalTarget {
    pub audio_only: bool,
    pub failed_audio: bool,
    pub failure_revision: i64,
    pub error_message: String,
    pub domain: Option<crate::model::OfflineDeliveryDomain>,
}

impl SourceChange {
    pub(super) fn from_db(value: i32) -> Self {
        match value {
            0 => Self::Unchanged,
            2 => Self::Hls,
            _ => Self::File,
        }
    }
}

/// 换链接后只看大小：不同镜像的修改时间可以不同。
fn ftp_row_replaced(
    row: &sqlx::any::AnyRow,
    probed_total_bytes: i64,
    probed_last_modified: &str,
) -> Result<bool, DbError> {
    let flagged: i32 = row.try_get("source_changed")?;
    let stored_total: i64 = row.try_get("total_bytes")?;
    let stored_last_modified: String = row.try_get("orig_last_modified")?;
    let resized = stored_total > 0 && probed_total_bytes > 0 && stored_total != probed_total_bytes;
    let rewritten = flagged != 1
        && !stored_last_modified.is_empty()
        && !probed_last_modified.is_empty()
        && stored_last_modified != probed_last_modified;
    Ok(resized || rewritten)
}

impl Db {
    /// 持久化任务的浏览器请求上下文（cookies / referrer / extra_headers JSON），
    /// 供 resume 恢复鉴权。`extra_headers_json` 为空串表示无额外请求头。
    pub async fn set_task_request_context(
        &self,
        id: &str,
        cookies: &str,
        referrer: &str,
        extra_headers_json: &str,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE tasks SET cookies = $1, referrer = $2, extra_headers = $3 WHERE id = $4",
        )
        .bind(cookies)
        .bind(referrer)
        .bind(extra_headers_json)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Persist the observed kind of the primary artifact without probing during rendering.
    pub async fn update_task_directory(&self, id: &str, is_directory: bool) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET is_directory = $1 WHERE id = $2 AND is_directory <> $1")
            .bind(i32::from(is_directory))
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Refresh directory facts discovered by the existing file scan, guarding the observed path.
    pub(crate) async fn update_tasks_directory(
        &self,
        updates: Vec<TaskDirectoryUpdate>,
    ) -> Result<Vec<TaskDirectoryUpdate>, DbError> {
        if updates.is_empty() {
            return Ok(updates);
        }
        let mut tx = self.pool.begin().await?;
        let mut changed = Vec::new();
        for update in updates {
            let result = sqlx::query(
                "UPDATE tasks SET is_directory = $1 WHERE id = $2 AND status = 3
                 AND save_dir = $3 AND file_name = $4 AND file_missing IN (0, 1)
                 AND is_directory <> $1",
            )
            .bind(i32::from(update.is_directory))
            .bind(&update.task_id)
            .bind(&update.save_dir)
            .bind(&update.file_name)
            .execute(&mut *tx)
            .await?;
            if result.rows_affected() > 0 {
                changed.push(update);
            }
        }
        tx.commit().await?;
        Ok(changed)
    }

    /// 记录任务落盘文件的哈希（`algo=hex`）。下载器在校验和校验通过时调用，此时
    /// 任务尚在下载态，随后的完成写入（status→3）保留该值。
    pub async fn set_task_file_hash(&self, id: &str, file_hash: &str) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET file_hash = $1 WHERE id = $2")
            .bind(file_hash)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 写回实际摘要，仅适用于同一完成代和同一路径。
    pub(crate) async fn commit_task_file_hash(
        &self,
        id: &str,
        completed_at: &str,
        location: (&str, &str),
        file_hash: &str,
    ) -> Result<bool, DbError> {
        let result = sqlx::query(
            "UPDATE tasks SET file_hash = $1
             WHERE id = $2 AND status = 3 AND completed_at = $3 AND file_missing = 0
                 AND save_dir = $4 AND file_name = $5 AND is_directory = 0
                 AND NOT EXISTS (SELECT 1 FROM task_artifacts
                                 WHERE task_id = $2 AND file_name <> $5)",
        )
        .bind(file_hash)
        .bind(id)
        .bind(completed_at)
        .bind(location.0)
        .bind(location.1)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 更新任务的「文件已丢失」标志（文件跟踪）。仅当任务仍处于 completed
    /// (`status = 3`) 时生效——文件扫描的「读快照 → 异步 stat → 写回」三阶段间，
    /// 任务可能已被删除或状态变化，`WHERE id AND status = 3` 让这类竞态退化为
    /// 良性空操作，绝不复活已删除的行。返回是否真的更新了行
    /// (`rows_affected > 0`)，供调用方仅对实际变更下发事件。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run() -> Result<(), fluxdown_engine::error::DbError> {
    /// use fluxdown_engine::db::Db;
    /// let db = Db::connect("sqlite::memory:").await?;
    /// let changed = db.update_task_file_missing("task-1", true).await?;
    /// assert!(!changed); // 无此任务 → 未更新
    /// # Ok(())
    /// # }
    /// ```
    pub async fn update_task_file_missing(&self, id: &str, missing: bool) -> Result<bool, DbError> {
        let result = sqlx::query("UPDATE tasks SET file_missing = $1 WHERE id = $2 AND status = 3")
            .bind(missing as i32)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    // file_missing = 4 is an internal pre-start state, not a completed missing file.
    // Keep it through queueing, resolving and startup recovery until naming is settled.
    // The restart probes like a fresh hint-less start, so Range starts verified as it does there.
    pub(crate) async fn reset_missing_task_for_restart(
        &self,
        id: &str,
        preserve_shared_file: bool,
    ) -> Result<bool, DbError> {
        let mut tx = self.pool.begin().await?;
        let updated = sqlx::query(
            "UPDATE tasks SET status = 0, file_missing = 4, downloaded_bytes = 0, total_bytes = 0,
                 src_cdn_bytes = 0, src_proxy_bytes = 0, src_nic_bytes = 0, src_peer_bytes = 0,
                 error_message = '', completed_at = '', file_hash = '', is_directory = 0,
                 exists_decision = CASE WHEN $2 = 1 THEN $3 ELSE '' END,
                 orig_etag = '', orig_last_modified = '', range_verified = 1,
                 source_changed = 0, http_resume_identity = '', http_single_resume_bytes = 0,
                 http_checksum_discard = '',
                 http_partial_name = '', audio_partial_name = '', audio_output_name = ''
             WHERE id = $1 AND status = 3 AND (file_missing IN (1, 2) OR $2 = 1)",
        )
        .bind(id)
        .bind(i32::from(preserve_shared_file))
        .bind(crate::file_exists::ExistsDecision::Rename.as_db())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if updated == 0 {
            tx.rollback().await?;
            return Ok(false);
        }
        let raw: String = sqlx::query_scalar("SELECT edit_properties FROM tasks WHERE id = $1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        let mut properties: crate::model::TaskProperties = serde_json::from_str(&raw)
            .map_err(|error| DbError::InvalidConfig(format!("decode task properties: {error}")))?;
        if !properties.fresh_download {
            properties.fresh_download = true;
            let properties = serde_json::to_string(&properties).map_err(|error| {
                DbError::InvalidConfig(format!("encode task properties: {error}"))
            })?;
            sqlx::query("UPDATE tasks SET edit_properties = $1 WHERE id = $2")
                .bind(properties)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("DELETE FROM task_segments WHERE task_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM ed2k_blocks WHERE task_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        // The new download must not inherit registrations from the previous transfer.
        sqlx::query("DELETE FROM task_artifacts WHERE task_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        clear_hls_checkpoints(&mut tx, id).await?;
        tx.commit().await?;
        Ok(true)
    }

    /// 批量落库文件跟踪标志。`updates` 是扫描读到的行，`file_missing` 换成新判定值。
    /// 跳过非完成任务、显式清理的记录，以及扫描期间换了位置的任务（探测的是旧路径）。
    /// SQLite 在 WAL + `synchronous=NORMAL` 下提交不再逐次 fsync，但每条独立
    /// UPDATE 仍是一次隐式事务（一次 WAL 写入与写锁往返）；
    /// 外置盘掉线这类「上万条同时翻转」的场景下那是显著阻塞，还会和下载
    /// 落库抢 `busy_timeout`。整批一次 commit 把 N 次事务压成 1 次。
    ///
    /// 返回实际写入的条目，供调用方据此
    /// 下发事件与自动清理。任一条出错则整批回滚——文件跟踪是幂等的，下一轮
    /// 扫描会重新判定。
    pub async fn update_tasks_file_missing(
        &self,
        updates: &[FileTrackingRow],
    ) -> Result<Vec<(String, bool)>, DbError> {
        if updates.is_empty() {
            return Ok(Vec::new());
        }
        let mut tx = self.pool.begin().await?;
        let mut applied = Vec::with_capacity(updates.len());
        for row in updates {
            let result = sqlx::query(
                "UPDATE tasks SET file_missing = $1 WHERE id = $2 AND status = 3
                 AND save_dir = $3 AND file_name = $4 AND file_missing IN (0, 1)",
            )
            .bind(i32::from(row.file_missing))
            .bind(row.task_id.as_str())
            .bind(row.save_dir.as_str())
            .bind(row.file_name.as_str())
            .execute(&mut *tx)
            .await?;
            if result.rows_affected() > 0 {
                applied.push((row.task_id.clone(), row.file_missing));
            }
        }
        tx.commit().await?;
        Ok(applied)
    }

    /// Persists the task's user-added sources without rewriting torrent metadata.
    #[cfg(feature = "bt")]
    pub(crate) async fn set_task_web_seeds(
        &self,
        task_id: &str,
        seeds: &[String],
    ) -> Result<(), DbError> {
        let json = serde_json::to_string(seeds)
            .map_err(|error| DbError::InvalidConfig(format!("BT web seeds: {error}")))?;
        sqlx::query("UPDATE tasks SET bt_web_seeds = $1 WHERE id = $2")
            .bind(json)
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn update_task_file_info(
        &self,
        id: &str,
        file_name: &str,
        total_bytes: i64,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET file_name = $1, total_bytes = $2 WHERE id = $3")
            .bind(file_name)
            .bind(total_bytes)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// A finalizer selected a different artifact; its metadata must not retain the old digest.
    pub(crate) async fn replace_task_output(
        &self,
        id: &str,
        file_name: &str,
        total_bytes: i64,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE tasks SET file_name = $1, total_bytes = $2, name_inferred = 0, file_hash = ''
             WHERE id = $3",
        )
        .bind(file_name)
        .bind(total_bytes)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Resume-safe variant of `update_task_file_info`.
    ///
    /// Always updates `file_name`.  Whether `total_bytes` is updated depends on
    /// the *direction* and *magnitude* of the change:
    ///
    /// - `probe == stored`  → no update needed.
    ///
    /// - `probe < stored`  (file shrank on the server)
    ///   → Always update.  Keeping the old (larger) value would cause Range
    ///   requests past the server's EOF and 416 errors.
    ///
    /// - `probe > stored`  (server reports a larger file)
    ///   → Two sub-cases, distinguished by a tolerance threshold
    ///   (1 % of stored size, capped at 1 MiB, floor 1 byte):
    ///
    ///   `delta <= threshold` — CDN drift (Transfer-Encoding overhead,
    ///   dynamic header injection, signed-URL padding…).
    ///   Keep `stored` so that segment `end_byte` boundaries stay consistent.
    ///
    ///   `delta > threshold` — File genuinely grew.  Update `total_bytes` to
    ///   `probe` so the segment coordinator rebuilds segments to cover the
    ///   new tail — without this the tail would be silently truncated.
    ///
    /// Returns `(effective_total_bytes, total_bytes_was_updated)`.
    pub async fn update_task_file_info_resume(
        &self,
        id: &str,
        file_name: &str,
        probed_total_bytes: i64,
    ) -> Result<(i64, bool), DbError> {
        // 读-判-写放进同一事务，避免池化并发下的读写间隙。
        let mut tx = self.begin_write().await?;

        let stored_total: i64 = sqlx::query_scalar("SELECT total_bytes FROM tasks WHERE id = $1")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .unwrap_or(0);

        // Threshold: 1 % of stored size, capped at 1 MiB, floor 1 byte.
        // Must be kept in sync with the identical formula in
        // segment_coordinator::run_coordinated_download so both layers
        // always agree on whether a size change is "real".
        let threshold: i64 = if stored_total > 0 {
            (stored_total / 100).clamp(1, 1_048_576)
        } else {
            1
        };

        let size_changed = if stored_total == 0 {
            // First-time probe — always write the value.
            true
        } else if probed_total_bytes < stored_total {
            // File shrank — ALWAYS update to the smaller, authoritative size.
            //
            // 注意：缩小方向【不能】套用 CDN 漂移容差（这是与 grow 方向刻意
            // 不对称的设计，而非 bug）。若保留较大的 stored_total，segment
            // 协调器会算出 db_total==total_bytes（"精确匹配"）从而沿用旧分段，
            // 但末段 end_byte = stored_total-1 已越过服务器真实 EOF →
            // worker 发出越界 Range 请求 → 416 / 截断 → 续传永远失败。
            // 返回较小的 probed 值可让协调器走 db_total>total_bytes 分支，
            // validate_coverage 检出不一致并按新尺寸重建分段，从而成功。
            // （回归修复：此前一次"对称容差"改动破坏了小幅缩小的续传。）
            true
        } else if probed_total_bytes > stored_total {
            // File grew (or CDN drift).  Only treat as a genuine change
            // when the delta exceeds the CDN-drift tolerance threshold.
            // Below the threshold we preserve stored_total so that existing
            // segment end_byte boundaries stay consistent.
            let delta = probed_total_bytes - stored_total;
            delta > threshold
        } else {
            // Exact match.
            false
        };

        let effective_total = if size_changed {
            // Genuine size change (or first-time probe) — update both fields.
            sqlx::query("UPDATE tasks SET file_name = $1, total_bytes = $2 WHERE id = $3")
                .bind(file_name)
                .bind(probed_total_bytes)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            probed_total_bytes
        } else {
            // CDN drift within tolerance — only update file_name; preserve
            // existing total_bytes so that segment end_byte boundaries stay
            // consistent with what the coordinator will use.
            sqlx::query("UPDATE tasks SET file_name = $1 WHERE id = $2")
                .bind(file_name)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            stored_total
        };

        tx.commit().await?;
        Ok((effective_total, size_changed))
    }

    /// 更新任务文件名（仅当任务文件名为空时，防止覆盖用户自定义名称），同时记录名字
    /// 来源 `name_inferred`（见 schema migration 注释）。
    pub async fn update_task_file_name(
        &self,
        task_id: &str,
        file_name: &str,
        inferred: bool,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE tasks SET file_name = $1, name_inferred = $2 \
             WHERE id = $3 AND (file_name = '' OR file_name IS NULL)",
        )
        .bind(file_name)
        .bind(if inferred { 1i32 } else { 0i32 })
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 改写文件名并同时记录来源 `name_inferred`（单条 UPDATE，二者不会分离）。用户
    /// 显式改名传 `false`：完成期不再按响应证据精修。
    pub async fn set_task_file_name_with_source(
        &self,
        task_id: &str,
        file_name: &str,
        inferred: bool,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET file_name = $1, name_inferred = $2 WHERE id = $3")
            .bind(file_name)
            .bind(if inferred { 1i32 } else { 0i32 })
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub(crate) async fn rename_output_registrations(
        tx: &mut sqlx::Transaction<'_, Any>,
        task_id: &str,
        old: &Path,
        new: &Path,
    ) -> Result<(), DbError> {
        if let (Some(old), Some(new)) = (
            old.file_name().and_then(|name| name.to_str()),
            new.file_name().and_then(|name| name.to_str()),
        ) && old != new
        {
            sqlx::query(
                "UPDATE tasks SET
                     http_partial_name = CASE WHEN http_partial_name = $3 THEN $1 ELSE http_partial_name END,
                     audio_output_name = CASE WHEN audio_output_name = $3 THEN $1 ELSE audio_output_name END,
                     audio_partial_name = CASE WHEN audio_partial_name = $3 THEN $1 ELSE audio_partial_name END
                 WHERE id = $2 AND (http_partial_name = $3 OR audio_output_name = $3 OR audio_partial_name = $3)",
            )
            .bind(new)
            .bind(task_id)
            .bind(old)
            .execute(&mut **tx)
            .await?;
            sqlx::query(
                "UPDATE task_artifacts SET file_name = $1 WHERE task_id = $2 AND file_name = $3",
            )
            .bind(new)
            .bind(task_id)
            .bind(old)
            .execute(&mut **tx)
            .await?;
        }
        Ok(())
    }

    pub(crate) async fn rename_task_outputs(
        &self,
        task: &TaskInfo,
        name: &str,
        moved: &[Option<(&Path, &Path)>],
        raw_video: Option<&DashRawVideo>,
    ) -> Result<(), DbError> {
        let properties = serde_json::to_string(&task.properties)
            .map_err(|_| DbError::InvalidConfig("task properties encoding failed".into()))?;
        let task = task.task_id.as_str();
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE tasks SET file_name = $1, name_inferred = 0, exists_decision = '', edit_properties = $2 WHERE id = $3",
        )
        .bind(name)
        .bind(properties)
        .bind(task)
        .execute(&mut *tx)
        .await?;
        for &(old, new) in moved.iter().flatten() {
            Self::rename_output_registrations(&mut tx, task, old, new).await?;
        }
        if let Some(video) = raw_video {
            Self::relocate_dash_video_checkpoint(&mut tx, task, video).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// 无条件改写任务文件名，保留 `name_inferred`（引擎侧改名：启动序幕的 dedup、
    /// HLS/DASH 扩展名归一化）。来源随名字一起变时用 [`Self::set_task_file_name_with_source`]。
    pub async fn set_task_file_name(&self, task_id: &str, file_name: &str) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET file_name = $1 WHERE id = $2")
            .bind(file_name)
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub(crate) async fn record_http_partial(&self, task: &str, name: &str) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE tasks SET http_partial_name = $1, downloaded_bytes = 0, http_single_resume_bytes = 0,
                 src_cdn_bytes = 0, src_proxy_bytes = 0, src_nic_bytes = 0, src_peer_bytes = 0 WHERE id = $2",
        )
        .bind(name)
        .bind(task)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Persist a task's proxy override; an empty value follows global routing.
    pub async fn update_task_proxy(&self, id: &str, proxy_url: &str) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET proxy_url = $1 WHERE id = $2")
            .bind(proxy_url)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 记录首次下载时 probe 看到的【原始】版本标识（ETag / Last-Modified）。
    /// 仅在非续传的首次下载阶段写入，作为后续续传 If-Range 一致性校验的基准。
    pub async fn set_task_validator(
        &self,
        id: &str,
        etag: &str,
        last_modified: &str,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET orig_etag = $1, orig_last_modified = $2 WHERE id = $3")
            .bind(etag)
            .bind(last_modified)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 记录实际响应的命名证据：`name` = Content-Disposition 解出的名字（空 = 无），
    /// `mime` = Content-Type。逐字段先写者胜——多段下载每段首响应都会调用，只有
    /// 第一次写入的非空值生效。
    pub async fn record_task_response_naming(
        &self,
        id: &str,
        name: &str,
        mime: &str,
    ) -> Result<(), DbError> {
        if name.is_empty() && mime.is_empty() {
            return Ok(());
        }
        sqlx::query(
            "UPDATE tasks SET \
             resp_name = CASE WHEN resp_name = '' THEN $1 ELSE resp_name END, \
             resp_mime = CASE WHEN resp_mime = '' THEN $2 ELSE resp_mime END \
             WHERE id = $3",
        )
        .bind(name)
        .bind(mime)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 清空响应命名证据（换下载地址后旧响应不再代表新资源）。
    pub async fn clear_task_response_naming(&self, id: &str) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET resp_name = '', resp_mime = '' WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 设置任务的 resolver 插件 ID（空串 = 清除，供「忽略插件重试」逃生舱）。
    /// 仅存 ID、不存解析结果 —— 每次 start/resume 重新 resolve 是惰性防直链过期。
    /// 显式绑定即终结多插件待选（`resolver_choice_pending` 清 0）。
    pub async fn set_task_resolver(
        &self,
        id: &str,
        resolver_plugin_id: &str,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE tasks SET resolver_plugin_id = $1, resolver_choice_pending = 0 WHERE id = $2",
        )
        .bind(resolver_plugin_id)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 清除所有绑定到指定 resolver 插件的任务绑定（插件卸载时调用）。
    ///
    /// 不清则留下 orphaned 绑定：resume 时 resolver 已不存在，任务会以
    /// fail-closed 报错卡住。卸载即等价于对受影响任务批量应用「忽略插件、
    /// 按原始链接重跑」逃生舱。多插件待选任务例外：绑定只是回退值，起跑时会在
    /// 剩余候选里重新选择，清空反而会让它绕过仍能处理该链接的插件。返回受影响任务数。
    pub async fn clear_tasks_resolver(&self, resolver_plugin_id: &str) -> Result<u64, DbError> {
        let r = sqlx::query(
            "UPDATE tasks SET resolver_plugin_id = '' \
             WHERE resolver_plugin_id = $1 AND resolver_choice_pending = 0",
        )
        .bind(resolver_plugin_id)
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected())
    }

    /// 设置任务的二段解析标识（不透明字符串，专用 getter
    /// [`Self::get_task_resolver_item`]，不进 [`TaskInfo`]，与
    /// `resolver_plugin_id`/[`Self::set_task_resolver`] 惯例一致）。
    pub async fn set_task_resolver_item(
        &self,
        task_id: &str,
        resolver_item: &str,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET resolver_item = $1 WHERE id = $2")
            .bind(resolver_item)
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 标记任务为无人值守创建（只置 1，不提供回退——任务级创建时决策）。
    pub async fn set_task_unattended(&self, task_id: &str) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET unattended = 1 WHERE id = $1")
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 写入逐任务「文件已存在」决定；空串 = 清除。
    pub async fn set_exists_decision(&self, task_id: &str, decision: &str) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET exists_decision = $1 WHERE id = $2")
            .bind(decision)
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 持久化单个任务的分类与归档路由选择。
    pub async fn set_task_category_route(&self, id: &str, route: &str) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET category_route = $1 WHERE id = $2")
            .bind(route)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 浏览器代管任务的成品是否已在记录的位置。没落位时该位置只是期望值，不归任务所有
    /// （[`crate::model::FileClearState::RestartPending`]）。
    pub(crate) async fn set_browser_output_placed(
        &self,
        task_id: &str,
        placed: bool,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET file_missing = $1 WHERE id = $2")
            .bind(if placed { 0 } else { 4 })
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 产物移入分类目录后同步任务位置（单条 UPDATE，目录与文件名不会分离）。
    /// 返回任务行是否还在。
    pub async fn set_task_location(
        &self,
        id: &str,
        save_dir: &str,
        file_name: &str,
    ) -> Result<bool, DbError> {
        let updated = sqlx::query("UPDATE tasks SET save_dir = $1, file_name = $2 WHERE id = $3")
            .bind(save_dir)
            .bind(file_name)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(updated.rows_affected() > 0)
    }

    /// 解析插件给出磁力链接：任务从此就是磁力任务，原链接留作展示来源。
    ///
    /// 做种、删除、改属性都按 `url` 判断是不是 BT，只在内存里换地址会让它们认错协议。
    /// 磁力链接不会过期，不必再绑定插件；`resolver_item` 保留，用来区分同一分享的不同条目。
    /// 先前按直链下载的进度一并作废，残片由调用方删除。重新下载的「尚未命名」标记与「文件已存在」
    /// 的选择也在此清除：BT 不处理它们，留着会让成品没有归属。
    #[cfg(feature = "plugins")]
    pub(crate) async fn adopt_resolved_magnet(
        &self,
        task_id: &str,
        magnet: &str,
    ) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE tasks SET url = $1,
                 origin_url = CASE WHEN origin_url = '' THEN url ELSE origin_url END,
                 audio_url = '', request_method = '', file_missing = 0, exists_decision = '',
                 downloaded_bytes = 0, total_bytes = 0,
                 src_cdn_bytes = 0, src_proxy_bytes = 0, src_nic_bytes = 0, src_peer_bytes = 0,
                 source_changed = 0, http_resume_identity = '', http_single_resume_bytes = 0,
                 http_checksum_discard = '',
                 http_partial_name = '', audio_partial_name = '', audio_output_name = '',
                 resolver_plugin_id = '', resolver_choice_pending = 0
             WHERE id = $2",
        )
        .bind(magnet)
        .bind(task_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM task_segments WHERE task_id = $1")
            .bind(task_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM ed2k_blocks WHERE task_id = $1")
            .bind(task_id)
            .execute(&mut *tx)
            .await?;
        clear_hls_checkpoints(&mut tx, task_id).await?;
        tx.commit().await?;
        Ok(())
    }

    /// 写入展示用的原始来源链接（`url` 被换成本地哨兵时的补偿）。
    pub async fn set_task_origin_url(&self, task_id: &str, origin: &str) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET origin_url = $1 WHERE id = $2")
            .bind(origin)
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Drop the obsolete plan or HTML prefix when restarting a changed source.
    pub(crate) async fn reset_http_source_change_for_restart(
        &self,
        task_id: &str,
        file_name: &str,
        total_bytes: i64,
    ) -> Result<bool, DbError> {
        let mut tx = self.begin_write().await?;
        let result = sqlx::query(
            "UPDATE tasks SET source_changed = 0, http_resume_identity = '', downloaded_bytes = 0,
                 file_name = $2, total_bytes = $3, orig_etag = '', orig_last_modified = '',
                 src_cdn_bytes = 0, src_proxy_bytes = 0, src_nic_bytes = 0, src_peer_bytes = 0, http_single_resume_bytes = 0
             WHERE id = $1 AND source_changed = 1
                 AND (html_only <> 0 OR http_single_resume_bytes = 0)
                 AND NOT EXISTS (
                     SELECT 1 FROM task_segments WHERE task_id = $1 AND downloaded_bytes > 0
                 )",
        )
        .bind(task_id)
        .bind(file_name)
        .bind(total_bytes)
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() != 1 {
            return Ok(false);
        }
        sqlx::query("DELETE FROM task_segments WHERE task_id = $1")
            .bind(task_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// 更换任务下载源地址并保留断点。新地址是显式直链，不重放原地址的解析器或请求体。
    pub async fn update_task_url(&self, task_id: &str, url: &str) -> Result<(), DbError> {
        self.replace_task_sources(task_id, url, None).await
    }

    pub(crate) async fn replace_task_sources(
        &self,
        task_id: &str,
        url: &str,
        audio: Option<&str>,
    ) -> Result<(), DbError> {
        // Unattended also controls non-interactive downloads (including RSS).
        // Revoking cloud ownership must not change that independent policy.
        sqlx::query(
            "UPDATE tasks SET url = $1, audio_url = COALESCE($3, audio_url),
                 hls_hint = 0, source_changed = CASE WHEN hls_hint <> 0 OR source_changed = 2 OR EXISTS (
                     SELECT 1 FROM config WHERE key IN ('hls_resume_' || $2, 'hls_audio_resume_' || $2)
                 ) THEN 2 ELSE 1 END, offline_renewal_revoked = 1,
                 offline_failure_revision = CASE WHEN unattended <> 0 AND status = 4
                     THEN offline_failure_revision + 1 ELSE offline_failure_revision END,
                 offline_failure_audio = 0,
                 http_resume_identity = CASE WHEN request_method <> '' THEN '!' ELSE http_resume_identity END,
                 request_method = '', resolver_plugin_id = '', offline_delivery = '' WHERE id = $2",
        )
        .bind(url)
        .bind(task_id)
        .bind(audio)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Install issued addresses and invalidate the replaced track's checkpoints
    /// in one commit. Only audio-only renewals retain the published video.
    pub(crate) async fn reset_offline_delivery(
        &self,
        id: &str,
        expected_revision: i64,
        url: &str,
        audio_url: &str,
        delivery: &str,
        retained: Option<(i64, &str)>,
    ) -> Result<bool, DbError> {
        let (video_bytes, cleanup) = retained.unzip();
        let mut tx = self.pool.begin().await?;
        let updated = sqlx::query(
            "UPDATE tasks SET url = $1, audio_url = $2, offline_delivery = $3,
                 status = 0, file_missing = $5, downloaded_bytes = $6,
                 total_bytes = CASE WHEN $5 = 4 THEN 0 ELSE total_bytes END,
                 src_cdn_bytes = 0, src_proxy_bytes = 0, src_nic_bytes = 0, src_peer_bytes = 0,
                 offline_failure_audio = 0,
                 error_message = '', completed_at = '', file_hash = '', exists_decision = 'rename',
                 cookies = '', referrer = '', extra_headers = '', request_method = '',
                 orig_etag = '', orig_last_modified = '', range_verified = 1, resolver_plugin_id = '',
                 source_changed = 0, http_resume_identity = '', http_single_resume_bytes = 0,
                 http_checksum_discard = '',
                 resp_name = '', resp_mime = '',
                 http_partial_name = '', audio_partial_name = '', audio_output_name = '',
                 offline_audio_cleanup = $8
             WHERE id = $4 AND status = 4 AND error_message <> '' AND offline_failure_revision = $7
               AND unattended <> 0 AND offline_renewal_revoked = 0 AND offline_audio_cleanup = ''",
        )
        .bind(url)
        .bind(audio_url)
        .bind(delivery)
        .bind(id)
        .bind(if video_bytes.is_some() { 0 } else { 4 })
        .bind(video_bytes.unwrap_or(0))
        .bind(expected_revision)
        .bind(cleanup.unwrap_or_default())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if updated == 0 {
            return Ok(false);
        }
        sqlx::query("DELETE FROM task_segments WHERE task_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        if video_bytes.is_none() {
            sqlx::query("DELETE FROM task_artifacts WHERE task_id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            clear_hls_checkpoints(&mut tx, id).await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    /// [`Self::settle_ftp_source_change`] 是否会重置进度。旧残片要在重置落库前删掉：
    /// 重置之后就认不出残片属于旧文件了。
    pub(crate) async fn ftp_source_replaced(
        &self,
        task_id: &str,
        probed_total_bytes: i64,
        probed_last_modified: &str,
    ) -> Result<bool, DbError> {
        let row = sqlx::query(
            "SELECT source_changed, total_bytes, orig_last_modified FROM tasks WHERE id = $1",
        )
        .bind(task_id)
        .fetch_optional(&self.pool)
        .await?;
        row.map_or(Ok(false), |row| {
            ftp_row_replaced(&row, probed_total_bytes, probed_last_modified)
        })
    }

    /// FTP 续传前比对已知大小与修改时间：换了链接，或同一路径的文件在暂停期间被替换，
    /// 都要重置进度。
    pub(crate) async fn settle_ftp_source_change(
        &self,
        task_id: &str,
        probed_total_bytes: i64,
        probed_last_modified: &str,
    ) -> Result<bool, DbError> {
        let mut tx = self.begin_write().await?;
        let row = sqlx::query(
            "SELECT source_changed, total_bytes, orig_last_modified FROM tasks WHERE id = $1",
        )
        .bind(task_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            tx.commit().await?;
            return Ok(false);
        };
        let flagged: i32 = row.try_get("source_changed")?;
        let replaced = ftp_row_replaced(&row, probed_total_bytes, probed_last_modified)?;
        if replaced {
            sqlx::query("DELETE FROM task_segments WHERE task_id = $1")
                .bind(task_id)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "UPDATE tasks SET downloaded_bytes = 0, http_single_resume_bytes = 0, total_bytes = $1,
                     src_cdn_bytes = 0, src_proxy_bytes = 0, src_nic_bytes = 0, src_peer_bytes = 0,
                     source_changed = 0
                 WHERE id = $2",
            )
            .bind(probed_total_bytes)
            .bind(task_id)
            .execute(&mut *tx)
            .await?;
        } else if flagged == 1 {
            sqlx::query("UPDATE tasks SET source_changed = 0 WHERE id = $1")
                .bind(task_id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(replaced)
    }

    /// 原 HLS 地址已确认换成普通文件，原子清除旧分片和 HTTP 续传证据。
    pub async fn settle_source_change(
        &self,
        task_id: &str,
        probed_total_bytes: i64,
    ) -> Result<bool, DbError> {
        let mut tx = self.begin_write().await?;
        let changed = sqlx::query(
            "UPDATE tasks SET downloaded_bytes = 0, http_single_resume_bytes = 0, total_bytes = $1,
                 src_cdn_bytes = 0, src_proxy_bytes = 0, src_nic_bytes = 0, src_peer_bytes = 0,
                 http_resume_identity = '', orig_etag = '', orig_last_modified = '',
                 hls_hint = 0, source_changed = 0
             WHERE id = $2 AND source_changed = 2",
        )
        .bind(probed_total_bytes)
        .bind(task_id)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if changed {
            clear_hls_checkpoints(&mut tx, task_id).await?;
            sqlx::query("DELETE FROM task_segments WHERE task_id = $1")
                .bind(task_id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(changed)
    }

    /// 写入 `ProxyMode::Auto` 的任务级最终链路标签（wire 值见
    /// `auto_proxy::route`；空 = 非 Auto 模式）。任务启动时由 manager
    /// 重写基线，运行中主导链路变化由 coordinator 多路径调度更新。
    pub async fn set_task_auto_route(&self, task_id: &str, route: &str) -> Result<(), DbError> {
        // All route publishers, including live multipath changes, pass this boundary.
        // A failed persistence attempt does not undo the transport switch.
        self.speed_history_live().route_changed(task_id).await;
        sqlx::query("UPDATE tasks SET auto_route = $1 WHERE id = $2")
            .bind(route)
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}
