//! 建表语句、增量加列与一次性数据迁移。

use super::Backend;
use super::Db;
use super::chrono_now;
use crate::error::DbError;
use sqlx::AssertSqlSafe;

/// 建表 DDL（SQLite 方言）。
///
/// 新库直接建出**全量列**（含历史迁移新增列）；`add_column_if_missing`
/// 只为升级旧桌面库服务。
///
/// 注意 `task_segments` 使用复合主键 `(task_id, segment_index)`——
/// 旧库的 `id INTEGER PRIMARY KEY AUTOINCREMENT` 列全代码库从不读取，
/// 新建库不再包含；旧库因 `CREATE TABLE IF NOT EXISTS` 不受影响。
pub(super) const SQLITE_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS tasks (
    id TEXT PRIMARY KEY,
    url TEXT NOT NULL,
    file_name TEXT NOT NULL,
    save_dir TEXT NOT NULL,
    status INTEGER NOT NULL DEFAULT 0,
    total_bytes INTEGER NOT NULL DEFAULT 0,
    downloaded_bytes INTEGER NOT NULL DEFAULT 0,
    segments INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    error_message TEXT NOT NULL DEFAULT '',
    proxy_url TEXT NOT NULL DEFAULT '',
    queue_id TEXT NOT NULL DEFAULT '',
    checksum TEXT NOT NULL DEFAULT '',
    ignore_tls_errors INTEGER NOT NULL DEFAULT 0,
    bt_selected_files TEXT NOT NULL DEFAULT '',
    bt_rule_state TEXT NOT NULL DEFAULT '',
    bt_custom_name TEXT NOT NULL DEFAULT '',
    orig_etag TEXT NOT NULL DEFAULT '',
    orig_last_modified TEXT NOT NULL DEFAULT '',
    audio_url TEXT NOT NULL DEFAULT '',
    http_partial_name TEXT NOT NULL DEFAULT '',
    audio_partial_name TEXT NOT NULL DEFAULT '',
    audio_output_name TEXT NOT NULL DEFAULT '',
    file_missing INTEGER NOT NULL DEFAULT 0,
    is_directory INTEGER NOT NULL DEFAULT 0,
    file_hash TEXT NOT NULL DEFAULT '',
    range_verified INTEGER NOT NULL DEFAULT 1,
    name_inferred INTEGER NOT NULL DEFAULT 0,
    resp_name TEXT NOT NULL DEFAULT '',
    resp_mime TEXT NOT NULL DEFAULT '',
    source_changed INTEGER NOT NULL DEFAULT 0,
    http_resume_identity TEXT NOT NULL DEFAULT '',
    http_single_resume_bytes BIGINT NOT NULL DEFAULT 0,
    http_checksum_discard TEXT NOT NULL DEFAULT '',
    offline_delivery TEXT NOT NULL DEFAULT '',
    offline_renewal_revoked INTEGER NOT NULL DEFAULT 0,
    offline_audio_cleanup TEXT NOT NULL DEFAULT '',
    audio_partial_version TEXT NOT NULL DEFAULT '',
    offline_failure_revision BIGINT NOT NULL DEFAULT 0,
    offline_failure_audio INTEGER NOT NULL DEFAULT 0,
    category_route TEXT NOT NULL DEFAULT '',
    request_method TEXT NOT NULL DEFAULT '',
    edit_properties TEXT NOT NULL DEFAULT '{}',
    html_only INTEGER NOT NULL DEFAULT 0,
    record_flv INTEGER NOT NULL DEFAULT 0,
    hls_hint INTEGER NOT NULL DEFAULT 0,
    manifest_singleton INTEGER NOT NULL DEFAULT 0,
    queue_order INTEGER NOT NULL DEFAULT 0,
    uploaded_bytes BIGINT NOT NULL DEFAULT 0,
    uploaded_at_completion BIGINT NOT NULL DEFAULT 0,
    seeding_status INTEGER NOT NULL DEFAULT 0,
    seeding_message TEXT NOT NULL DEFAULT '',
    seeding_started_at INTEGER NOT NULL DEFAULT 0,
    seeding_time_secs INTEGER NOT NULL DEFAULT 0,
    seed_ratio_limit_milli INTEGER NOT NULL DEFAULT -2,
    seed_post_ratio_limit_milli INTEGER NOT NULL DEFAULT -2,
    seed_time_limit_minutes INTEGER NOT NULL DEFAULT -2,
    seed_inactive_time_limit_minutes INTEGER NOT NULL DEFAULT -2,
    seed_upload_limit_bps INTEGER NOT NULL DEFAULT 0,
    seed_limits_exempt INTEGER NOT NULL DEFAULT 0,
    bt_sequential INTEGER NOT NULL DEFAULT 0,
    bt_first_last_pieces_first INTEGER NOT NULL DEFAULT 0,
    bt_download_limit_bps INTEGER NOT NULL DEFAULT 0,
    bt_super_seeding INTEGER NOT NULL DEFAULT 0,
    bt_file_priorities TEXT NOT NULL DEFAULT '',
    bt_file_renames TEXT NOT NULL DEFAULT '',
    bt_web_seeds TEXT NOT NULL DEFAULT '[]'
);
CREATE TABLE IF NOT EXISTS task_segments (
    task_id TEXT NOT NULL,
    segment_index INTEGER NOT NULL,
    start_byte INTEGER NOT NULL,
    end_byte INTEGER NOT NULL,
    downloaded_bytes INTEGER NOT NULL DEFAULT 0,
    peer_content TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (task_id, segment_index),
    FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS config (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS torrent_files (
    task_id TEXT PRIMARY KEY,
    file_bytes BLOB NOT NULL,
    FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS queues (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    speed_limit_kbps INTEGER NOT NULL DEFAULT 0,
    upload_limit_kbps INTEGER NOT NULL DEFAULT 0,
    max_concurrent INTEGER NOT NULL DEFAULT 0,
    default_save_dir TEXT NOT NULL DEFAULT '',
    position INTEGER NOT NULL DEFAULT 0,
    default_segments INTEGER NOT NULL DEFAULT 0,
    default_user_agent TEXT NOT NULL DEFAULT '',
    is_running INTEGER NOT NULL DEFAULT 1,
    schedule_enabled INTEGER NOT NULL DEFAULT 0,
    schedule_start TEXT NOT NULL DEFAULT '',
    schedule_stop TEXT NOT NULL DEFAULT '',
    schedule_days INTEGER NOT NULL DEFAULT 127
);
CREATE INDEX IF NOT EXISTS idx_task_segments_task_id ON task_segments(task_id);
CREATE TABLE IF NOT EXISTS ed2k_blocks (
    task_id TEXT NOT NULL,
    block_index INTEGER NOT NULL,
    state INTEGER NOT NULL DEFAULT 0,
    downloaded_bytes INTEGER NOT NULL DEFAULT 0,
    retry_count INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (task_id, block_index),
    FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS ed2k_hashset (
    task_id TEXT PRIMARY KEY,
    hashes BLOB NOT NULL,
    FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS task_artifacts (
    task_id TEXT NOT NULL,
    file_name TEXT NOT NULL,
    PRIMARY KEY (task_id, file_name),
    FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS task_groups (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    source_url TEXT NOT NULL DEFAULT '',
    save_dir TEXT NOT NULL DEFAULT '',
    base_dir TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS link_devices (
    fingerprint TEXT PRIMARY KEY,
    identity_pub BLOB NOT NULL,
    name TEXT NOT NULL,
    platform TEXT NOT NULL DEFAULT '',
    link_secret BLOB NOT NULL,
    candidates TEXT NOT NULL DEFAULT '',
    paired_at INTEGER NOT NULL DEFAULT 0,
    last_seen_at INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS rss_sources (
    id TEXT PRIMARY KEY,
    provider_id TEXT NOT NULL DEFAULT 'rss',
    provider_config TEXT NOT NULL DEFAULT '',
    include_existing INTEGER NOT NULL DEFAULT 0,
    url TEXT NOT NULL,
    name TEXT NOT NULL DEFAULT '',
    enabled INTEGER NOT NULL DEFAULT 1,
    auto_download INTEGER NOT NULL DEFAULT 1,
    start_paused INTEGER NOT NULL DEFAULT 0,
    queue_id TEXT NOT NULL DEFAULT '',
    save_dir TEXT NOT NULL DEFAULT '',
    interval_minutes INTEGER NOT NULL DEFAULT 30,
    include_pattern TEXT NOT NULL DEFAULT '',
    exclude_pattern TEXT NOT NULL DEFAULT '',
    use_regex INTEGER NOT NULL DEFAULT 0,
    smart_episode INTEGER NOT NULL DEFAULT 0,
    size_min_bytes INTEGER NOT NULL DEFAULT 0,
    size_max_bytes INTEGER NOT NULL DEFAULT 0,
    send_referer INTEGER NOT NULL DEFAULT 1,
    notify_on_download INTEGER NOT NULL DEFAULT 1,
    max_per_fetch INTEGER NOT NULL DEFAULT 20,
    cookies TEXT NOT NULL DEFAULT '',
    user_agent TEXT NOT NULL DEFAULT '',
    proxy_url TEXT NOT NULL DEFAULT '',
    last_fetch_at INTEGER NOT NULL DEFAULT 0,
    last_success_at INTEGER NOT NULL DEFAULT 0,
    last_error TEXT NOT NULL DEFAULT '',
    fail_count INTEGER NOT NULL DEFAULT 0,
    seeded INTEGER NOT NULL DEFAULT 0,
    position INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS rss_items (
    source_id TEXT NOT NULL,
    guid TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    link TEXT NOT NULL DEFAULT '',
    image_urls TEXT,
    enclosure_url TEXT NOT NULL DEFAULT '',
    resolver_item TEXT NOT NULL DEFAULT '',
    enclosure_length INTEGER NOT NULL DEFAULT 0,
    pub_date INTEGER NOT NULL DEFAULT 0,
    fetched_at INTEGER NOT NULL DEFAULT 0,
    status INTEGER NOT NULL DEFAULT 0,
    task_id TEXT NOT NULL DEFAULT '',
    episode_key TEXT NOT NULL DEFAULT '',
    reason TEXT NOT NULL DEFAULT '',
    enclosure_type TEXT NOT NULL DEFAULT '',
    fetch_failures INTEGER NOT NULL DEFAULT 0,
    retry_after INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (source_id, guid),
    FOREIGN KEY (source_id) REFERENCES rss_sources(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_rss_items_source ON rss_items(source_id, pub_date);
CREATE INDEX IF NOT EXISTS idx_rss_items_episode ON rss_items(source_id, episode_key);
CREATE TABLE IF NOT EXISTS webhook_deliveries (
    delivery_id TEXT PRIMARY KEY,
    timestamp_ms INTEGER NOT NULL DEFAULT 0,
    event TEXT NOT NULL DEFAULT '',
    endpoint_id TEXT NOT NULL DEFAULT '',
    endpoint_name TEXT NOT NULL DEFAULT '',
    url TEXT NOT NULL DEFAULT '',
    request_headers TEXT NOT NULL DEFAULT '',
    request_body TEXT NOT NULL DEFAULT '',
    status_code INTEGER NOT NULL DEFAULT 0,
    response_body TEXT NOT NULL DEFAULT '',
    latency_ms INTEGER NOT NULL DEFAULT 0,
    attempts INTEGER NOT NULL DEFAULT 0,
    success INTEGER NOT NULL DEFAULT 0,
    error TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_webhook_deliveries_ts ON webhook_deliveries(timestamp_ms);
CREATE TABLE IF NOT EXISTS task_activity (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    timestamp_ms BIGINT NOT NULL,
    kind TEXT NOT NULL,
    message TEXT NOT NULL,
    status INTEGER
);
CREATE INDEX IF NOT EXISTS idx_task_activity_task_id ON task_activity(task_id, id);
CREATE INDEX IF NOT EXISTS idx_task_activity_time ON task_activity(timestamp_ms);
CREATE TABLE IF NOT EXISTS task_activity_retention (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
    pruned_through_id BIGINT NOT NULL
);
CREATE TABLE IF NOT EXISTS task_speed_history (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
    bucket_secs BIGINT NOT NULL,
    samples TEXT NOT NULL,
    pending_sum BIGINT NOT NULL,
    pending_secs BIGINT NOT NULL,
    active_secs BIGINT NOT NULL,
    transferred_bytes BIGINT NOT NULL,
    peak_bps BIGINT NOT NULL
);
CREATE TABLE IF NOT EXISTS plugin_audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    at_ms BIGINT NOT NULL,
    plugin_id TEXT NOT NULL,
    origin TEXT NOT NULL,
    action TEXT NOT NULL,
    target TEXT NOT NULL DEFAULT '',
    outcome TEXT NOT NULL,
    detail TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_plugin_audit_plugin ON plugin_audit(plugin_id, id);
-- 批量建任务幂等表：同一 batch_id 重放时直接返回首次结果。
-- 与任务插入同事务写入，超过保留期的记录在同一事务中顺带清理。
CREATE TABLE IF NOT EXISTS task_create_batches (
    batch_id TEXT PRIMARY KEY,
    results TEXT NOT NULL,
    created_at BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_task_create_batches_created ON task_create_batches(created_at);
CREATE TABLE IF NOT EXISTS drop_folder_settings (
    singleton INTEGER PRIMARY KEY, identity TEXT NOT NULL, generation BIGINT NOT NULL,
    enabled INTEGER NOT NULL, bt_enabled INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS subscription_folders (
    id TEXT PRIMARY KEY, path TEXT NOT NULL, save_dir TEXT NOT NULL,
    identity TEXT NOT NULL, owner TEXT NOT NULL, expires BIGINT NOT NULL
);
CREATE TABLE IF NOT EXISTS subscription_scopes (source_id TEXT PRIMARY KEY, recursive_enabled INTEGER NOT NULL, generation BIGINT NOT NULL, baseline_pending INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS subscription_members (source_id TEXT NOT NULL, guid TEXT NOT NULL, nested INTEGER NOT NULL, PRIMARY KEY(source_id,guid));
CREATE TABLE IF NOT EXISTS subscription_logins (id TEXT PRIMARY KEY, sealed TEXT NOT NULL, expires BIGINT NOT NULL);
CREATE TABLE IF NOT EXISTS subscription_trust_drafts (
    lineage TEXT PRIMARY KEY, committed TEXT NOT NULL, expires BIGINT NOT NULL,
    source_id TEXT NOT NULL, binding TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS subscription_host_keys (
    credential_ref TEXT PRIMARY KEY REFERENCES subscription_logins(id) ON DELETE CASCADE,
    generation TEXT NOT NULL, expected TEXT NOT NULL, fingerprint TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS subscription_bindings (source_id TEXT PRIMARY KEY, credential_ref TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS subscription_tasks (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
    credential_ref TEXT NOT NULL,
    original_url TEXT NOT NULL,
    directory_url TEXT NOT NULL,
    version_id TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS drop_folder_receipts (
    seq BIGINT PRIMARY KEY, task_id TEXT NOT NULL UNIQUE, target TEXT NOT NULL,
    item TEXT NOT NULL, created_at BIGINT NOT NULL, bt INTEGER NOT NULL,
    source_label TEXT NOT NULL DEFAULT '', source_line BIGINT NOT NULL DEFAULT 0,
    verified INTEGER NOT NULL DEFAULT 0, conflict INTEGER NOT NULL DEFAULT 0, UNIQUE(target, item)
);
CREATE INDEX IF NOT EXISTS idx_drop_folder_refused ON drop_folder_receipts(target, seq) WHERE conflict <> 0;
CREATE INDEX IF NOT EXISTS idx_drop_folder_active ON tasks(id) WHERE status IN (0,1,2,5);
CREATE TABLE IF NOT EXISTS previous_import_tasks (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE, bt INTEGER NOT NULL,
    receipt BIGINT NOT NULL REFERENCES drop_folder_receipts(seq)
);
CREATE TABLE IF NOT EXISTS drop_folder_keys (
    target TEXT NOT NULL, item TEXT NOT NULL, receipt BIGINT NOT NULL,
    PRIMARY KEY(target, item)
);
-- BT 防吸血（bt_guard）：过滤条目 / strike / 账本 / 事件环（语义见 bt_guard 模块）。
-- 新表一律 CREATE IF NOT EXISTS：旧库升级即建，无需列迁移。
CREATE TABLE IF NOT EXISTS bt_guard_entries (
    id BIGINT PRIMARY KEY,
    layer TEXT NOT NULL,
    cidr TEXT NOT NULL,
    action TEXT NOT NULL,
    rule TEXT NOT NULL DEFAULT '',
    reason TEXT NOT NULL DEFAULT '',
    evidence TEXT NOT NULL DEFAULT '',
    source TEXT NOT NULL DEFAULT '',
    created_at BIGINT NOT NULL,
    expires_at BIGINT
);
CREATE INDEX IF NOT EXISTS idx_bt_guard_entries_layer ON bt_guard_entries(layer, source);
CREATE TABLE IF NOT EXISTS bt_guard_strikes (
    ip_group TEXT PRIMARY KEY,
    strikes BIGINT NOT NULL,
    last_strike_at BIGINT NOT NULL,
    last_ban_until BIGINT NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS bt_guard_ledger (
    info_hash TEXT NOT NULL,
    ip_group TEXT NOT NULL,
    delivered_bytes BIGINT NOT NULL,
    dup_bytes BIGINT NOT NULL,
    delivered_bits BLOB NOT NULL,
    claimed_bits BLOB NOT NULL,
    rerequests BIGINT NOT NULL,
    probed_at BIGINT NOT NULL DEFAULT 0,
    first_seen BIGINT NOT NULL,
    last_seen BIGINT NOT NULL,
    lag_cleared_at BIGINT NOT NULL DEFAULT 0,
    excess_baseline BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (info_hash, ip_group)
);
CREATE INDEX IF NOT EXISTS idx_bt_guard_ledger_seen ON bt_guard_ledger(last_seen);
CREATE TABLE IF NOT EXISTS bt_guard_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    at BIGINT NOT NULL,
    kind TEXT NOT NULL,
    ip_group TEXT NOT NULL DEFAULT '',
    info_hash TEXT NOT NULL DEFAULT '',
    rule TEXT NOT NULL DEFAULT '',
    mode TEXT NOT NULL DEFAULT '',
    action TEXT NOT NULL DEFAULT '',
    detail TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_bt_guard_events_group ON bt_guard_events(ip_group);
-- 云名单文档元数据（单行 JSON：sequence / 时间 / 署名 / clientRules），随 flush 批次写入。
CREATE TABLE IF NOT EXISTS bt_guard_cloud_meta (
    id INTEGER PRIMARY KEY,
    data TEXT NOT NULL
);
";

/// 建表 DDL（PostgreSQL 方言）。
///
/// 与 [`SQLITE_SCHEMA`] 的差异仅有：`BLOB`→`BYTEA`；字节偏移列
/// （`total_bytes`/`downloaded_bytes`/`start_byte`/`end_byte`/
/// `speed_limit_kbps`/ed2k 数值列）用 `BIGINT`——pg 的 `INTEGER` 是
/// 4 字节，>2GB 下载会静默截断。
pub(super) const POSTGRES_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS tasks (
    id TEXT PRIMARY KEY,
    url TEXT NOT NULL,
    file_name TEXT NOT NULL,
    save_dir TEXT NOT NULL,
    status INTEGER NOT NULL DEFAULT 0,
    total_bytes BIGINT NOT NULL DEFAULT 0,
    downloaded_bytes BIGINT NOT NULL DEFAULT 0,
    segments INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    error_message TEXT NOT NULL DEFAULT '',
    proxy_url TEXT NOT NULL DEFAULT '',
    queue_id TEXT NOT NULL DEFAULT '',
    checksum TEXT NOT NULL DEFAULT '',
    ignore_tls_errors INTEGER NOT NULL DEFAULT 0,
    bt_selected_files TEXT NOT NULL DEFAULT '',
    bt_rule_state TEXT NOT NULL DEFAULT '',
    bt_custom_name TEXT NOT NULL DEFAULT '',
    orig_etag TEXT NOT NULL DEFAULT '',
    orig_last_modified TEXT NOT NULL DEFAULT '',
    audio_url TEXT NOT NULL DEFAULT '',
    http_partial_name TEXT NOT NULL DEFAULT '',
    audio_partial_name TEXT NOT NULL DEFAULT '',
    audio_output_name TEXT NOT NULL DEFAULT '',
    file_missing INTEGER NOT NULL DEFAULT 0,
    is_directory INTEGER NOT NULL DEFAULT 0,
    file_hash TEXT NOT NULL DEFAULT '',
    range_verified INTEGER NOT NULL DEFAULT 1,
    name_inferred INTEGER NOT NULL DEFAULT 0,
    resp_name TEXT NOT NULL DEFAULT '',
    resp_mime TEXT NOT NULL DEFAULT '',
    source_changed INTEGER NOT NULL DEFAULT 0,
    http_resume_identity TEXT NOT NULL DEFAULT '',
    http_single_resume_bytes BIGINT NOT NULL DEFAULT 0,
    http_checksum_discard TEXT NOT NULL DEFAULT '',
    offline_delivery TEXT NOT NULL DEFAULT '',
    offline_renewal_revoked INTEGER NOT NULL DEFAULT 0,
    offline_audio_cleanup TEXT NOT NULL DEFAULT '',
    audio_partial_version TEXT NOT NULL DEFAULT '',
    offline_failure_revision BIGINT NOT NULL DEFAULT 0,
    offline_failure_audio INTEGER NOT NULL DEFAULT 0,
    category_route TEXT NOT NULL DEFAULT '',
    request_method TEXT NOT NULL DEFAULT '',
    edit_properties TEXT NOT NULL DEFAULT '{}',
    html_only INTEGER NOT NULL DEFAULT 0,
    record_flv INTEGER NOT NULL DEFAULT 0,
    hls_hint INTEGER NOT NULL DEFAULT 0,
    manifest_singleton INTEGER NOT NULL DEFAULT 0,
    queue_order INTEGER NOT NULL DEFAULT 0,
    uploaded_bytes BIGINT NOT NULL DEFAULT 0,
    uploaded_at_completion BIGINT NOT NULL DEFAULT 0,
    seeding_status INTEGER NOT NULL DEFAULT 0,
    seeding_message TEXT NOT NULL DEFAULT '',
    seeding_started_at INTEGER NOT NULL DEFAULT 0,
    seeding_time_secs INTEGER NOT NULL DEFAULT 0,
    seed_ratio_limit_milli INTEGER NOT NULL DEFAULT -2,
    seed_post_ratio_limit_milli INTEGER NOT NULL DEFAULT -2,
    seed_time_limit_minutes INTEGER NOT NULL DEFAULT -2,
    seed_inactive_time_limit_minutes INTEGER NOT NULL DEFAULT -2,
    seed_upload_limit_bps BIGINT NOT NULL DEFAULT 0,
    seed_limits_exempt INTEGER NOT NULL DEFAULT 0,
    bt_sequential INTEGER NOT NULL DEFAULT 0,
    bt_first_last_pieces_first INTEGER NOT NULL DEFAULT 0,
    bt_download_limit_bps BIGINT NOT NULL DEFAULT 0,
    bt_super_seeding INTEGER NOT NULL DEFAULT 0,
    bt_file_priorities TEXT NOT NULL DEFAULT '',
    bt_file_renames TEXT NOT NULL DEFAULT '',
    bt_web_seeds TEXT NOT NULL DEFAULT '[]'
);
CREATE TABLE IF NOT EXISTS task_segments (
    task_id TEXT NOT NULL,
    segment_index INTEGER NOT NULL,
    start_byte BIGINT NOT NULL,
    end_byte BIGINT NOT NULL,
    downloaded_bytes BIGINT NOT NULL DEFAULT 0,
    peer_content TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (task_id, segment_index),
    FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS config (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS torrent_files (
    task_id TEXT PRIMARY KEY,
    file_bytes BYTEA NOT NULL,
    FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS queues (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    speed_limit_kbps BIGINT NOT NULL DEFAULT 0,
    upload_limit_kbps BIGINT NOT NULL DEFAULT 0,
    max_concurrent INTEGER NOT NULL DEFAULT 0,
    default_save_dir TEXT NOT NULL DEFAULT '',
    position INTEGER NOT NULL DEFAULT 0,
    default_segments INTEGER NOT NULL DEFAULT 0,
    default_user_agent TEXT NOT NULL DEFAULT '',
    is_running INTEGER NOT NULL DEFAULT 1,
    schedule_enabled INTEGER NOT NULL DEFAULT 0,
    schedule_start TEXT NOT NULL DEFAULT '',
    schedule_stop TEXT NOT NULL DEFAULT '',
    schedule_days INTEGER NOT NULL DEFAULT 127
);
CREATE INDEX IF NOT EXISTS idx_task_segments_task_id ON task_segments(task_id);
CREATE TABLE IF NOT EXISTS ed2k_blocks (
    task_id TEXT NOT NULL,
    block_index BIGINT NOT NULL,
    state BIGINT NOT NULL DEFAULT 0,
    downloaded_bytes BIGINT NOT NULL DEFAULT 0,
    retry_count BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (task_id, block_index),
    FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS ed2k_hashset (
    task_id TEXT PRIMARY KEY,
    hashes BYTEA NOT NULL,
    FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS task_artifacts (
    task_id TEXT NOT NULL,
    file_name TEXT NOT NULL,
    PRIMARY KEY (task_id, file_name),
    FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS task_groups (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    source_url TEXT NOT NULL DEFAULT '',
    save_dir TEXT NOT NULL DEFAULT '',
    base_dir TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS link_devices (
    fingerprint TEXT PRIMARY KEY,
    identity_pub BYTEA NOT NULL,
    name TEXT NOT NULL,
    platform TEXT NOT NULL DEFAULT '',
    link_secret BYTEA NOT NULL,
    candidates TEXT NOT NULL DEFAULT '',
    paired_at BIGINT NOT NULL DEFAULT 0,
    last_seen_at BIGINT NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS rss_sources (
    id TEXT PRIMARY KEY,
    provider_id TEXT NOT NULL DEFAULT 'rss',
    provider_config TEXT NOT NULL DEFAULT '',
    include_existing INTEGER NOT NULL DEFAULT 0,
    url TEXT NOT NULL,
    name TEXT NOT NULL DEFAULT '',
    enabled INTEGER NOT NULL DEFAULT 1,
    auto_download INTEGER NOT NULL DEFAULT 1,
    start_paused INTEGER NOT NULL DEFAULT 0,
    queue_id TEXT NOT NULL DEFAULT '',
    save_dir TEXT NOT NULL DEFAULT '',
    interval_minutes INTEGER NOT NULL DEFAULT 30,
    include_pattern TEXT NOT NULL DEFAULT '',
    exclude_pattern TEXT NOT NULL DEFAULT '',
    use_regex INTEGER NOT NULL DEFAULT 0,
    smart_episode INTEGER NOT NULL DEFAULT 0,
    size_min_bytes BIGINT NOT NULL DEFAULT 0,
    size_max_bytes BIGINT NOT NULL DEFAULT 0,
    send_referer INTEGER NOT NULL DEFAULT 1,
    notify_on_download INTEGER NOT NULL DEFAULT 1,
    max_per_fetch INTEGER NOT NULL DEFAULT 20,
    cookies TEXT NOT NULL DEFAULT '',
    user_agent TEXT NOT NULL DEFAULT '',
    proxy_url TEXT NOT NULL DEFAULT '',
    last_fetch_at BIGINT NOT NULL DEFAULT 0,
    last_success_at BIGINT NOT NULL DEFAULT 0,
    last_error TEXT NOT NULL DEFAULT '',
    fail_count INTEGER NOT NULL DEFAULT 0,
    seeded INTEGER NOT NULL DEFAULT 0,
    position INTEGER NOT NULL DEFAULT 0,
    updated_at BIGINT NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS rss_items (
    source_id TEXT NOT NULL,
    guid TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    link TEXT NOT NULL DEFAULT '',
    image_urls TEXT,
    enclosure_url TEXT NOT NULL DEFAULT '',
    resolver_item TEXT NOT NULL DEFAULT '',
    enclosure_length BIGINT NOT NULL DEFAULT 0,
    pub_date BIGINT NOT NULL DEFAULT 0,
    fetched_at BIGINT NOT NULL DEFAULT 0,
    status INTEGER NOT NULL DEFAULT 0,
    task_id TEXT NOT NULL DEFAULT '',
    episode_key TEXT NOT NULL DEFAULT '',
    reason TEXT NOT NULL DEFAULT '',
    enclosure_type TEXT NOT NULL DEFAULT '',
    fetch_failures BIGINT NOT NULL DEFAULT 0,
    retry_after BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (source_id, guid),
    FOREIGN KEY (source_id) REFERENCES rss_sources(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_rss_items_source ON rss_items(source_id, pub_date);
CREATE INDEX IF NOT EXISTS idx_rss_items_episode ON rss_items(source_id, episode_key);
CREATE TABLE IF NOT EXISTS webhook_deliveries (
    delivery_id TEXT PRIMARY KEY,
    timestamp_ms BIGINT NOT NULL DEFAULT 0,
    event TEXT NOT NULL DEFAULT '',
    endpoint_id TEXT NOT NULL DEFAULT '',
    endpoint_name TEXT NOT NULL DEFAULT '',
    url TEXT NOT NULL DEFAULT '',
    request_headers TEXT NOT NULL DEFAULT '',
    request_body TEXT NOT NULL DEFAULT '',
    status_code INTEGER NOT NULL DEFAULT 0,
    response_body TEXT NOT NULL DEFAULT '',
    latency_ms BIGINT NOT NULL DEFAULT 0,
    attempts INTEGER NOT NULL DEFAULT 0,
    success INTEGER NOT NULL DEFAULT 0,
    error TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_webhook_deliveries_ts ON webhook_deliveries(timestamp_ms);
CREATE TABLE IF NOT EXISTS task_activity (
    id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    timestamp_ms BIGINT NOT NULL,
    kind TEXT NOT NULL,
    message TEXT NOT NULL,
    status INTEGER
);
CREATE INDEX IF NOT EXISTS idx_task_activity_task_id ON task_activity(task_id, id);
CREATE INDEX IF NOT EXISTS idx_task_activity_time ON task_activity(timestamp_ms);
CREATE TABLE IF NOT EXISTS task_activity_retention (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
    pruned_through_id BIGINT NOT NULL
);
CREATE TABLE IF NOT EXISTS task_speed_history (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
    bucket_secs BIGINT NOT NULL,
    samples TEXT NOT NULL,
    pending_sum BIGINT NOT NULL,
    pending_secs BIGINT NOT NULL,
    active_secs BIGINT NOT NULL,
    transferred_bytes BIGINT NOT NULL,
    peak_bps BIGINT NOT NULL
);
CREATE TABLE IF NOT EXISTS plugin_audit (
    id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    at_ms BIGINT NOT NULL,
    plugin_id TEXT NOT NULL,
    origin TEXT NOT NULL,
    action TEXT NOT NULL,
    target TEXT NOT NULL DEFAULT '',
    outcome TEXT NOT NULL,
    detail TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_plugin_audit_plugin ON plugin_audit(plugin_id, id);
-- 批量建任务幂等表（语义见 SQLITE_SCHEMA）。
CREATE TABLE IF NOT EXISTS task_create_batches (
    batch_id TEXT PRIMARY KEY,
    results TEXT NOT NULL,
    created_at BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_task_create_batches_created ON task_create_batches(created_at);
CREATE TABLE IF NOT EXISTS drop_folder_settings (
    singleton INTEGER PRIMARY KEY, identity TEXT NOT NULL, generation BIGINT NOT NULL,
    enabled INTEGER NOT NULL, bt_enabled INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS subscription_folders (
    id TEXT PRIMARY KEY, path TEXT NOT NULL, save_dir TEXT NOT NULL,
    identity TEXT NOT NULL, owner TEXT NOT NULL, expires BIGINT NOT NULL
);
CREATE TABLE IF NOT EXISTS subscription_scopes (source_id TEXT PRIMARY KEY, recursive_enabled INTEGER NOT NULL, generation BIGINT NOT NULL, baseline_pending INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS subscription_members (source_id TEXT NOT NULL, guid TEXT NOT NULL, nested INTEGER NOT NULL, PRIMARY KEY(source_id,guid));
CREATE TABLE IF NOT EXISTS subscription_logins (id TEXT PRIMARY KEY, sealed TEXT NOT NULL, expires BIGINT NOT NULL);
CREATE TABLE IF NOT EXISTS subscription_trust_drafts (
    lineage TEXT PRIMARY KEY, committed TEXT NOT NULL, expires BIGINT NOT NULL,
    source_id TEXT NOT NULL, binding TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS subscription_host_keys (
    credential_ref TEXT PRIMARY KEY REFERENCES subscription_logins(id) ON DELETE CASCADE,
    generation TEXT NOT NULL, expected TEXT NOT NULL, fingerprint TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS subscription_bindings (source_id TEXT PRIMARY KEY, credential_ref TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS subscription_tasks (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
    credential_ref TEXT NOT NULL,
    original_url TEXT NOT NULL,
    directory_url TEXT NOT NULL,
    version_id TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS drop_folder_receipts (
    seq BIGINT PRIMARY KEY, task_id TEXT NOT NULL UNIQUE, target TEXT NOT NULL,
    item TEXT NOT NULL, created_at BIGINT NOT NULL, bt INTEGER NOT NULL,
    source_label TEXT NOT NULL DEFAULT '', source_line BIGINT NOT NULL DEFAULT 0,
    verified INTEGER NOT NULL DEFAULT 0, conflict INTEGER NOT NULL DEFAULT 0, UNIQUE(target, item)
);
CREATE INDEX IF NOT EXISTS idx_drop_folder_refused ON drop_folder_receipts(target, seq) WHERE conflict <> 0;
CREATE INDEX IF NOT EXISTS idx_drop_folder_active ON tasks(id) WHERE status IN (0,1,2,5);
CREATE TABLE IF NOT EXISTS previous_import_tasks (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE, bt INTEGER NOT NULL,
    receipt BIGINT NOT NULL REFERENCES drop_folder_receipts(seq)
);
CREATE TABLE IF NOT EXISTS drop_folder_keys (
    target TEXT NOT NULL, item TEXT NOT NULL, receipt BIGINT NOT NULL,
    PRIMARY KEY(target, item)
);
-- BT 防吸血（语义见 SQLITE_SCHEMA；字节列 BYTEA）。
CREATE TABLE IF NOT EXISTS bt_guard_entries (
    id BIGINT PRIMARY KEY,
    layer TEXT NOT NULL,
    cidr TEXT NOT NULL,
    action TEXT NOT NULL,
    rule TEXT NOT NULL DEFAULT '',
    reason TEXT NOT NULL DEFAULT '',
    evidence TEXT NOT NULL DEFAULT '',
    source TEXT NOT NULL DEFAULT '',
    created_at BIGINT NOT NULL,
    expires_at BIGINT
);
CREATE INDEX IF NOT EXISTS idx_bt_guard_entries_layer ON bt_guard_entries(layer, source);
CREATE TABLE IF NOT EXISTS bt_guard_strikes (
    ip_group TEXT PRIMARY KEY,
    strikes BIGINT NOT NULL,
    last_strike_at BIGINT NOT NULL,
    last_ban_until BIGINT NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS bt_guard_ledger (
    info_hash TEXT NOT NULL,
    ip_group TEXT NOT NULL,
    delivered_bytes BIGINT NOT NULL,
    dup_bytes BIGINT NOT NULL,
    delivered_bits BYTEA NOT NULL,
    claimed_bits BYTEA NOT NULL,
    rerequests BIGINT NOT NULL,
    probed_at BIGINT NOT NULL DEFAULT 0,
    first_seen BIGINT NOT NULL,
    last_seen BIGINT NOT NULL,
    lag_cleared_at BIGINT NOT NULL DEFAULT 0,
    excess_baseline BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (info_hash, ip_group)
);
CREATE INDEX IF NOT EXISTS idx_bt_guard_ledger_seen ON bt_guard_ledger(last_seen);
CREATE TABLE IF NOT EXISTS bt_guard_events (
    id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    at BIGINT NOT NULL,
    kind TEXT NOT NULL,
    ip_group TEXT NOT NULL DEFAULT '',
    info_hash TEXT NOT NULL DEFAULT '',
    rule TEXT NOT NULL DEFAULT '',
    mode TEXT NOT NULL DEFAULT '',
    action TEXT NOT NULL DEFAULT '',
    detail TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_bt_guard_events_group ON bt_guard_events(ip_group);
CREATE TABLE IF NOT EXISTS bt_guard_cloud_meta (
    id INTEGER PRIMARY KEY,
    data TEXT NOT NULL
);
";

impl Db {
    pub(super) async fn init_schema(&self) -> Result<(), DbError> {
        let schema = match self.backend {
            Backend::Sqlite => SQLITE_SCHEMA,
            Backend::Postgres => POSTGRES_SCHEMA,
        };
        sqlx::raw_sql(schema).execute(&self.pool).await?;

        // --- Schema migrations（幂等，只为升级旧库；新库建表已含全量列） ---
        // bt_guard：strike 衰减改按「最近一次封禁到期时刻」起算。
        self.add_column_if_missing(
            "bt_guard_strikes",
            "last_ban_until",
            "BIGINT NOT NULL DEFAULT 0",
        )
        .await?;
        // bt_guard 账本：lag 清除时刻 / excessive 封禁基线。
        self.add_column_if_missing(
            "bt_guard_ledger",
            "lag_cleared_at",
            "BIGINT NOT NULL DEFAULT 0",
        )
        .await?;
        self.add_column_if_missing(
            "bt_guard_ledger",
            "excess_baseline",
            "BIGINT NOT NULL DEFAULT 0",
        )
        .await?;
        // 订阅 provider 扩展：旧 RSS 源默认归入内置 `rss` provider。
        self.add_column_if_missing("rss_sources", "provider_id", "TEXT NOT NULL DEFAULT 'rss'")
            .await?;
        self.add_column_if_missing(
            "rss_sources",
            "include_existing",
            "INTEGER NOT NULL DEFAULT 0",
        )
        .await?;
        self.add_column_if_missing("rss_sources", "provider_config", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing("rss_sources", "updated_at", "BIGINT NOT NULL DEFAULT 0")
            .await?;
        self.add_column_if_missing("rss_items", "resolver_item", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing("rss_items", "enclosure_type", "TEXT NOT NULL DEFAULT ''")
            .await?;
        // 分段里有其他用户设备提供的数据时，是哪个文件的：整文件校验不过时只重下这些分段。
        self.add_column_if_missing("task_segments", "peer_content", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing("rss_items", "fetch_failures", "BIGINT NOT NULL DEFAULT 0")
            .await?;
        self.add_column_if_missing("rss_items", "retry_after", "BIGINT NOT NULL DEFAULT 0")
            .await?;
        self.add_column_if_missing("rss_items", "image_urls", "TEXT")
            .await?;
        self.add_column_if_missing("tasks", "proxy_url", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing("tasks", "queue_id", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing("queues", "default_segments", "INTEGER NOT NULL DEFAULT 0")
            .await?;
        self.add_column_if_missing("tasks", "checksum", "TEXT NOT NULL DEFAULT ''")
            .await?;
        // 单任务 TLS 策略：旧任务安全迁移为严格验证（0）。
        self.add_column_if_missing("tasks", "ignore_tls_errors", "INTEGER NOT NULL DEFAULT 0")
            .await?;
        self.add_column_if_missing("queues", "default_user_agent", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing("tasks", "bt_selected_files", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing("tasks", "bt_rule_state", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing(
            "drop_folder_receipts",
            "source_label",
            "TEXT NOT NULL DEFAULT ''",
        )
        .await?;
        self.add_column_if_missing(
            "drop_folder_receipts",
            "source_line",
            "BIGINT NOT NULL DEFAULT 0",
        )
        .await?;
        self.add_column_if_missing("tasks", "bt_custom_name", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing("tasks", "orig_etag", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing("tasks", "orig_last_modified", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing("tasks", "file_missing", "INTEGER NOT NULL DEFAULT 0")
            .await?;
        self.add_column_if_missing("tasks", "is_directory", "INTEGER NOT NULL DEFAULT 0")
            .await?;
        self.add_column_if_missing("tasks", "audio_url", "TEXT NOT NULL DEFAULT ''")
            .await?;
        for column in [
            "http_partial_name",
            "audio_partial_name",
            "audio_output_name",
        ] {
            self.add_column_if_missing("tasks", column, "TEXT NOT NULL DEFAULT ''")
                .await?;
        }
        // 任务请求上下文（cookies/referrer/extra_headers JSON）持久化：resume
        // 时恢复鉴权上下文。鉴权站点（cookie+token 双因子的 fnOS、带
        // Authorization 的私有服务）没有它们 resume 必然 4xx。
        self.add_column_if_missing("tasks", "cookies", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing("tasks", "referrer", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing("tasks", "extra_headers", "TEXT NOT NULL DEFAULT ''")
            .await?;
        // Range 能力验证标记：hint 任务（跳过 probe、Range 未验证）建任务后置
        // 0，首响应证实支持（206/Accept-Ranges）时置回 1。resume 读取它决定
        // 是否延续「首连接 plain GET」保守启动（配额型端点对 bounded Range
        // 一律 400 且作废 token，resume 若落回默认 probe 会重新烧毁 token）。
        // 默认 1 = 旧任务/probe 任务行为完全不变。
        self.add_column_if_missing("tasks", "range_verified", "INTEGER NOT NULL DEFAULT 1")
            .await?;
        // 文件名来源：1 = 引擎自行推断（探测所得但非 Content-Disposition、URL 兜底），
        // HTTP 完成期可按实际响应证据精修；0 = 显式名 / CD 名 / 用户改名，主名永不改写，
        // 仅缺类型扩展名时按响应证据补扩展名。
        self.add_column_if_missing("tasks", "name_inferred", "INTEGER NOT NULL DEFAULT 0")
            .await?;
        // 实际 GET 响应观察到的命名证据（CD 解出的名字 / Content-Type），先写者胜。
        self.add_column_if_missing("tasks", "resp_name", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing("tasks", "resp_mime", "TEXT NOT NULL DEFAULT ''")
            .await?;
        // 插件惰性解析：仅存 resolver 插件 ID（不存解析结果，见 plugin 系统设计）。
        self.add_column_if_missing("tasks", "resolver_plugin_id", "TEXT NOT NULL DEFAULT ''")
            .await?;
        // 段行布局属主令牌（spawn generation）：每次多段下载 spawn 起飞时先写入
        // 自己的 generation，worker 段进度写入以它作存在性守卫——快速
        // pause→resume 后旧 spawn 迟到的写入（含 start_byte 恒 0 的段 0）全类
        // 失效，彻底关闭"迟到写落到重建后段行"的静默空洞窗口。进程内单调
        // （DownloadManager.generation），跨进程无需单调（旧进程已死）。
        self.add_column_if_missing("tasks", "segments_epoch", "INTEGER NOT NULL DEFAULT 0")
            .await?;
        // 任务结束时间（Unix 秒，字符串；空 = 尚未完成）。仅记录下载真正
        // 完成（status→3）的时刻，插件 onDone 等 hook 后处理不计入；任务
        // 重新开始下载（status→0/1/5）时清空，供重下后重新记录。
        self.add_column_if_missing("tasks", "completed_at", "TEXT NOT NULL DEFAULT ''")
            .await?;
        // 落盘文件的哈希记录（`algo=hex`，空 = 未计算）；维护规则见 `update_task_status`。
        self.add_column_if_missing("tasks", "file_hash", "TEXT NOT NULL DEFAULT ''")
            .await?;
        for ddl in [
            // v0.6.15-rc.1 按内容查找旧文件用的索引，功能已取消。
            "DROP INDEX IF EXISTS idx_reuse_size",
            "DROP INDEX IF EXISTS idx_reuse_hash",
            "CREATE INDEX IF NOT EXISTS idx_unfinished_tracks ON tasks(id) WHERE status <> 3 AND file_missing NOT IN (2, 4)",
        ] {
            sqlx::query(ddl).execute(&self.pool).await?;
        }
        // 队列内启动顺序（0 = 未显式排序，按 created_at 先来先启动）。
        self.add_column_if_missing("tasks", "queue_order", "INTEGER NOT NULL DEFAULT 0")
            .await?;
        // 新任务追加顺序与队列内排序共用覆盖索引；否则每次 MAX 都会扫描
        // 已有任务，大量逐条导入会在数据库层退化为 O(N²)。
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_tasks_queue_order ON tasks(queue_id, queue_order)",
        )
        .execute(&self.pool)
        .await?;
        // 队列启停状态与每日定时计划（IDM 式队列控制）。
        self.add_column_if_missing("queues", "is_running", "INTEGER NOT NULL DEFAULT 1")
            .await?;
        self.add_column_if_missing("queues", "schedule_enabled", "INTEGER NOT NULL DEFAULT 0")
            .await?;
        self.add_column_if_missing("queues", "schedule_start", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing("queues", "schedule_stop", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing("queues", "schedule_days", "INTEGER NOT NULL DEFAULT 127")
            .await?;
        // 多文件任务组：group_id 关联 task_groups.id（空 = 不属于任何组）；
        // resolver_item 为二段解析标识（不透明字符串，专用 getter，不进 TaskInfo）。
        self.add_column_if_missing("tasks", "group_id", "TEXT NOT NULL DEFAULT ''")
            .await?;
        // 组根推导前的基础目录：空目录清理止于此;旧组为空,回退按组名判定组根归属。
        self.add_column_if_missing("task_groups", "base_dir", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing("tasks", "resolver_item", "TEXT NOT NULL DEFAULT ''")
            .await?;
        // RSS 订阅溯源：任务由哪条订阅自动创建（空 = 非 RSS 来源）。
        // 反向回链在 `rss_items.task_id`，两侧都有是为了任一侧单独查询都
        // 不必扫另一张表（任务详情「来源」行 / 条目流「已下载」跳转）。
        self.add_column_if_missing("tasks", "rss_source_id", "TEXT NOT NULL DEFAULT ''")
            .await?;
        // 展示用原始来源链接。`.torrent` 文件任务的 `url` 是本地哨兵,
        // 右键「复制下载链接」拿到的是 `torrent-file://local` 这种噪音;
        // 有真实来源(RSS enclosure 直链)时写这里。空 = 回退 `url`。
        self.add_column_if_missing("tasks", "origin_url", "TEXT NOT NULL DEFAULT ''")
            .await?;
        // ProxyMode::Auto 的任务级最终链路（可追溯性）：wire 标签见
        // `auto_proxy::route`（direct / direct:sampled / direct:pinned /
        // direct:failover / proxy:cached / proxy:sampled / proxy:failover）。
        // 空 = 非 Auto 模式或任务从未启动。每次任务启动时由 manager 重写，
        // 运行中主导链路变化由 coordinator 侧多路径调度更新。
        self.add_column_if_missing("tasks", "auto_route", "TEXT NOT NULL DEFAULT ''")
            .await?;
        // 无人值守创建标记（外部接管/RSS 等自动化入口 + 「免打扰跳过二次选择」
        // 开启时置 1）：start/resume 读它决定 HLS/DASH 画质与插件变体选择是否
        // 跳过 HostSelection 弹窗、直接取默认值。BT 文件选择不读此列——建任务
        // 时已按「全部文件」写 bt_selected_files（既有三态语义，见 create_task）。
        self.add_column_if_missing("tasks", "unattended", "INTEGER NOT NULL DEFAULT 0")
            .await?;
        // 多插件冲突待选标记：建任务时多个已启用插件的 resolver 同时匹配且站点无可用默认
        // 插件 → 1，resolver_plugin_id 先绑回退插件；首次 resolve 前询问用户（无人值守
        // 按站点记录 / 回退插件）后改绑并清 0。任何显式改绑（set_task_resolver）同样清 0。
        self.add_column_if_missing(
            "tasks",
            "resolver_choice_pending",
            "INTEGER NOT NULL DEFAULT 0",
        )
        .await?;
        // 文件已存在询问的逐任务决定（'' / rename / overwrite / skip）：
        // 绑定「询问时的文件名」语义由 manager 保证；重命名/改目录/重新下载时清空。
        self.add_column_if_missing("tasks", "exists_decision", "TEXT NOT NULL DEFAULT ''")
            .await?;
        // BT 做种：上传量累计 / 完成时基线 / 做种状态机 / 起始时间
        // （见 bt_seeding.rs）。旧库缺列时所有做种写库与 TASK_COLUMNS
        // 查询都会直接报 "no such column"，必须幂等补齐。
        self.add_column_if_missing("tasks", "uploaded_bytes", "BIGINT NOT NULL DEFAULT 0")
            .await?;
        self.add_column_if_missing(
            "tasks",
            "uploaded_at_completion",
            "BIGINT NOT NULL DEFAULT 0",
        )
        .await?;
        self.add_column_if_missing("tasks", "seeding_status", "INTEGER NOT NULL DEFAULT 0")
            .await?;
        self.add_column_if_missing("tasks", "seeding_message", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing("tasks", "seeding_started_at", "INTEGER NOT NULL DEFAULT 0")
            .await?;
        self.add_column_if_missing("tasks", "seeding_time_secs", "INTEGER NOT NULL DEFAULT 0")
            .await?;
        // 任务级做种限制覆盖（-2=跟随全局、-1=不限、>=0 自定义；比率为千分比）。
        self.add_column_if_missing(
            "tasks",
            "seed_ratio_limit_milli",
            "INTEGER NOT NULL DEFAULT -2",
        )
        .await?;
        self.add_column_if_missing(
            "tasks",
            "seed_post_ratio_limit_milli",
            "INTEGER NOT NULL DEFAULT -2",
        )
        .await?;
        self.add_column_if_missing(
            "tasks",
            "seed_time_limit_minutes",
            "INTEGER NOT NULL DEFAULT -2",
        )
        .await?;
        self.add_column_if_missing(
            "tasks",
            "seed_inactive_time_limit_minutes",
            "INTEGER NOT NULL DEFAULT -2",
        )
        .await?;
        // 任务级做种上传限速（B/s；0 = 无单任务限制）。add 时烘焙进
        // librqbit AddTorrentOptions，live 句柄不热改。
        self.add_column_if_missing(
            "tasks",
            "seed_upload_limit_bps",
            "BIGINT NOT NULL DEFAULT 0",
        )
        .await?;
        // 手动恢复做种后的限制豁免标记（1 = 不受分享率 / 时长 / 不活跃限制约束，直到
        // 用户再次停止做种）。不进 `TASK_COLUMNS`，只经专用访问器读写。
        self.add_column_if_missing("tasks", "seed_limits_exempt", "INTEGER NOT NULL DEFAULT 0")
            .await?;
        // BT 选片方式（对齐 qBittorrent 右键「按顺序下载」「先下载首尾文件块」；
        // 都为 0 = 最稀有优先）。add 时烘焙，live 句柄经 SharedBtSession 热改。
        self.add_column_if_missing("tasks", "bt_sequential", "INTEGER NOT NULL DEFAULT 0")
            .await?;
        self.add_column_if_missing(
            "tasks",
            "bt_first_last_pieces_first",
            "INTEGER NOT NULL DEFAULT 0",
        )
        .await?;
        // 任务级 BT 下载限速（B/s；0 = 不限）与超级做种开关：add 时烘焙，live 句柄热改。
        self.add_column_if_missing(
            "tasks",
            "bt_download_limit_bps",
            "BIGINT NOT NULL DEFAULT 0",
        )
        .await?;
        self.add_column_if_missing("tasks", "bt_super_seeding", "INTEGER NOT NULL DEFAULT 0")
            .await?;
        // 逐文件优先级（逗号分隔，下标 = 种子内文件序号；空 = 未单独设置，按 `bt_selected_files`）
        // 与文件重命名表（JSON 对象：文件序号 → 任务目录内相对路径）。体积随文件数增长，
        // 不进 `TASK_COLUMNS`，走专用 getter。
        self.add_column_if_missing("tasks", "bt_file_priorities", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing("tasks", "bt_file_renames", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing("tasks", "bt_web_seeds", "TEXT NOT NULL DEFAULT '[]'")
            .await?;
        // 队列级上传限速（KB/s；0 = 不限）。BT add/re-add 时与任务级
        // 覆盖一起折算成 librqbit 上传上限，见 download_manager。
        self.add_column_if_missing("queues", "upload_limit_kbps", "BIGINT NOT NULL DEFAULT 0")
            .await?;
        // 加速来源累计字节（多 CDN / 智能代理 / 多网卡 / 社区；源站 = 已下载 − 各项之和）。
        // 与 `downloaded_bytes` 同步复位：见 `update_task_progress(_, 0)` /
        // `delete_segments` / `reset_segments_progress`。
        self.add_column_if_missing("tasks", "src_cdn_bytes", "BIGINT NOT NULL DEFAULT 0")
            .await?;
        self.add_column_if_missing("tasks", "src_proxy_bytes", "BIGINT NOT NULL DEFAULT 0")
            .await?;
        self.add_column_if_missing("tasks", "src_nic_bytes", "BIGINT NOT NULL DEFAULT 0")
            .await?;
        self.add_column_if_missing("tasks", "src_peer_bytes", "BIGINT NOT NULL DEFAULT 0")
            .await?;
        // 换源标记（SourceChange）：0 已结算，1 待比较文件大小，2 原 HLS 任务待确认新源。
        self.add_column_if_missing("tasks", "source_changed", "INTEGER NOT NULL DEFAULT 0")
            .await?;
        self.add_column_if_missing("tasks", "http_resume_identity", "TEXT NOT NULL DEFAULT ''")
            .await?;
        // Existing task progress may come from live reporting, not a synced writer.
        self.add_column_if_missing(
            "tasks",
            "http_single_resume_bytes",
            "BIGINT NOT NULL DEFAULT 0",
        )
        .await?;
        self.add_column_if_missing("tasks", "http_checksum_discard", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing("tasks", "offline_delivery", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing(
            "tasks",
            "offline_renewal_revoked",
            "INTEGER NOT NULL DEFAULT 0",
        )
        .await?;
        self.add_column_if_missing("tasks", "offline_audio_cleanup", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing("tasks", "audio_partial_version", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing(
            "tasks",
            "offline_failure_revision",
            "BIGINT NOT NULL DEFAULT 0",
        )
        .await?;
        self.add_column_if_missing(
            "tasks",
            "offline_failure_audio",
            "INTEGER NOT NULL DEFAULT 0",
        )
        .await?;
        // 外部捕获的分类目录路由（JSON，见 `category_route.rs`；空 = 保存目录即最终目录）。
        self.add_column_if_missing("tasks", "category_route", "TEXT NOT NULL DEFAULT ''")
            .await?;
        // 浏览器 POST 接管任务的请求方法（空 = GET）。请求体（常含一次性令牌）不落库，
        // 恢复 / 重试时据此明确拒绝，而不是改发 GET。
        self.add_column_if_missing("tasks", "request_method", "TEXT NOT NULL DEFAULT ''")
            .await?;
        self.add_column_if_missing("tasks", "edit_properties", "TEXT NOT NULL DEFAULT '{}'")
            .await?;
        self.add_column_if_missing("tasks", "html_only", "INTEGER NOT NULL DEFAULT 0")
            .await?;
        self.add_column_if_missing("tasks", "record_flv", "INTEGER NOT NULL DEFAULT 0")
            .await?;
        self.add_column_if_missing("tasks", "hls_hint", "INTEGER NOT NULL DEFAULT 0")
            .await?;
        self.add_column_if_missing("tasks", "manifest_singleton", "INTEGER NOT NULL DEFAULT 0")
            .await?;
        Ok(())
    }

    /// 幂等加列。PostgreSQL 有原生 `ADD COLUMN IF NOT EXISTS`；SQLite 没有
    /// 该语法，只能执行裸 `ADD COLUMN` 并把 "duplicate column"（列已存在的
    /// 正常幂等情形）静默视为成功，其他错误（磁盘满、损坏等）照常上抛。
    async fn add_column_if_missing(
        &self,
        table: &str,
        column: &str,
        decl: &str,
    ) -> Result<(), DbError> {
        match self.backend {
            Backend::Postgres => {
                let sql = format!("ALTER TABLE {table} ADD COLUMN IF NOT EXISTS {column} {decl}");
                sqlx::raw_sql(AssertSqlSafe(sql))
                    .execute(&self.pool)
                    .await?;
            }
            Backend::Sqlite => {
                let sql = format!("ALTER TABLE {table} ADD COLUMN {column} {decl}");
                if let Err(e) = sqlx::raw_sql(AssertSqlSafe(sql)).execute(&self.pool).await
                    && !e.to_string().to_lowercase().contains("duplicate column")
                {
                    return Err(e.into());
                }
            }
        }
        Ok(())
    }

    /// Insert default config values (only if not already set).
    pub async fn init_default_config(&self, default_save_dir: &str) -> Result<(), DbError> {
        #[cfg(feature = "bt")]
        let default_sub_urls = crate::config_defaults::default_subscription_urls();
        #[cfg(feature = "ed2k")]
        let default_ed2k_met_urls = crate::config_defaults::default_server_met_urls();
        // 每个安装只在端口键缺失时随机生成；已有配置（包括 eD2K 的 0）原样保留。
        // BT 只缺一个边界时沿用另一个，避免把手动端口拼成无效范围。
        #[cfg(feature = "bt")]
        let default_bt_port = match self.get_config("bt_port_start").await? {
            Some(port) => port,
            None => self
                .get_config("bt_port_end")
                .await?
                .unwrap_or_else(|| rand::random_range(49152u16..=65535).to_string()),
        };
        #[cfg(feature = "ed2k")]
        let default_ed2k_port = self
            .get_config("ed2k_listen_port")
            .await?
            .unwrap_or_else(|| {
                #[cfg(feature = "bt")]
                let bt_port = default_bt_port.parse::<u16>().ok();
                #[cfg(feature = "bt")]
                let port = loop {
                    let port = rand::random_range(49152u16..=65535);
                    if Some(port) != bt_port {
                        break port;
                    }
                };
                #[cfg(not(feature = "bt"))]
                let port = rand::random_range(49152u16..=65535);
                port.to_string()
            });
        #[cfg_attr(
            not(any(feature = "bt", feature = "ed2k")),
            allow(unused_mut, clippy::useless_vec)
        )]
        let mut defaults: Vec<(&str, &str)> = vec![
            ("default_save_dir", default_save_dir),
            ("default_segments", "0"),
            // Auto 模式最大连接数上限：advisor 推荐值经此裁剪。
            ("auto_max_connections", "16"),
            // 多 CDN 节点并发下载（实验性）：默认关；节点上限 0=自动（按文件
            // 大小/并发推导），1..=8 手动。
            ("cdn_multi_enabled", "0"),
            // CDN 加速网络（众包测速上报 + 云端推荐节点）：默认开，可在设置关闭。
            ("cdn_crowd_enabled", "1"),
            ("cdn_max_nodes", "0"),
            ("multi_nic_enabled", "0"),
            ("max_concurrent_tasks", "5"),
            ("speed_limit_bytes", "0"),
            // 全局 BT 上传限速（B/s）："0" = 不限。与 speed_limit_bytes
            // 解耦：后者只管下载，本键管 BT 上传（下载期上传 + 做种）。
            ("upload_limit_bytes", "0"),
            // 文件已存在时的处理方式："rename" = 自动编号改名（默认，现状）；
            // "overwrite" = 冲突仅来自磁盘上已存在的最终文件时保留原名，
            // 完成时覆盖旧文件（临时文件 / 并发任务预订仍照旧编号改名）。
            ("file_exists_behavior", "rename"),
            // 任务的文件被删除或移动时的动作："keep" = 保留任务记录（默认，
            // 仅标记 file_missing）；"delete" = 扫描到文件消失后自动删除任务记录。
            ("file_missing_action", "keep"),
            // 已完成任务记录保留天数：超期的「已完成」记录被自动清理（只删记录，
            // 不删文件，做种中的任务跳过）；"0" = 永不清理（默认）。
            ("completed_record_retention_days", "0"),
            // 空闲（无活跃/排队任务）时是否仍执行周期性文件跟踪扫描：
            // "0" = 完全空闲期跳过定时扫描（默认，避免唤醒 NAS 休眠硬盘）；
            // "1"/"true" = 照常扫描。窗口聚焦、手动重扫不受影响。
            ("idle_file_scan", "0"),
            // 自动重试：-1=无限，0=关闭，1..10=次数。延迟（秒）固定基值×已重试次数。
            ("max_auto_retries", "3"),
            ("auto_retry_delay_secs", "5"),
            ("auto_resume_on_start", "false"),
            ("close_to_tray", "true"),
            ("auto_startup", "false"),
            ("auto_check_update", "true"),
            // 匿名使用统计（每日活跃事件）；首装事件由 agent `analytics.rs` 一次性上报，不受此开关控制。
            ("analytics_enabled", "true"),
            ("proxy_mode", "none"),
            ("proxy_type", "http"),
            ("proxy_host", ""),
            ("proxy_port", ""),
            ("proxy_username", ""),
            ("proxy_password", ""),
            ("proxy_no_list", ""),
            ("global_user_agent", ""),
            (crate::site_request_headers::KEY, ""),
            (crate::site_user_agent::CONFIG_KEY, ""),
            // 本机 API 服务器（axum，见 native/api）：探活 / 脚本接管 /
            // aria2 兼容 / 管理 API。仅监听 127.0.0.1；token 为空表示
            // 接管/aria2 端点不鉴权（仍受自定义请求头门禁 + 下载确认弹框
            // 保护），管理 API 则强制要求 token。
            ("local_server_enabled", "true"),
            ("local_server_port", "17800"),
            ("local_server_token", ""),
            ("local_server_takeover_enabled", "true"),
            ("local_server_jsonrpc_enabled", "true"),
            ("local_server_api_enabled", "false"),
        ];
        // BitTorrent 相关默认值：没有 `bt` feature 的构建（iOS 商店）既不读也不暴露这些键。
        #[cfg(feature = "bt")]
        defaults.extend([
            // 启动自动续种："1" = 上次退出时仍在做种/排队的已完成任务，
            // 重启后自动重新挂载做种；"0" = 保持停止态。
            ("bt_auto_reseed", "1"),
            // 完成后自动做种："1" = BT 任务下载完成后注册做种者继续上传；
            // "0" = 完成即停止做种（librqbit 侧暂停）。完成时实时读库，热生效。
            ("bt_seed_enabled", "1"),
            ("bt_enabled", "true"),
            ("bt_enable_dht", "true"),
            ("bt_enable_upnp", "true"),
            ("bt_enable_utp", "true"),
            ("bt_port_start", &default_bt_port),
            ("bt_port_end", &default_bt_port),
            // MSE 三态逃生开关（disabled/enabled/forced），无 UI，经 config API/CLI 可设。
            ("bt_mse_mode", "enabled"),
            ("bt_custom_trackers", ""),
            ("bt_piece_order", "rarest"),
            ("bt_first_last_pieces_first", "false"),
            // Tracker 订阅：默认启用，订阅社区流行的两个精选列表
            // （XIU2/TrackersListCollection + ngosang/trackerslist）。
            // cache 由订阅刷新流程写入，updated_at=0 表示从未更新。
            ("bt_tracker_sub_enabled", "true"),
            ("bt_tracker_sub_urls", &default_sub_urls),
            ("bt_tracker_sub_cache", ""),
            ("bt_tracker_sub_updated_at", "0"),
            ("torrent_assoc_prompted", "false"),
        ]);
        // eD2K 相关默认值：同上，仅 `ed2k` feature 下播种。
        #[cfg(feature = "ed2k")]
        defaults.extend([
            // eD2K 服务器列表（逗号分隔 host:port）—— 用户手填/覆盖用。
            // 公共服务器高频轮换；订阅缓存（ed2k_server_sub_cache）是主要来源，
            // 二者在找源时合并。以下为写作时常见的长期在线服务器。
            (
                "ed2k_server_list",
                "176.123.5.89:4725,45.82.80.155:5687,85.121.5.137:4232,176.123.2.239:4232,145.239.2.134:4661,91.208.162.87:4232,37.15.61.236:4232",
            ),
            // eD2K 服务器订阅（server.met）：默认启用，订阅社区维护列表。
            // cache 由订阅刷新流程写入，updated_at=0 表示从未更新。
            ("ed2k_server_sub_enabled", "true"),
            ("ed2k_server_sub_urls", &default_ed2k_met_urls),
            ("ed2k_server_sub_cache", ""),
            ("ed2k_server_sub_updated_at", "0"),
            // eD2K 客户端：TCP 监听端口（首次随机固定，0=OS 每次选）、
            // UPnP 争取 HighID、Kad DHT 去中心化找源。
            ("ed2k_listen_port", &default_ed2k_port),
            ("ed2k_enable_upnp", "true"),
            ("ed2k_enable_kad", "true"),
            // Kad bootstrap：nodes.dat 订阅地址（每行一个，社区维护）+ 合并后的缓存
            // （base64）+ 缓存里的节点数与更新时刻。
            (
                "ed2k_nodes_dat_url",
                "https://upd.emule-security.org/nodes.dat",
            ),
            ("ed2k_nodes_dat_cache", ""),
            ("ed2k_nodes_dat_count", "0"),
            ("ed2k_nodes_dat_updated_at", "0"),
        ]);
        // 数据纪元：建库时生成一次（已存在则保留），换库 / 重置数据目录后自然不同；
        // 云同步把观察基线绑定到它，纪元变化时按新设备合并、不推墓碑。
        let data_epoch = uuid::Uuid::new_v4().simple().to_string();
        defaults.push(("data_epoch", data_epoch.as_str()));
        // 同一事务写入，避免首次启动中断后只留下 BT 范围的一个边界。
        let mut transaction = self.pool.begin().await?;
        for (key, value) in &defaults {
            sqlx::query(
                "INSERT INTO config (key, value) VALUES ($1, $2)
                 ON CONFLICT (key) DO NOTHING",
            )
            .bind(*key)
            .bind(*value)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        self.migrate_idle_file_scan_default_off().await?;
        self.migrate_completed_at_backfill().await?;
        #[cfg(feature = "ed2k")]
        self.migrate_ed2k_server_sub_https().await?;
        Ok(())
    }

    /// 一次性迁移：`idle_file_scan` 曾以 "1" 播种却从未被 daemon 读取/暴露，
    /// 现默认改为关闭。仅在迁移标记首次写入成功时把遗留的 "1"/"true" 改为 "0"，
    /// 此后用户自行设置的值不再被覆盖。标记与改值在同一事务。
    async fn migrate_idle_file_scan_default_off(&self) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        let marked = sqlx::query(
            "INSERT INTO config (key, value) VALUES ('migration_idle_file_scan_off', '1')
             ON CONFLICT (key) DO NOTHING",
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if marked > 0 {
            sqlx::query(
                "UPDATE config SET value = '0'
                 WHERE key = 'idle_file_scan' AND value IN ('1', 'true')",
            )
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// 一次性迁移：保留期清理依赖 `completed_at`，而旧版本完成的任务可能没有该时间戳。
    /// 仅在迁移标记首次写入成功时，把「已完成但 completed_at 为空」的行补写为当前时刻，
    /// 让遗留记录的保留窗口从升级时开始计算（不会因缺时间戳而被立即清理或永不清理）。
    /// 标记与回填在同一事务。
    async fn migrate_completed_at_backfill(&self) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        let marked = sqlx::query(
            "INSERT INTO config (key, value) VALUES ('migration_completed_at_backfill', '1')
             ON CONFLICT (key) DO NOTHING",
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if marked > 0 {
            sqlx::query(
                "UPDATE tasks SET completed_at = $1 WHERE status = 3 AND completed_at = ''",
            )
            .bind(chrono_now())
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    #[cfg(feature = "ed2k")]
    /// 一次性迁移：`ed2k_server_sub_urls` 曾以明文
    /// `http://upd.emule-security.org/server.met` 播种，该列表无校验和，
    /// 明文传输可被中间人替换；同一端点 https 内容一致，改为 https。
    /// 仅在迁移标记首次写入成功时改写，此后用户自行填写的 http 地址不再被覆盖。
    async fn migrate_ed2k_server_sub_https(&self) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        let marked = sqlx::query(
            "INSERT INTO config (key, value) VALUES ('migration_ed2k_server_sub_https', '1')
             ON CONFLICT (key) DO NOTHING",
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if marked > 0 {
            sqlx::query(
                "UPDATE config
                 SET value = REPLACE(value, 'http://upd.emule-security.org/server.met',
                                     'https://upd.emule-security.org/server.met')
                 WHERE key = 'ed2k_server_sub_urls'",
            )
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
