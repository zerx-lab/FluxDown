//! RSS 来源、条目与去重记录。

use super::Db;
use super::delete::delete_inline_credential;
use crate::error::DbError;
use crate::model::RssItemInfo;
use crate::model::RssItemStatus;
use crate::model::RssSourceInfo;
use sqlx::Row;
use sqlx::any::AnyRow;
use std::collections::HashSet;

pub(super) const RSS_TASK_REMOVED: &str = "task_removed";

/// 把 `AnyRow` 映射为 [`RssItemInfo`]（三处条目查询共用，列清单必须一致）。
pub(super) fn rss_item_from_row(row: &AnyRow) -> Result<RssItemInfo, sqlx::Error> {
    Ok(RssItemInfo {
        source_id: row.try_get("source_id")?,
        guid: row.try_get("guid")?,
        title: row.try_get("title").unwrap_or_default(),
        link: row.try_get("link").unwrap_or_default(),
        image_urls: row
            .try_get::<Option<String>, _>("image_urls")?
            .map(|json| serde_json::from_str(&json))
            .transpose()
            .map_err(|e| sqlx::Error::ColumnDecode {
                index: "image_urls".into(),
                source: Box::new(e),
            })?,
        enclosure_url: row.try_get("enclosure_url").unwrap_or_default(),
        resolver_item: row.try_get("resolver_item").unwrap_or_default(),
        enclosure_type: row.try_get("enclosure_type").unwrap_or_default(),
        enclosure_length: row.try_get("enclosure_length").unwrap_or(0),
        pub_date: row.try_get("pub_date").unwrap_or(0),
        fetched_at: row.try_get("fetched_at").unwrap_or(0),
        status: RssItemStatus::from_i32(row.try_get("status").unwrap_or(0)),
        task_id: row.try_get("task_id").unwrap_or_default(),
        episode_key: row.try_get("episode_key").unwrap_or_default(),
        reason: row.try_get("reason").unwrap_or_default(),
    })
}

impl Db {
    pub(super) async fn delete_task_with_rss_reason(
        &self,
        id: &str,
        reason: &str,
    ) -> Result<Vec<String>, DbError> {
        // RAII 事务：任何 `?` 提前返回时 Drop 自动 ROLLBACK，不会泄漏事务。
        let mut tx = self.pool.begin().await?;
        // 1 = system-removed duplicate, 2 = live rule refusal. User deletion keeps only the key.
        sqlx::query("UPDATE drop_folder_receipts SET conflict=$1 WHERE task_id=$2 AND bt=1")
            .bind(i32::from(reason == "duplicate_torrent"))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM task_segments WHERE task_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM torrent_files WHERE task_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM task_artifacts WHERE task_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        // Completion journals and HLS checkpoints belong to this task.
        sqlx::query(
            "DELETE FROM config WHERE key IN ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
        )
        .bind(format!("{}{id}", super::BT_MOVE_JOURNAL_PREFIX))
        .bind(format!("bt_completion_top_{id}"))
        .bind(format!("{}{id}", super::LANDED_OUTPUT_PREFIX))
        .bind(format!("{}{id}", super::BT_PENDING_ARCHIVE_PREFIX))
        .bind(format!("bt_completion_flat_{id}"))
        .bind(format!("hls_resume_{id}"))
        .bind(format!("hls_audio_resume_{id}"))
        .bind(format!("hls_filter_{id}"))
        .bind(format!("hls_audio_filter_{id}"))
        .bind(format!("{}{id}", super::EDIT_JOURNAL_PREFIX))
        .bind(super::recording::key(id))
        .execute(&mut *tx)
        .await?;
        // 已下载条目变为已读，而非 New：否则下一轮抓取会自动重新派发。
        // 已忽略/过滤等状态原样保留，只清除无效任务回链；与任务删除同事务。
        let mut affected_sources: Vec<String> = sqlx::query_scalar(
            "UPDATE rss_items SET status = CASE WHEN status = $1 THEN $2 ELSE status END, \
             reason = CASE WHEN status = $1 THEN $3 ELSE reason END, \
             task_id = '' WHERE task_id = $4 RETURNING source_id",
        )
        .bind(RssItemStatus::Downloaded.as_i32())
        .bind(RssItemStatus::Ignored.as_i32())
        .bind(reason)
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        let properties: Option<Option<String>> = sqlx::query_scalar(
            "DELETE FROM tasks WHERE id = $1 RETURNING NULLIF(edit_properties, '{}')",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(properties) = properties.flatten() {
            delete_inline_credential(&mut tx, &properties).await?;
        }
        super::subscriptions::collect_logins(&mut tx).await?;
        let receipt = self.remux_scratch_for_tasks(&mut tx, &[id]).await?;
        tx.commit().await?;
        self.reclaim_remux_scratch(receipt).await;
        affected_sources.sort_unstable();
        affected_sources.dedup();
        Ok(affected_sources)
    }

    // -----------------------------------------------------------------------
    // RSS subscription CRUD（`rss_sources` / `rss_items`）
    // -----------------------------------------------------------------------

    /// 插入一条订阅。`source.source_id` 由调用方生成（UUID）。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run() -> Result<(), fluxdown_engine::error::DbError> {
    /// use fluxdown_engine::db::Db;
    /// use fluxdown_engine::model::RssSourceInfo;
    ///
    /// let db = Db::connect("sqlite::memory:").await?;
    /// db.insert_rss_source(&RssSourceInfo {
    ///     source_id: "s1".to_string(),
    ///     url: "https://mikanani.me/RSS/MyBangumi?token=x".to_string(),
    ///     ..Default::default()
    /// })
    /// .await?;
    /// assert_eq!(db.load_all_rss_sources().await?.len(), 1);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn insert_rss_source(&self, source: &RssSourceInfo) -> Result<(), DbError> {
        self.insert_rss_sources(std::slice::from_ref(source)).await
    }

