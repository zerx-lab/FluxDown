//! 分段进度与续传身份。

use super::Backend;
use super::Db;
use super::numbered_placeholders;
use crate::error::DbError;
use crate::model::SegmentDetail;
use futures_util::TryStreamExt;
use sqlx::AssertSqlSafe;
use sqlx::Row;
use sqlx::any::AnyRow;
use std::collections::HashMap;
use std::path::PathBuf;

pub struct SegmentInfo {
    pub index: i32,
    pub start_byte: i64,
    pub end_byte: i64,
    pub downloaded_bytes: i64,
    /// 含有其他用户设备提供、尚未经整文件校验的数据。
    pub from_peer: bool,
}

pub(crate) struct SegmentDistribution {
    pub video: Option<PathBuf>,
    pub segments: Vec<SegmentDetail>,
}

impl SegmentDistribution {
    fn new(row: &AnyRow) -> Result<Self, sqlx::Error> {
        let name: &str = row.try_get("video_name")?;
        let dir: &str = row.try_get("video_dir")?;
        Ok(Self {
            video: (!name.is_empty()).then(|| PathBuf::from(dir).join(name)),
            segments: Vec::new(),
        })
    }

    fn push(&mut self, row: &AnyRow) -> Result<(), sqlx::Error> {
        self.segments.push(SegmentDetail {
            index: row.try_get("segment_index")?,
            start_byte: row.try_get("start_byte")?,
            end_byte: row.try_get("end_byte")?,
            downloaded_bytes: row.try_get("downloaded_bytes")?,
        });
        Ok(())
    }
}