    pub(crate) async fn insert_rss_sources(
        &self,
        sources: &[RssSourceInfo],
    ) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        for source in sources {
            super::subscriptions::activate(&mut tx, source).await?;
            super::subscription_scope::configure(&mut tx, source).await?;
            sqlx::query(
            "INSERT INTO rss_sources (id, provider_id, provider_config, url, name, enabled, auto_download, start_paused, queue_id, save_dir, \
              interval_minutes, include_pattern, exclude_pattern, use_regex, smart_episode, size_min_bytes, \
             size_max_bytes, send_referer, notify_on_download, max_per_fetch, cookies, user_agent, proxy_url, \
             last_fetch_at, last_success_at, last_error, fail_count, seeded, position, updated_at, include_existing) \
              VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, \
              $21, $22, $23, $24, $25, $26, $27, $28, $29, $30, $31)",
        )
        .bind(&source.source_id)
        .bind(&source.provider_id)
        .bind(&source.provider_config)
        .bind(&source.url)
        .bind(&source.name)
        .bind(i32::from(source.enabled))
        .bind(i32::from(source.auto_download))
        .bind(i32::from(source.start_paused))
        .bind(&source.queue_id)
        .bind(&source.save_dir)
        .bind(source.interval_minutes)
        .bind(&source.include_pattern)
        .bind(&source.exclude_pattern)
        .bind(i32::from(source.use_regex))
        .bind(i32::from(source.smart_episode))
        .bind(source.size_min_bytes)
        .bind(source.size_max_bytes)
        .bind(i32::from(source.send_referer))
        .bind(i32::from(source.notify_on_download))
        .bind(source.max_per_fetch)
        .bind(&source.cookies)
        .bind(&source.user_agent)
        .bind(&source.proxy_url)
        .bind(source.last_fetch_at)
        .bind(source.last_success_at)
        .bind(&source.last_error)
        .bind(source.fail_count)
        .bind(i32::from(source.seeded))
        .bind(source.position)
        .bind(source.updated_at)
        .bind(i32::from(source.include_existing))
        .execute(&mut *tx)
        .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// 更新订阅的**用户可编辑字段**（运行态 `last_*`/`fail_count`/`seeded`
    /// 不在此列，由 [`Self::set_rss_source_runtime`] 单独维护——否则一次
    /// UI 保存会把正在进行的退避账本抹掉）。
    pub async fn update_rss_source(
        &self,
        source: &RssSourceInfo,
        synced_position: Option<i32>,
    ) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        super::subscriptions::activate(&mut tx, source).await?;
        super::subscription_scope::configure(&mut tx, source).await?;
        sqlx::query(
            "UPDATE rss_sources SET provider_id = $1, provider_config = $2, url = $3, name = $4, enabled = $5, auto_download = $6, start_paused = $7, \
             queue_id = $8, save_dir = $9, interval_minutes = $10, include_pattern = $11, exclude_pattern = $12, \
             use_regex = $13, smart_episode = $14, size_min_bytes = $15, size_max_bytes = $16, send_referer = $17, \
             notify_on_download = $18, max_per_fetch = $19, cookies = $20, user_agent = $21, proxy_url = $22, \
             updated_at = $23, position = COALESCE($24, position), include_existing = $26 \
             WHERE id = $25",
        )
        .bind(&source.provider_id)
        .bind(&source.provider_config)
        .bind(&source.url)
        .bind(&source.name)
        .bind(i32::from(source.enabled))
        .bind(i32::from(source.auto_download))
        .bind(i32::from(source.start_paused))
        .bind(&source.queue_id)
        .bind(&source.save_dir)
        .bind(source.interval_minutes)
        .bind(&source.include_pattern)
        .bind(&source.exclude_pattern)
        .bind(i32::from(source.use_regex))
        .bind(i32::from(source.smart_episode))
        .bind(source.size_min_bytes)
        .bind(source.size_max_bytes)
        .bind(i32::from(source.send_referer))
        .bind(i32::from(source.notify_on_download))
        .bind(source.max_per_fetch)
        .bind(&source.cookies)
        .bind(&source.user_agent)
        .bind(&source.proxy_url)
        .bind(source.updated_at)
        .bind(synced_position)
        .bind(&source.source_id)
        .bind(i32::from(source.include_existing))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// 抓取结束后回写运行态（成功/失败共用一条 UPDATE，避免两次写）。
    #[allow(clippy::too_many_arguments)]
    pub async fn set_rss_source_runtime(
        &self,
        id: &str,
        last_fetch_at: i64,
        last_success_at: i64,
        last_error: &str,
        fail_count: i32,
        seeded: bool,
        name: &str,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE rss_sources SET last_fetch_at = $1, last_success_at = $2, last_error = $3, \
             fail_count = $4, seeded = $5, name = $6 WHERE id = $7",
        )
        .bind(last_fetch_at)
        .bind(last_success_at)
        .bind(last_error)
        .bind(fail_count)
        .bind(i32::from(seeded))
        .bind(name)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 删除订阅及其全部条目。**已创建的下载任务不删**（§2.2），只把任务上的
    /// 溯源指针清空，避免详情面板指向一条不存在的订阅。
    pub async fn delete_rss_source(&self, id: &str) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("UPDATE tasks SET rss_source_id = '' WHERE rss_source_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM rss_items WHERE source_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM rss_sources WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        for sql in [
            "DELETE FROM subscription_members WHERE source_id=$1",
            "DELETE FROM subscription_scopes WHERE source_id=$1",
            "DELETE FROM subscription_bindings WHERE source_id=$1",
        ] {
            sqlx::query(sql).bind(id).execute(&mut *tx).await?;
        }
        super::subscriptions::collect_logins(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// 载入全部订阅（按 `position` 排序），顺带算出侧边栏 badge 用的未读
    /// 计数（`unread_count`）——与配置同批返回，避免 UI 两段式闪烁。
    pub async fn load_all_rss_sources(&self) -> Result<Vec<RssSourceInfo>, DbError> {
        let rows = sqlx::query(
            "SELECT s.id, s.provider_id, s.provider_config, s.url, s.name, s.enabled, s.auto_download, s.start_paused, s.queue_id, s.save_dir, \
             s.interval_minutes, s.include_pattern, s.exclude_pattern, s.use_regex, s.smart_episode, \
             s.size_min_bytes, s.size_max_bytes, s.send_referer, s.notify_on_download, s.max_per_fetch, \
             s.cookies, s.user_agent, s.proxy_url, s.last_fetch_at, s.last_success_at, s.last_error, \
             s.fail_count, s.seeded, s.position, s.updated_at, s.include_existing, \
             CAST((SELECT COUNT(*) FROM rss_items i WHERE i.source_id = s.id AND i.status = 0) AS BIGINT) AS unread \
             FROM rss_sources s ORDER BY s.position ASC, s.id ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut sources = Vec::with_capacity(rows.len());
        for row in &rows {
            sources.push(RssSourceInfo {
                source_id: row.try_get("id")?,
                provider_id: row
                    .try_get("provider_id")
                    .unwrap_or_else(|_| "rss".to_string()),
                provider_config: row.try_get("provider_config").unwrap_or_default(),
                include_existing: row.try_get::<i32, _>("include_existing")? != 0,
                url: row.try_get("url")?,
                name: row.try_get("name")?,
                enabled: row.try_get::<i32, _>("enabled").unwrap_or(1) != 0,
                auto_download: row.try_get::<i32, _>("auto_download").unwrap_or(1) != 0,
                start_paused: row.try_get::<i32, _>("start_paused").unwrap_or(0) != 0,
                queue_id: row.try_get("queue_id").unwrap_or_default(),
                save_dir: row.try_get("save_dir").unwrap_or_default(),
                interval_minutes: row.try_get("interval_minutes").unwrap_or(30),
                include_pattern: row.try_get("include_pattern").unwrap_or_default(),
                exclude_pattern: row.try_get("exclude_pattern").unwrap_or_default(),
                use_regex: row.try_get::<i32, _>("use_regex").unwrap_or(0) != 0,
                smart_episode: row.try_get::<i32, _>("smart_episode").unwrap_or(0) != 0,
                size_min_bytes: row.try_get("size_min_bytes").unwrap_or(0),
                size_max_bytes: row.try_get("size_max_bytes").unwrap_or(0),
                send_referer: row.try_get::<i32, _>("send_referer").unwrap_or(1) != 0,
                notify_on_download: row.try_get::<i32, _>("notify_on_download").unwrap_or(1) != 0,
                max_per_fetch: row.try_get("max_per_fetch").unwrap_or(20),
                cookies: row.try_get("cookies").unwrap_or_default(),
                user_agent: row.try_get("user_agent").unwrap_or_default(),
                proxy_url: row.try_get("proxy_url").unwrap_or_default(),
                last_fetch_at: row.try_get("last_fetch_at").unwrap_or(0),
                last_success_at: row.try_get("last_success_at").unwrap_or(0),
                last_error: row.try_get("last_error").unwrap_or_default(),
                fail_count: row.try_get("fail_count").unwrap_or(0),
                seeded: row.try_get::<i32, _>("seeded").unwrap_or(0) != 0,
                position: row.try_get("position").unwrap_or(0),
                updated_at: row.try_get("updated_at").unwrap_or(0),
                unread_count: row.try_get::<i64, _>("unread").unwrap_or(0) as i32,
            });
        }
        Ok(sources)
    }

    pub(crate) async fn set_rss_positions(&self, changes: &[(&str, i32)]) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        for &(id, position) in changes {
            sqlx::query("UPDATE rss_sources SET position = $1 WHERE id = $2")
                .bind(position)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// 新订阅的排序位（现有最大值 +1）。
    pub async fn next_rss_position(&self) -> Result<i32, DbError> {
        let next: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(CAST(position AS BIGINT)), -1) + 1 FROM rss_sources",
        )
        .fetch_one(&self.pool)
        .await?;
        i32::try_from(next).map_err(|_| DbError::InvalidConfig("RSS position overflow".into()))
    }

    /// 一个订阅中**待派发**的条目：`status = New` 且不在种子抓取退避期内
    /// （`retry_after <= now`），按发布时间**从旧到新**取前 `limit` 条。
    ///
    /// 从旧到新是刻意的：单轮上限（`max_per_fetch`）把超额条目留在 New 状态
    /// 等下一轮，若按新→旧取，积压的老条目会被后来的新条目永久插队饿死。
    /// 带失败码的条目排在没失败过的条目之后，退避到期重试的坏条目不会占住队首。
    pub async fn rss_dispatchable_items(
        &self,
        source_id: &str,
        limit: i32,
        now: i64,
    ) -> Result<Vec<RssItemInfo>, DbError> {
        let rows = sqlx::query(
            "SELECT source_id, guid, title, link, enclosure_url, enclosure_type, enclosure_length, pub_date, fetched_at, \
             status, task_id, episode_key, resolver_item, reason, image_urls FROM rss_items \
             WHERE source_id = $1 AND status = 0 AND retry_after <= $3 \
             AND (NOT EXISTS (SELECT 1 FROM subscription_scopes s WHERE s.source_id = rss_items.source_id) \
               OR EXISTS (SELECT 1 FROM subscription_members m WHERE m.source_id = rss_items.source_id AND m.guid = rss_items.guid)) \
             ORDER BY CASE WHEN reason = '' THEN 0 ELSE 1 END ASC, pub_date ASC, fetched_at ASC, guid ASC LIMIT $2",
        )
        .bind(source_id)
        .bind(limit.max(1))
        .bind(now)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(rss_item_from_row)
            .collect::<Result<_, _>>()
            .map_err(Into::into)
    }

    /// 一个订阅的条目流（新→旧，最多 `limit` 条）。
    pub async fn load_rss_items(
        &self,
        source_id: &str,
        limit: i32,
    ) -> Result<Vec<RssItemInfo>, DbError> {
        self.load_rss_page(source_id, limit, 0).await
    }

    pub async fn load_rss_page(
        &self,
        source_id: &str,
        limit: i32,
        offset: u32,
    ) -> Result<Vec<RssItemInfo>, DbError> {
        let rows = sqlx::query(
            "SELECT source_id, guid, title, link, enclosure_url, enclosure_type, enclosure_length, pub_date, fetched_at, \
             status, task_id, episode_key, resolver_item, reason, image_urls FROM rss_items WHERE source_id = $1 \
             ORDER BY pub_date DESC, fetched_at DESC, guid ASC LIMIT $2 OFFSET $3",
        )
        .bind(source_id)
        .bind(limit.max(1))
        .bind(i64::from(offset))
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(rss_item_from_row)
            .collect::<Result<_, _>>()
            .map_err(Into::into)
    }

    /// 单条目（手动下载/忽略前的存在性检查）。
    pub async fn rss_item(
        &self,
        source_id: &str,
        guid: &str,
    ) -> Result<Option<RssItemInfo>, DbError> {
        let items = sqlx::query(
            "SELECT source_id, guid, title, link, enclosure_url, enclosure_type, enclosure_length, pub_date, fetched_at, \
             status, task_id, episode_key, resolver_item, reason, image_urls FROM rss_items WHERE source_id = $1 AND guid = $2",
        )
        .bind(source_id)
        .bind(guid)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = items else { return Ok(None) };
        Ok(Some(rss_item_from_row(&row)?))
    }

    /// 该源已入库的全部 guid（去重判定的第一层）。
    pub async fn rss_known_guids(&self, source_id: &str) -> Result<HashSet<String>, DbError> {
        let rows: Vec<String> =
            sqlx::query_scalar("SELECT guid FROM rss_items WHERE source_id = $1")
                .bind(source_id)
                .fetch_all(&self.pool)
                .await?;
        Ok(rows.into_iter().collect())
    }

    /// 该源**已被占用**的剧集键（智能剧集去重的第二层）。
    ///
    /// 占键的只有 `New`（已通过规则、等待派发）与 `Downloaded`（已建任务）
    /// 两态：被判重的输家、被过滤的、被手动忽略的都不占——否则一次误判会
    /// 永久锁死这一集，而用户手动「忽略」某个字幕组版本后也该允许别的版本
    /// 补位。
    pub async fn rss_taken_episode_keys(
        &self,
        source_id: &str,
    ) -> Result<HashSet<String>, DbError> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT episode_key FROM rss_items WHERE source_id = $1 AND episode_key <> '' AND status IN (0, 1)",
        )
        .bind(source_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    /// 批量落库新条目（已存在的 guid 原样保留——同 guid 内容变化不重下，
    /// guid 即身份，§2.2）。返回实际插入的行数。
    pub async fn insert_rss_items(&self, items: &[RssItemInfo]) -> Result<u64, DbError> {
        self.insert_scoped_rss_items(items, None).await
    }

    pub(crate) async fn insert_scoped_rss_items(
        &self,
        items: &[RssItemInfo],
        snapshot: Option<(&RssSourceInfo, &[crate::model::ParsedItem])>,
    ) -> Result<u64, DbError> {
        if items.is_empty() && snapshot.is_none() {
            return Ok(0);
        }
        let mut tx = self.pool.begin().await?;
        let mut inserted = 0u64;
        for item in items {
            let r = sqlx::query(
                "INSERT INTO rss_items (source_id, guid, title, link, enclosure_url, enclosure_type, resolver_item, \
                 enclosure_length, pub_date, fetched_at, status, task_id, episode_key, reason, image_urls) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15) \
                 ON CONFLICT (source_id, guid) DO NOTHING",
            )
            .bind(&item.source_id)
            .bind(&item.guid)
            .bind(&item.title)
            .bind(&item.link)
            .bind(&item.enclosure_url)
            .bind(&item.enclosure_type)
            .bind(&item.resolver_item)
            .bind(item.enclosure_length)
            .bind(item.pub_date)
            .bind(item.fetched_at)
            .bind(item.status.as_i32())
            .bind(&item.task_id)
            .bind(&item.episode_key)
            .bind(&item.reason)
            .bind(item.image_urls.as_ref().map(serde_json::to_string).transpose().map_err(|e| sqlx::Error::Encode(Box::new(e)))?)
            .execute(&mut *tx)
            .await?;
            inserted += r.rows_affected();
        }
        if let Some((source, parsed)) = snapshot {
            super::subscription_scope::publish(&mut tx, source, parsed).await?;
        }
        tx.commit().await?;
        Ok(inserted)
    }

    /// Fill missing historical RSS image references without modifying item state.
    pub(crate) async fn backfill_rss_images(
        &self,
        source_id: &str,
        items: &[(&str, &[String])],
    ) -> Result<bool, DbError> {
        if items.is_empty() {
            return Ok(false);
        }
        let missing: HashSet<String> = sqlx::query_scalar(
            "SELECT guid FROM rss_items WHERE source_id = $1 AND image_urls IS NULL",
        )
        .bind(source_id)
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .collect();
        if !items.iter().any(|(guid, _)| missing.contains(*guid)) {
            return Ok(false);
        }
        let mut tx = self.pool.begin().await?;
        let mut changed = false;
        for &(guid, urls) in items {
            if !missing.contains(guid) {
                continue;
            }
            let json = serde_json::to_string(urls)
                .map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
            let result = sqlx::query(
                "UPDATE rss_items SET image_urls = $1 \
                 WHERE source_id = $2 AND guid = $3 AND image_urls IS NULL",
            )
            .bind(json)
            .bind(source_id)
            .bind(guid)
            .execute(&mut *tx)
            .await?;
            changed |= result.rows_affected() != 0;
        }
        tx.commit().await?;
        Ok(changed)
    }

    /// 回填历史条目缺失的发布时间。
    ///
    /// 已知 guid 在抓取阶段就被整条跳过（guid 即身份，内容变化不重下），所以
    /// 解析器新补上的扩展 `pubDate`（Mikan `<torrent>`）到不了 `INSERT`。这里
    /// 专门只补 `pub_date = 0` 的行：非零值一律尊重，绝不覆盖。
    pub async fn backfill_rss_pub_dates(
        &self,
        source_id: &str,
        items: &[(String, i64)],
    ) -> Result<u64, DbError> {
        if items.is_empty() {
            return Ok(0);
        }
        let mut tx = self.pool.begin().await?;
        let mut updated = 0u64;
        for (guid, pub_date) in items {
            let r = sqlx::query(
                "UPDATE rss_items SET pub_date = $1 \
                 WHERE source_id = $2 AND guid = $3 AND pub_date = 0",
            )
            .bind(*pub_date)
            .bind(source_id)
            .bind(guid)
            .execute(&mut *tx)
            .await?;
            updated += r.rows_affected();
        }
        tx.commit().await?;
        Ok(updated)
    }

    /// 回填历史插件条目缺失的二段解析标识。
    ///
    /// 订阅条目的 guid 是身份，插件升级后相同 guid 不会重新插入；仅在历史行
    /// 还没有 resolver_item 时补写，保证已有订阅可以无缝切换到精确画质解析。
    pub async fn backfill_rss_resolver_items(
        &self,
        source_id: &str,
        items: &[(String, String)],
    ) -> Result<u64, DbError> {
        if items.is_empty() {
            return Ok(0);
        }
        let mut tx = self.pool.begin().await?;
        let mut updated = 0u64;
        for (guid, resolver_item) in items {
            let r = sqlx::query(
                "UPDATE rss_items SET resolver_item = $1 \
                 WHERE source_id = $2 AND guid = $3 AND resolver_item = ''",
            )
            .bind(resolver_item)
            .bind(source_id)
            .bind(guid)
            .execute(&mut *tx)
            .await?;
            updated += r.rows_affected();
        }
        tx.commit().await?;
        Ok(updated)
    }

    /// 改写单条目的处置结果。
    pub async fn set_rss_item_status(
        &self,
        source_id: &str,
        guid: &str,
        status: RssItemStatus,
        reason: &str,
        task_id: &str,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE rss_items SET status = $1, reason = $2, task_id = $3 WHERE source_id = $4 AND guid = $5",
        )
        .bind(status.as_i32())
        .bind(reason)
        .bind(task_id)
        .bind(source_id)
        .bind(guid)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 记一次种子抓取失败：条目保持 `New`、写入失败码，失败计数 +1，并按
    /// `delay_for(新计数)` 秒设置下次允许自动派发的时刻（指数退避）。返回新计数。
    pub async fn record_rss_fetch_failure(
        &self,
        source_id: &str,
        guid: &str,
        reason: &str,
        now: i64,
        delay_for: fn(i64) -> i64,
    ) -> Result<i64, DbError> {
        let mut tx = self.pool.begin().await?;
        let previous: Option<i64> = sqlx::query_scalar(
            "SELECT fetch_failures FROM rss_items WHERE source_id = $1 AND guid = $2",
        )
        .bind(source_id)
        .bind(guid)
        .fetch_optional(&mut *tx)
        .await?;
        let failures = previous.unwrap_or(0).saturating_add(1);
        sqlx::query(
            "UPDATE rss_items SET status = $1, reason = $2, fetch_failures = $3, retry_after = $4 \
             WHERE source_id = $5 AND guid = $6 AND status = $1",
        )
        .bind(RssItemStatus::New.as_i32())
        .bind(reason)
        .bind(failures)
        .bind(now.saturating_add(delay_for(failures)))
        .bind(source_id)
        .bind(guid)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(failures)
    }

    /// 清零条目的种子抓取失败计数与退避（抓取成功建出任务，或用户手动下载）。
    pub async fn clear_rss_item_backoff(&self, source_id: &str, guid: &str) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE rss_items SET fetch_failures = 0, retry_after = 0 \
             WHERE source_id = $1 AND guid = $2 AND (fetch_failures <> 0 OR retry_after <> 0)",
        )
        .bind(source_id)
        .bind(guid)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 把该源全部「新」条目标记为已忽略（工具条「全部标记已读」）。
    /// 返回受影响行数。
    pub async fn mark_all_rss_items_read(&self, source_id: &str) -> Result<u64, DbError> {
        let r = sqlx::query("UPDATE rss_items SET status = $1 WHERE source_id = $2 AND status = 0")
            .bind(RssItemStatus::Ignored.as_i32())
            .bind(source_id)
            .execute(&self.pool)
            .await?;
        Ok(r.rows_affected())
    }

    /// 清理每源最近 `keep` 条以外的历史，仅自动下载开启时保留待处理条目，
    /// 始终保留已下载和首轮跳过的条目。
    /// 首轮基线丢失会让未变化的旧条目在下次抓取时被当作新增。
    pub async fn prune_rss_items(&self, source_id: &str, keep: i32) -> Result<u64, DbError> {
        let r = sqlx::query(
            "DELETE FROM rss_items WHERE source_id = $1 AND status NOT IN (1,$3) \
             AND (status <> 0 OR NOT EXISTS (SELECT 1 FROM rss_sources WHERE id = $1 AND auto_download <> 0)) \
             AND guid NOT IN (SELECT guid FROM rss_items WHERE source_id = $1 \
             ORDER BY pub_date DESC, fetched_at DESC, guid ASC LIMIT $2)",
        )
        .bind(source_id)
        .bind(keep.max(1))
        .bind(RssItemStatus::SeedSkipped.as_i32())
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected())
    }

    /// 打上任务的 RSS 溯源指针。
    pub async fn set_task_rss_source(&self, task_id: &str, source_id: &str) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET rss_source_id = $1 WHERE id = $2")
            .bind(source_id)
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}