impl Db {
    /// 以已落库的分段进度回写任务级 `downloaded_bytes`（单调，只前进）。
    ///
    /// 多段下载在运行期只按 `DB_SAVE_INTERVAL_SECS` 周期写任务级进度，而暂停 /
    /// 取消时 worker 会 fsync 后把每段最终偏移写进 `task_segments`。暂停终态帧与
    /// 重启后的列表都读 `tasks.downloaded_bytes`，若不在下载器退出前对齐，就会
    /// 显示上一个周期的旧值（开始几秒内暂停即为 0%）。
    ///
    /// 一条语句内聚合 + 写入（主键前缀索引，≤ 512 行），不把段行搬进内存；
    /// `segments_epoch` 守卫使被新 spawn 夺权后的旧下载器 0 行生效。与
    /// `delete_segments`（同事务删段 + 进度归零）并发时不得
    /// 出现「读到删前段和、写在归零之后」：SQLite 单语句天然原子；pg 读已提交
    /// 下子查询快照早于行锁，故先 `FOR UPDATE` 锁任务行，再以锁后的新快照聚合。
    pub async fn sync_task_progress_from_segments(
        &self,
        id: &str,
        epoch: i64,
    ) -> Result<(), DbError> {
        match self.backend {
            Backend::Sqlite => {
                sqlx::query(
                    "UPDATE tasks SET downloaded_bytes = MAX(downloaded_bytes,
                         (SELECT COALESCE(SUM(downloaded_bytes), 0)
                            FROM task_segments WHERE task_id = $1))
                     WHERE id = $1 AND segments_epoch = $2",
                )
                .bind(id)
                .bind(epoch)
                .execute(&self.pool)
                .await?;
            }
            Backend::Postgres => {
                let mut tx = self.pool.begin().await?;
                sqlx::query("SELECT 1 FROM tasks WHERE id = $1 FOR UPDATE")
                    .bind(id)
                    .fetch_optional(&mut *tx)
                    .await?;
                sqlx::query(
                    "UPDATE tasks SET downloaded_bytes = GREATEST(downloaded_bytes,
                         (SELECT COALESCE(SUM(downloaded_bytes), 0)::BIGINT
                            FROM task_segments WHERE task_id = $1))
                     WHERE id = $1 AND segments_epoch = $2",
                )
                .bind(id)
                .bind(epoch)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
            }
        }
        Ok(())
    }

    pub async fn insert_segments(
        &self,
        task_id: &str,
        segments: &[(i32, i64, i64)],
    ) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        for (index, start, end) in segments {
            sqlx::query(
                "INSERT INTO task_segments (task_id, segment_index, start_byte, end_byte, downloaded_bytes)
                 VALUES ($1, $2, $3, $4, 0)",
            )
            .bind(task_id)
            .bind(*index)
            .bind(*start)
            .bind(*end)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn has_segment_checkpoint(&self, task_id: &str) -> Result<bool, DbError> {
        let found: i32 = sqlx::query_scalar(
            "SELECT CASE WHEN EXISTS (SELECT 1 FROM task_segments WHERE task_id = $1)
             THEN 1 ELSE 0 END",
        )
        .bind(task_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(found != 0)
    }

    pub(crate) async fn has_written_segment_checkpoint(
        &self,
        task_id: &str,
    ) -> Result<bool, DbError> {
        let found: i32 = sqlx::query_scalar(
            "SELECT CASE WHEN EXISTS (
                 SELECT 1 FROM task_segments WHERE task_id = $1 AND downloaded_bytes > 0
             ) THEN 1 ELSE 0 END",
        )
        .bind(task_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(found != 0)
    }

    /// 分布图只需要段坐标与轨对的视频路径，不读取完整任务或分段来源。
    pub(crate) async fn segment_distributions<'a>(
        &self,
        ids: impl ExactSizeIterator<Item = &'a str>,
    ) -> Result<HashMap<String, Result<SegmentDistribution, sqlx::Error>>, DbError> {
        let sql = format!(
            "SELECT s.task_id, s.segment_index, s.start_byte, s.end_byte, s.downloaded_bytes,
                    CASE WHEN t.audio_url <> '' THEN t.file_name ELSE '' END AS video_name,
                    CASE WHEN t.audio_url <> '' THEN t.save_dir ELSE '' END AS video_dir
             FROM task_segments s JOIN tasks t ON t.id = s.task_id
             WHERE s.task_id IN ({}) ORDER BY s.task_id, s.segment_index",
            numbered_placeholders(ids.len())
        );
        let mut query = sqlx::query(AssertSqlSafe(sql));
        for id in ids {
            query = query.bind(id);
        }
        let mut rows = query.fetch(&self.pool);
        let mut groups = HashMap::new();
        while let Some(row) = rows.try_next().await? {
            let id: &str = row.try_get("task_id")?;
            let group = match groups.get_mut(id) {
                Some(group) => group,
                None => groups
                    .entry(id.to_owned())
                    .or_insert_with(|| SegmentDistribution::new(&row)),
            };
            // 坏行只使该任务的分布图失效，不能发半份或丢掉同批其他任务。
            if let Ok(distribution) = group
                && let Err(error) = distribution.push(&row)
            {
                *group = Err(error);
            }
        }
        Ok(groups)
    }

    pub async fn load_segments(&self, task_id: &str) -> Result<Vec<SegmentInfo>, DbError> {
        let rows = sqlx::query(
            "SELECT segment_index, start_byte, end_byte, downloaded_bytes, peer_content
             FROM task_segments WHERE task_id = $1 ORDER BY segment_index",
        )
        .bind(task_id)
        .fetch_all(&self.pool)
        .await?;
        let mut segs = Vec::with_capacity(rows.len());
        for row in &rows {
            segs.push(SegmentInfo {
                index: row.try_get("segment_index")?,
                start_byte: row.try_get("start_byte")?,
                end_byte: row.try_get("end_byte")?,
                downloaded_bytes: row.try_get("downloaded_bytes")?,
                from_peer: !row.try_get::<String, _>("peer_content")?.is_empty(),
            });
        }
        Ok(segs)
    }

    pub async fn update_segment_progress(
        &self,
        task_id: &str,
        segment_index: i32,
        downloaded_bytes: i64,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE task_segments SET downloaded_bytes = $1
             WHERE task_id = $2 AND segment_index = $3",
        )
        .bind(downloaded_bytes)
        .bind(task_id)
        .bind(segment_index)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 写入当前 spawn 的段行布局属主令牌。多段下载 spawn 起飞时【先于】任何
    /// 段行加载/建行调用（顺序即正确性：先夺主权，旧 spawn 的迟到写从这一刻
    /// 起全部失效，不存在"重建后、夺权前"的空窗）。
    pub async fn set_segments_epoch(&self, task_id: &str, epoch: i64) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET segments_epoch = $1 WHERE id = $2")
            .bind(epoch)
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// worker 侧的段进度写入：spawn 属主令牌 + `start_byte` 匹配双守卫 + 段长钳制。
    ///
    /// 防三类竞态污染：
    /// (1) 快速 pause→resume 后，旧 spawn 迟到的写入落到新布局的段行——
    ///     `segments_epoch` 存在性守卫使其 0 行受影响（含 start_byte 恒为 0、
    ///     单靠边界匹配无法区分的段 0），该类静默空洞窗口彻底关闭；
    /// (2) 同 spawn 内布局漂移的防御性兜底——`start_byte` 匹配；
    /// (3) 写入值超过当前段长——CASE 钳制。
    /// coordinator 侧的权威写入（`persist_split`/`flush_segments_progress`）
    /// 在事件循环内串行执行、无跨 spawn 竞态，不经此守卫。
    pub async fn update_segment_progress_bounded(
        &self,
        task_id: &str,
        segment_index: i32,
        downloaded_bytes: i64,
        start_byte: i64,
        epoch: i64,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE task_segments SET downloaded_bytes = CASE
                 WHEN $1 > end_byte - start_byte + 1 THEN end_byte - start_byte + 1
                 ELSE $1 END
             WHERE task_id = $2 AND segment_index = $3 AND start_byte = $4
               AND EXISTS (SELECT 1 FROM tasks WHERE id = $5 AND segments_epoch = $6)",
        )
        .bind(downloaded_bytes)
        .bind(task_id)
        .bind(segment_index)
        .bind(start_byte)
        .bind(task_id)
        .bind(epoch)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 批量段进度写入（单事务）：每行复用 [`Self::update_segment_progress_bounded`]
    /// 的 WHERE 守卫语义（epoch 存在性 + `start_byte` 匹配 + 段长钳制）。
    ///
    /// `rows` 为 `(segment_index, downloaded_bytes, start_byte)`；空切片为 no-op。
    /// coordinator 周期/退出抽干 durable 水位时调用；完成写仍走单行 bounded。
    pub(crate) async fn update_segments_progress_batch(
        &self,
        task_id: &str,
        epoch: i64,
        rows: &[(i32, i64, i64)],
    ) -> Result<(), DbError> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;
        for (seg_idx, dl_bytes, start_byte) in rows {
            sqlx::query(
                "UPDATE task_segments SET downloaded_bytes = CASE
                     WHEN $1 > end_byte - start_byte + 1 THEN end_byte - start_byte + 1
                     WHEN downloaded_bytes > $1 THEN downloaded_bytes
                     ELSE $1 END
                 WHERE task_id = $2 AND segment_index = $3 AND start_byte = $4
                   AND EXISTS (SELECT 1 FROM tasks WHERE id = $5 AND segments_epoch = $6)",
            )
            .bind(*dl_bytes)
            .bind(task_id)
            .bind(*seg_idx)
            .bind(*start_byte)
            .bind(task_id)
            .bind(epoch)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Flush final downloaded_bytes for all segments in a single transaction.
    /// Used by the coordinator after download completes to ensure DB reflects
    /// the authoritative in-memory state (capped to segment size, no overshoot).
    pub async fn flush_segments_progress(
        &self,
        task_id: &str,
        updates: Vec<(i32, i64)>, // (segment_index, downloaded_bytes)
    ) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        for (seg_idx, dl_bytes) in &updates {
            sqlx::query(
                "UPDATE task_segments SET downloaded_bytes = $1
                 WHERE task_id = $2 AND segment_index = $3",
            )
            .bind(*dl_bytes)
            .bind(task_id)
            .bind(*seg_idx)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Reset all segment progress for a task back to zero.
    pub async fn reset_segments_progress(&self, task_id: &str) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE task_segments SET downloaded_bytes = 0, peer_content = '' WHERE task_id = $1",
        )
        .bind(task_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE tasks SET downloaded_bytes = 0, http_single_resume_bytes = 0,
                 http_resume_identity = '', src_cdn_bytes = 0, src_proxy_bytes = 0, src_nic_bytes = 0, src_peer_bytes = 0
             WHERE id = $1",
        )
        .bind(task_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// 标记分段含有其他用户设备提供的数据，`content` 是它们的文件标识；须先于写入这些数据。
    pub(crate) async fn mark_segment_from_peer(
        &self,
        task_id: &str,
        segment_index: i32,
        content: &str,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE task_segments SET peer_content = $1 WHERE task_id = $2 AND segment_index = $3",
        )
        .bind(content)
        .bind(task_id)
        .bind(segment_index)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 清除标记：`segment_index` 为空 = 整个文件已通过校验，否则该分段没有写入对端数据。
    pub(crate) async fn unmark_peer_segments(
        &self,
        task_id: &str,
        segment_index: Option<i32>,
    ) -> Result<(), DbError> {
        let query = match segment_index {
            Some(index) => sqlx::query(
                "UPDATE task_segments SET peer_content = '' WHERE task_id = $1 AND segment_index = $2",
            )
            .bind(task_id)
            .bind(index),
            None => sqlx::query("UPDATE task_segments SET peer_content = '' WHERE task_id = $1")
                .bind(task_id),
        };
        query.execute(&self.pool).await?;
        Ok(())
    }

    /// 把一个已完成的对端分段并入紧邻其前的另一个，单事务提交，不留重叠或缺口。
    pub(crate) async fn join_peer_segments(
        &self,
        task_id: &str,
        kept: i32,
        end_byte: i64,
        absorbed: i32,
    ) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM task_segments WHERE task_id = $1 AND segment_index = $2")
            .bind(task_id)
            .bind(absorbed)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE task_segments SET end_byte = $1, downloaded_bytes = $1 - start_byte + 1
             WHERE task_id = $2 AND segment_index = $3",
        )
        .bind(end_byte)
        .bind(task_id)
        .bind(kept)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// 含有对端数据的分段，以及它们的文件标识。
    pub(crate) async fn peer_segments(&self, task_id: &str) -> Result<Vec<(i32, String)>, DbError> {
        Ok(sqlx::query_as(
            "SELECT segment_index, peer_content FROM task_segments WHERE task_id = $1 AND peer_content <> ''",
        )
        .bind(task_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// 作废全部含有对端数据的分段，其余进度保留；任务级进度随之回退。
    pub(crate) async fn reset_peer_segments(&self, task_id: &str) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE task_segments SET downloaded_bytes = 0, peer_content = ''
             WHERE task_id = $1 AND peer_content <> ''",
        )
        .bind(task_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE tasks SET src_peer_bytes = 0, downloaded_bytes =
                 (SELECT CAST(COALESCE(SUM(downloaded_bytes), 0) AS BIGINT)
                    FROM task_segments WHERE task_id = $1)
             WHERE id = $1",
        )
        .bind(task_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Update the segment count for a task (e.g. after dynamic calculation).
    pub async fn update_task_segments(&self, id: &str, segments: i32) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET segments = $1 WHERE id = $2")
            .bind(segments)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Insert or replace a single segment row (used by dynamic segment coordinator).
    ///
    /// This is the upsert counterpart to `insert_segments` — it handles a single
    /// segment that may or may not already exist in the DB.
    pub async fn upsert_segment(
        &self,
        task_id: &str,
        segment_index: i32,
        start_byte: i64,
        end_byte: i64,
        downloaded_bytes: i64,
    ) -> Result<(), DbError> {
        // Atomic DELETE + INSERT inside a transaction.
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM task_segments WHERE task_id = $1 AND segment_index = $2")
            .bind(task_id)
            .bind(segment_index)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO task_segments (task_id, segment_index, start_byte, end_byte, downloaded_bytes)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(task_id)
        .bind(segment_index)
        .bind(start_byte)
        .bind(end_byte)
        .bind(downloaded_bytes)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// 设置任务的 Range 能力验证标记（见 schema migration 注释）。
    pub async fn set_task_range_verified(&self, id: &str, verified: bool) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET range_verified = $1 WHERE id = $2")
            .bind(if verified { 1i32 } else { 0i32 })
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 读取任务的 Range 能力验证标记。任务不存在/旧库默认视为已验证（true），
    /// 保证 probe 任务与升级前创建的任务行为完全不变。
    pub async fn get_task_range_verified(&self, id: &str) -> Result<bool, DbError> {
        let row = sqlx::query("SELECT range_verified FROM tasks WHERE id = $1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row
            .map(|r| r.try_get::<i32, _>("range_verified").unwrap_or(1) != 0)
            .unwrap_or(true))
    }

    /// Get the configured segment count for a task from the tasks table.
    /// Errors when the task does not exist (mirrors historical behaviour).
    pub async fn get_task_segments(&self, id: &str) -> Result<i32, DbError> {
        let seg: i32 = sqlx::query_scalar("SELECT segments FROM tasks WHERE id = $1")
            .bind(id)
            .fetch_one(&self.pool)
            .await?;
        Ok(seg)
    }

    pub(crate) async fn http_resume_identity(&self, task_id: &str) -> Result<String, DbError> {
        Ok(
            sqlx::query_scalar("SELECT http_resume_identity FROM tasks WHERE id = $1")
                .bind(task_id)
                .fetch_optional(&self.pool)
                .await?
                .unwrap_or_default(),
        )
    }

    /// A checkpoint is usable only if all contributing responses agree. `!` is
    /// sticky until its checkpoint is discarded; legacy evidence is not backfilled.
    pub(crate) async fn record_http_resume_identity(
        &self,
        task_id: &str,
        identity: &str,
        starts_from_zero: bool,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE tasks SET http_resume_identity = CASE
                 WHEN $3 = 1 THEN $1
                 WHEN http_resume_identity = '' AND downloaded_bytes = 0 AND http_single_resume_bytes = 0
                     AND NOT EXISTS (SELECT 1 FROM task_segments WHERE task_id = $2 AND downloaded_bytes > 0)
                     THEN $1 ELSE '!' END,
                 http_single_resume_bytes = CASE WHEN $3 = 1 THEN 0 ELSE http_single_resume_bytes END
             WHERE id = $2 AND ($3 = 1 OR (http_resume_identity <> $1 AND http_resume_identity <> '!'))",
        )
        .bind(identity)
        .bind(task_id)
        .bind(i32::from(starts_from_zero))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 任务是否带未结算的换源标记；任务不存在为 `false`。
    pub async fn task_source_changed(&self, task_id: &str) -> Result<bool, DbError> {
        let flag: Option<i32> =
            sqlx::query_scalar("SELECT source_changed FROM tasks WHERE id = $1")
                .bind(task_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(flag.is_some_and(|flag| flag != 0))
    }
}
