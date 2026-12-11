//! 云同步设置的稳定 wire 键、所有权与 daemon 映射。

use serde_json::Value;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingOwner {
    Daemon,
    Agent,
    Preferences,
    Excluded,
    /// 集合范围键（RSS / Webhook / 插件）：成员各自成键，由 agent 的集合同步处理，不经偏好 / daemon 配置。
    Collection,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SettingSpec {
    pub key: &'static str,
    pub owner: SettingOwner,
    pub storage_key: &'static str,
    /// 未经用户选择时是否同步；`false` = 设备相关，默认本机专属，用户可在同步范围里开启。
    pub default_synced: bool,
    /// 引入该项的目录代次（见 [`SYNC_CATALOG_GENERATION`]）。
    pub since_generation: u32,
}

/// 同步目录代次：新版本加入同步项时 +1。已开同步的设备升级后在下一轮同步前整盘拉取一次，让云端已有的
/// 新项落地、本机值播种；新项立即按目录默认值参与同步，无需用户确认。
pub const SYNC_CATALOG_GENERATION: u32 = 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingValueKind {
    Boolean,
    Integer,
    Float,
    String,
}

macro_rules! spec {
    ($key:literal, $owner:ident) => {
        SettingSpec {
            key: $key,
            owner: SettingOwner::$owner,
            storage_key: $key,
            default_synced: true,
            since_generation: 1,
        }
    };
    ($key:literal, $owner:ident, $storage:literal) => {
        SettingSpec {
            key: $key,
            owner: SettingOwner::$owner,
            storage_key: $storage,
            default_synced: true,
            since_generation: 1,
        }
    };
}

/// 第 2 代目录项：`synced` = 默认是否同步。
macro_rules! spec2 {
    ($key:literal, $owner:ident, $synced:literal) => {
        SettingSpec {
            key: $key,
            owner: SettingOwner::$owner,
            storage_key: $key,
            default_synced: $synced,
            since_generation: 2,
        }
    };
    ($key:literal, $owner:ident, $storage:literal, $synced:literal) => {
        SettingSpec {
            key: $key,
            owner: SettingOwner::$owner,
            storage_key: $storage,
            default_synced: $synced,
            since_generation: 2,
        }
    };
}

/// 同步范围页的分组；由键推导，四端只渲染 agent 下发的结果。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum SyncGroup {
    Appearance,
    General,
    Ui,
    Download,
    Notify,
    Proxy,
    Bt,
    BtGuard,
    Ed2k,
    Categories,
    Rss,
    Webhooks,
    Plugins,
}

impl SyncGroup {
    /// 稳定 wire id。
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::Appearance => "appearance",
            Self::General => "general",
            Self::Ui => "ui",
            Self::Download => "download",
            Self::Notify => "notify",
            Self::Proxy => "proxy",
            Self::Bt => "bt",
            Self::BtGuard => "btGuard",
            Self::Ed2k => "ed2k",
            Self::Categories => "categories",
            Self::Rss => "rss",
            Self::Webhooks => "webhooks",
            Self::Plugins => "plugins",
        }
    }
}

/// 目录键所属分组；目录外键为 `None`。
#[must_use]
pub fn sync_group(key: &str) -> Option<SyncGroup> {
    let spec = setting_spec(key)?;
    let key = spec.key;
    if key == "download.notify_on_complete"
        || key == "desktop.notify_on_fail"
        || key.starts_with("desktop.sound.")
    {
        return Some(SyncGroup::Notify);
    }
    if key == "custom_categories" {
        return Some(SyncGroup::Categories);
    }
    if key.starts_with("bt.guard.") {
        return Some(SyncGroup::BtGuard);
    }
    Some(match key.split('.').next().unwrap_or_default() {
        "appearance" => SyncGroup::Appearance,
        "ui" => SyncGroup::Ui,
        "download" => SyncGroup::Download,
        "proxy" => SyncGroup::Proxy,
        "bt" => SyncGroup::Bt,
        "ed2k" => SyncGroup::Ed2k,
        "rss" => SyncGroup::Rss,
        "webhooks" => SyncGroup::Webhooks,
        "plugins" => SyncGroup::Plugins,
        _ => SyncGroup::General,
    })
}

/// 值是否只对本设备有意义（不推送、也不被云端值覆盖），如提示音的 `file:<绝对路径>`。
#[must_use]
pub fn is_device_value(key: &str, value: &Value) -> bool {
    crate::sound::SOUND_PREF_KEYS.contains(&key)
        && value
            .as_str()
            .is_some_and(|text| text.starts_with(crate::sound::SOUND_VALUE_FILE_PREFIX))
}

/// 自定义主题集合的同步范围键：进同步目录只为「在此设备同步的范围」分组与本机专属开关，
/// 本身从不承载值；每个主题是独立键 `appearance.custom_themes.<编码 id>`（见 [`custom_theme_key`]），
/// 值为主题文件原文。逐主题成键让导入 / 删除各自 LWW，并发编辑不会互相覆盖整张列表。
pub const CUSTOM_THEMES_KEY: &str = "appearance.custom_themes";
const CUSTOM_THEME_KEY_PREFIX: &str = "appearance.custom_themes.";
/// 自定义主题 id 的最大字节数（GPUI 主题库的 id 清洗规则同此上限）。
pub const MAX_CUSTOM_THEME_ID_LEN: usize = 64;
/// 单个同步值序列化后的字节上限，镜像 FluxCloud `sync::MAX_VALUE_BYTES`：
/// 超限条目会让整批推送被拒，因此在写入时就拦下。
pub const MAX_SYNC_VALUE_BYTES: usize = 64 * 1024;

/// 保留旧客户端云同步键，另含 GPUI 专属的 `ui.show_activity_*`、
/// `custom_categories`（自定义分类，推送时剥离各设备不同的 `saveDir`）、[`CUSTOM_THEMES_KEY`]
/// （自定义主题集合）与 [`FILE_ICON_PACK_KEY`]（GPUI / Web 文件图标包），共 59 个；
/// 另含 20 个 `bt.guard.*`（BT 防吸血；`bt_guard_report_enabled` 设备本地，不进目录）。
pub const SYNC_SETTING_SPECS: &[SettingSpec] = &[
    spec!("appearance.theme_mode", Preferences),
    spec!("appearance.dark_theme", Preferences),
    spec!("appearance.light_theme", Preferences),
    spec!("appearance.color_scheme", Preferences),
    spec!("appearance.custom_color", Preferences),
    spec!("appearance.custom_themes", Preferences),
    spec!("appearance.file_icon_pack", Preferences),
    spec!("general.locale", Preferences),
    spec!("general.update_channel", Preferences),
    spec!("general.auto_check_update", Preferences),
    spec!("general.clipboard_watch", Preferences),
    spec!("general.floating_ball_enabled", Preferences),
    spec!("general.floating_ball_active_only", Preferences),
    spec!("ui.show_sidebar_status", Preferences),
    spec!("ui.show_sidebar_queues", Preferences),
    spec!("ui.show_sidebar_category", Preferences),
    spec!("ui.show_sidebar_rss", Preferences),
    spec!("ui.show_activity_rss", Preferences),
    spec!("ui.show_activity_webhooks", Preferences),
    spec!("ui.show_activity_assistant", Preferences),
    spec!("ui.show_activity_theme", Preferences),
    spec!("ui.show_activity_account", Preferences),
    spec!("ui.show_titlebar_pause_all", Preferences),
    spec!("ui.show_titlebar_resume_all", Preferences),
    spec!("ui.show_titlebar_settings", Preferences),
    spec!("ui.show_titlebar_theme", Preferences),
    spec!(
        "download.max_concurrent_tasks",
        Daemon,
        "max_concurrent_tasks"
    ),
    spec!("download.default_segments", Daemon, "default_segments"),
    spec!(
        "download.auto_max_connections",
        Daemon,
        "auto_max_connections"
    ),
    spec!("download.cdn_multi_enabled", Daemon, "cdn_multi_enabled"),
    spec!("download.cdn_max_nodes", Daemon, "cdn_max_nodes"),
    spec!("download.speed_limit_bytes", Daemon, "speed_limit_bytes"),
    spec!("download.max_auto_retries", Daemon, "max_auto_retries"),
    spec!(
        "download.auto_retry_delay_secs",
        Daemon,
        "auto_retry_delay_secs"
    ),
    spec!(
        "download.auto_resume_on_start",
        Daemon,
        "auto_resume_on_start"
    ),
    spec!("download.remember_last_save_dir", Preferences),
    spec!("download.use_server_time", Daemon, "use_server_time"),
    spec!("download.global_user_agent", Daemon, "global_user_agent"),
    spec!("download.notify_on_complete", Agent),
    spec!("download.silent_download", Agent),
    spec!("download.keep_awake", Agent),
    spec!("bt.enabled", Daemon, "bt_enabled"),
    spec!("bt.enable_dht", Daemon, "bt_enable_dht"),
    spec!("bt.enable_upnp", Daemon, "bt_enable_upnp"),
    spec!("bt.enable_utp", Daemon, "bt_enable_utp"),
    spec!("bt.custom_trackers", Daemon, "bt_custom_trackers"),
    spec!("bt.piece_order", Daemon, "bt_piece_order"),
    spec!(
        "bt.first_last_pieces_first",
        Daemon,
        "bt_first_last_pieces_first"
    ),
    spec!("bt.tracker_sub_enabled", Daemon, "bt_tracker_sub_enabled"),
    spec!("bt.tracker_sub_urls", Daemon, "bt_tracker_sub_urls"),
    spec!("bt.seed_ratio_limit", Daemon, "bt_seed_ratio_limit"),
    spec!(
        "bt.seed_post_ratio_limit",
        Daemon,
        "bt_seed_post_ratio_limit"
    ),
    spec!(
        "bt.seed_time_limit_minutes",
        Daemon,
        "bt_seed_time_limit_minutes"
    ),
    spec!(
        "bt.seed_inactive_time_limit_minutes",
        Daemon,
        "bt_seed_inactive_time_limit_minutes"
    ),
    spec!("bt.seed_limit_operator", Daemon, "bt_seed_limit_operator"),
    spec!("bt.seed_then_action", Daemon, "bt_seed_then_action"),
    spec!("bt.seed_max_active", Daemon, "bt_seed_max_active"),
    spec!("bt.guard.enabled", Daemon, "bt_guard_enabled"),
    spec!("bt.guard.rule_excessive", Daemon, "bt_guard_rule_excessive"),
    spec!("bt.guard.rule_rerequest", Daemon, "bt_guard_rule_rerequest"),
    spec!("bt.guard.rule_rewind", Daemon, "bt_guard_rule_rewind"),
    spec!("bt.guard.rule_lag", Daemon, "bt_guard_rule_lag"),
    spec!(
        "bt.guard.rule_fingerprint",
        Daemon,
        "bt_guard_rule_fingerprint"
    ),
    spec!("bt.guard.cloud_mode", Daemon, "bt_guard_cloud_mode"),
    spec!(
        "bt.guard.excess_ratio_pct",
        Daemon,
        "bt_guard_excess_ratio_pct"
    ),
    spec!(
        "bt.guard.min_torrent_mib",
        Daemon,
        "bt_guard_min_torrent_mib"
    ),
    spec!(
        "bt.guard.rewind_tolerance_pct",
        Daemon,
        "bt_guard_rewind_tolerance_pct"
    ),
    spec!("bt.guard.throttle_kib", Daemon, "bt_guard_throttle_kib"),
    spec!("bt.guard.ban_base_hours", Daemon, "bt_guard_ban_base_hours"),
    spec!("bt.guard.ban_max_days", Daemon, "bt_guard_ban_max_days"),
    spec!(
        "bt.guard.downloading_max_action",
        Daemon,
        "bt_guard_downloading_max_action"
    ),
    spec!("bt.guard.skip_private", Daemon, "bt_guard_skip_private"),
    spec!("bt.guard.skip_lan", Daemon, "bt_guard_skip_lan"),
    spec!("bt.guard.ipv6_prefix", Daemon, "bt_guard_ipv6_prefix"),
    spec!("bt.guard.filter_urls", Daemon, "bt_guard_filter_urls"),
    spec!("bt.guard.client_rules", Daemon, "bt_guard_client_rules"),
    spec!("bt.guard.cloud_enabled", Daemon, "bt_guard_cloud_enabled"),
    spec!("ed2k.enable_kad", Daemon, "ed2k_enable_kad"),
    spec!("ed2k.enable_upnp", Daemon, "ed2k_enable_upnp"),
    spec!("ed2k.server_list", Daemon, "ed2k_server_list"),
    spec!("ed2k.server_sub_enabled", Daemon, "ed2k_server_sub_enabled"),
    spec!("ed2k.server_sub_urls", Daemon, "ed2k_server_sub_urls"),
    spec!("custom_categories", Preferences),
    // ── 第 2 代 ──
    spec2!(
        "download.file_exists_behavior",
        Daemon,
        "file_exists_behavior",
        true
    ),
    spec2!(
        "download.file_missing_action",
        Daemon,
        "file_missing_action",
        true
    ),
    spec2!("download.dedup_same_url", Daemon, "dedup_same_url", true),
    spec2!(
        "download.hash_after_download",
        Daemon,
        "hash_after_download",
        true
    ),
    spec2!("download.hash_algorithm", Daemon, "hash_algorithm", true),
    spec2!(
        "download.completed_record_retention_days",
        Daemon,
        "completed_record_retention_days",
        true
    ),
    spec2!(
        "download.upload_limit_bytes",
        Daemon,
        "upload_limit_bytes",
        true
    ),
    spec2!("download.user_agent_presets", Preferences, true),
    spec2!(
        "general.component_mirror_base",
        Daemon,
        "component_mirror_base",
        true
    ),
    spec2!("desktop.shortcuts.app", Preferences, false),
    spec2!("desktop.shortcuts.global", Preferences, false),
    spec2!("desktop.notify_on_fail", Preferences, true),
    spec2!("desktop.sound.task_started", Preferences, true),
    spec2!("desktop.sound.task_completed", Preferences, true),
    spec2!("desktop.sound.task_failed", Preferences, true),
    spec2!("desktop.sound.queue_started", Preferences, true),
    spec2!("desktop.sound.queue_finished", Preferences, true),
    spec2!("bt.enable_lsd", Daemon, "bt_enable_lsd", true),
    spec2!("bt.enable_webseed", Daemon, "bt_enable_webseed", true),
    spec2!(
        "bt.announce_all_tiers",
        Daemon,
        "bt_announce_all_tiers",
        true
    ),
    spec2!(
        "bt.announce_all_trackers",
        Daemon,
        "bt_announce_all_trackers",
        true
    ),
    spec2!(
        "bt.selection_auto_default",
        Daemon,
        "bt_selection_auto_default",
        true
    ),
    spec2!("bt.seed_enabled", Daemon, "bt_seed_enabled", true),
    spec2!("bt.auto_reseed", Daemon, "bt_auto_reseed", true),
    spec2!("bt.mse_mode", Daemon, "bt_mse_mode", true),
    spec2!("bt.utp_congestion", Daemon, "bt_utp_congestion", true),
    spec2!(
        "bt.seed_time_limit_unit",
        Daemon,
        "bt_seed_time_limit_unit",
        true
    ),
    spec2!(
        "bt.seed_inactive_time_limit_unit",
        Daemon,
        "bt_seed_inactive_time_limit_unit",
        true
    ),
    spec2!("bt.upload_slots", Daemon, "bt_upload_slots", false),
    spec2!("bt.max_connections", Daemon, "bt_max_connections", false),
    spec2!(
        "bt.max_connections_per_torrent",
        Daemon,
        "bt_max_connections_per_torrent",
        false
    ),
    spec2!("bt.proxy_enabled", Daemon, "bt_proxy_enabled", false),
    spec2!("bt.proxy_peers", Daemon, "bt_proxy_peers", false),
    spec2!("bt.proxy_source", Daemon, "bt_proxy_source", false),
    spec2!("bt.i2p_enabled", Daemon, "bt_i2p_enabled", false),
    spec2!("bt.i2p_mixed", Daemon, "bt_i2p_mixed", false),
    spec2!("proxy.mode", Daemon, "proxy_mode", false),
    spec2!("proxy.type", Daemon, "proxy_type", false),
    spec2!("proxy.host", Daemon, "proxy_host", false),
    spec2!("proxy.port", Daemon, "proxy_port", false),
    spec2!("proxy.username", Daemon, "proxy_username", false),
    spec2!("proxy.no_list", Daemon, "proxy_no_list", false),
    spec2!("proxy.protocol_http", Daemon, "proxy_protocol_http", false),
    spec2!("proxy.protocol_ftp", Daemon, "proxy_protocol_ftp", false),
    spec2!("proxy.protocol_hls", Daemon, "proxy_protocol_hls", false),
    spec2!("proxy.protocol_dash", Daemon, "proxy_protocol_dash", false),
    spec2!("proxy.protocol_bt", Daemon, "proxy_protocol_bt", false),
    spec2!("proxy.protocol_ed2k", Daemon, "proxy_protocol_ed2k", false),
    spec2!("proxy.rules", Daemon, "proxy_rules", false),
    spec2!("rss.sources", Collection, true),
    spec2!("webhooks.endpoints", Collection, true),
    spec2!("plugins.installed", Collection, true),
    spec2!("plugins.settings", Collection, true),
    spec2!("ui.show_activity_offline", Preferences, true),
];

/// 第 2 代 daemon 目录项的值域直接取 daemon 配置目录，不另维护一份范围表。
fn gen2_daemon_kind(key: &str) -> Option<crate::daemon_config::DaemonConfigKind> {
    let spec = SYNC_SETTING_SPECS
        .iter()
        .find(|spec| spec.key == key && spec.since_generation >= 2)?;
    if spec.owner != SettingOwner::Daemon {
        return None;
    }
    crate::daemon_config::daemon_config_field(spec.storage_key).map(|field| field.kind)
}

fn validate_gen2(key: &str, value: &Value) -> Option<Result<(), String>> {
    use crate::daemon_config::DaemonConfigKind;
    if let Some(kind) = gen2_daemon_kind(key) {
        let wire = match (kind, value) {
            (DaemonConfigKind::Bool, Value::Bool(flag)) => flag.to_string(),
            (DaemonConfigKind::Integer { .. }, Value::Number(number)) if number.is_i64() => {
                number.to_string()
            }
            (DaemonConfigKind::Float { .. }, Value::Number(number)) => number.to_string(),
            (DaemonConfigKind::Enum(_) | DaemonConfigKind::Text, Value::String(text)) => {
                text.clone()
            }
            _ => return Some(Err(format!("{key} has wrong value type"))),
        };
        let storage = setting_spec(key).map_or(key, |spec| spec.storage_key);
        return Some(
            crate::daemon_config::normalize_daemon_config_value(storage, &wire)
                .map(|_| ())
                .map_err(|error| format!("{error}")),
        );
    }
    let result = match key {
        "desktop.notify_on_fail" => value
            .as_bool()
            .map(|_| ())
            .ok_or_else(|| format!("{key} must be boolean")),
        "download.user_agent_presets" => value
            .as_array()
            .map(|_| ())
            .ok_or_else(|| format!("{key} must be an array")),
        "desktop.shortcuts.app" | "desktop.shortcuts.global" => value
            .as_object()
            .map(|_| ())
            .ok_or_else(|| format!("{key} must be an object")),
        key if crate::sound::SOUND_PREF_KEYS.contains(&key) => match value.as_str() {
            Some(crate::sound::SOUND_VALUE_OFF | crate::sound::SOUND_VALUE_SYSTEM) => Ok(()),
            Some(text) if text.starts_with(crate::sound::SOUND_VALUE_FILE_PREFIX) => Ok(()),
            _ => Err(format!("{key} has unknown value")),
        },
        _ => return None,
    };
    Some(result)
}

/// 键的同步目录条目；自定义主题键（`appearance.custom_themes.<id>`）归入 [`CUSTOM_THEMES_KEY`]。
#[must_use]
pub fn setting_spec(key: &str) -> Option<&'static SettingSpec> {
    let key = sync_scope_key(key);
    SYNC_SETTING_SPECS.iter().find(|spec| spec.key == key)
}

/// 键的同步范围键：自定义主题键归入 [`CUSTOM_THEMES_KEY`]，其余为自身。本机专属按范围键判定。
#[must_use]
pub fn sync_scope_key(key: &str) -> &str {
    if key
        .strip_prefix(CUSTOM_THEME_KEY_PREFIX)
        .is_some_and(|encoded| is_segmented(encoded, '.'))
    {
        CUSTOM_THEMES_KEY
    } else if let Some(scope) = crate::sync_collections::collection_scope_of(key) {
        scope
    } else {
        key
    }
}

/// 自定义主题 id → 偏好 / 同步键。id 须为规范形式（段 `[a-z0-9_]+` 以单个 `-` 相连，
/// 不超过 [`MAX_CUSTOM_THEME_ID_LEN`] 字节）；`-` 编码为 `.`，因而可逆且满足云端键名规则
/// `^[a-z0-9_]+(\.[a-z0-9_]+)*$`。
#[must_use]
pub fn custom_theme_key(id: &str) -> Option<String> {
    is_custom_theme_id(id).then(|| format!("{CUSTOM_THEME_KEY_PREFIX}{}", id.replace('-', ".")))
}

/// 偏好 / 同步键 → 自定义主题 id；不是主题键时为 `None`。
#[must_use]
pub fn custom_theme_id(key: &str) -> Option<String> {
    let encoded = key.strip_prefix(CUSTOM_THEME_KEY_PREFIX)?;
    is_segmented(encoded, '.').then(|| encoded.replace('.', "-"))
}

/// 规范的自定义主题 id（见 [`custom_theme_key`]）。
#[must_use]
pub fn is_custom_theme_id(id: &str) -> bool {
    is_segmented(id, '-')
}

/// 主题文件原文作为同步值时不超过 [`MAX_SYNC_VALUE_BYTES`]（按 JSON 字符串转义后计）。
#[must_use]
pub fn custom_theme_fits_sync(text: &str) -> bool {
    serde_json::to_vec(text).is_ok_and(|bytes| bytes.len() <= MAX_SYNC_VALUE_BYTES)
}

/// 文件图标包选择（GPUI / Web 任务列表）：`builtin:<id>` 或 `custom:<id>`，id 规则同自定义主题。
pub const FILE_ICON_PACK_KEY: &str = "appearance.file_icon_pack";

/// 合法的图标包引用：`builtin:<id>` / `custom:<id>`（id 见 [`is_custom_theme_id`]）。
#[must_use]
pub fn is_icon_pack_ref(value: &str) -> bool {
    value.split_once(':').is_some_and(|(source, id)| {
        matches!(source, "builtin" | "custom") && is_custom_theme_id(id)
    })
}

/// 非空、不超过 [`MAX_CUSTOM_THEME_ID_LEN`] 字节，由 `separator` 分隔的 `[a-z0-9_]+` 段。
fn is_segmented(text: &str, separator: char) -> bool {
    !text.is_empty()
        && text.len() <= MAX_CUSTOM_THEME_ID_LEN
        && text.split(separator).all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        })
}

#[must_use]
pub fn setting_value_kind(key: &str) -> SettingValueKind {
    if boolean_key(key) {
        SettingValueKind::Boolean
    } else if integer_key(key) {
        SettingValueKind::Integer
    } else if float_key(key) {
        SettingValueKind::Float
    } else {
        SettingValueKind::String
    }
}

/// 校验同步目录键的值；自定义主题键以其范围键（`setting_spec(key).key`）校验。
pub fn validate_value(key: &str, value: &Value) -> Result<(), String> {
    if let Some(scope) = crate::sync_collections::collection_scope_of(key) {
        return value
            .as_object()
            .map(|_| ())
            .ok_or_else(|| format!("{scope} member must be an object"));
    }
    if key == "custom_categories" {
        return validate_custom_categories(value);
    }
    if key == CUSTOM_THEMES_KEY {
        return validate_custom_theme(value);
    }
    if let Some(result) = validate_gen2(key, value) {
        return result;
    }
    if boolean_key(key) {
        return value
            .as_bool()
            .map(|_| ())
            .ok_or_else(|| format!("{key} must be boolean"));
    }
    if integer_key(key) {
        let value = value
            .as_i64()
            .ok_or_else(|| format!("{key} must be integer"))?;
        let (minimum, maximum) = integer_range(key);
        return (minimum..=maximum)
            .contains(&value)
            .then_some(())
            .ok_or_else(|| format!("{key} must be between {minimum} and {maximum}"));
    }
    if float_key(key) {
        return value
            .as_f64()
            .filter(|value| value.is_finite() && *value >= 0.0)
            .map(|_| ())
            .ok_or_else(|| format!("{key} must be a non-negative number"));
    }
    let value = value
        .as_str()
        .ok_or_else(|| format!("{key} must be string"))?;
    match key {
        "appearance.theme_mode" if !matches!(value, "system" | "light" | "dark") => {
            Err(format!("{key} has unknown value"))
        }
        FILE_ICON_PACK_KEY if !is_icon_pack_ref(value) => {
            Err(format!("{key} must be builtin:<id> or custom:<id>"))
        }
        "general.update_channel" if !matches!(value, "stable" | "frontier") => {
            Err(format!("{key} has unknown value"))
        }
        "bt.piece_order" if !matches!(value, "rarest" | "sequential") => {
            Err(format!("{key} has unknown value"))
        }
        "bt.seed_limit_operator" if !matches!(value, "or" | "and") => {
            Err(format!("{key} has unknown value"))
        }
        "bt.seed_then_action" if !matches!(value, "stop" | "delete" | "delete_files") => {
            Err(format!("{key} has unknown value"))
        }
        "bt.guard.rule_excessive"
        | "bt.guard.rule_rerequest"
        | "bt.guard.rule_rewind"
        | "bt.guard.rule_lag"
        | "bt.guard.rule_fingerprint"
        | "bt.guard.cloud_mode"
            if !matches!(value, "off" | "observe" | "enforce") =>
        {
            Err(format!("{key} has unknown value"))
        }
        "bt.guard.downloading_max_action"
            if !matches!(value, "observe" | "throttle" | "choke" | "ban") =>
        {
            Err(format!("{key} has unknown value"))
        }
        _ => Ok(()),
    }
}

pub fn value_to_daemon_config(spec: &SettingSpec, value: &Value) -> Result<String, String> {
    validate_value(spec.key, value)?;
    match value {
        Value::Bool(value) => Ok(value.to_string()),
        Value::Number(value) => Ok(value.to_string()),
        Value::String(value) => Ok(value.clone()),
        _ => Err(format!("{} has unsupported config value", spec.key)),
    }
}

pub fn daemon_config_to_value(spec: &SettingSpec, value: &str) -> Result<Value, String> {
    if boolean_key(spec.key) {
        return match value {
            "true" | "1" => Ok(Value::Bool(true)),
            "false" | "0" => Ok(Value::Bool(false)),
            _ => Err(format!("{} has invalid boolean config", spec.key)),
        };
    }
    if integer_key(spec.key) {
        return value
            .parse::<i64>()
            .map(Value::from)
            .map_err(|error| error.to_string());
    }
    if float_key(spec.key) {
        let value = value.parse::<f64>().map_err(|error| error.to_string())?;
        return serde_json::Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| format!("{} has invalid float config", spec.key));
    }
    Ok(Value::String(value.to_owned()))
}

/// `custom_categories` 的线上形态：分类对象数组，或与 Flutter 偏好同形的 JSON 数组字符串。
fn validate_custom_categories(value: &Value) -> Result<(), String> {
    let parsed;
    let list = match value {
        Value::Array(list) => list,
        Value::String(text) => {
            parsed = serde_json::from_str::<Value>(text)
                .map_err(|error| format!("custom_categories is not valid JSON: {error}"))?;
            parsed
                .as_array()
                .ok_or_else(|| "custom_categories must be a JSON array".to_owned())?
        }
        _ => return Err("custom_categories must be an array".to_owned()),
    };
    if list.iter().all(Value::is_object) {
        Ok(())
    } else {
        Err("custom_categories entries must be objects".to_owned())
    }
}

/// 单个自定义主题的线上形态：主题文件原文（JSON 对象文本），转义后不超过 [`MAX_SYNC_VALUE_BYTES`]。
fn validate_custom_theme(value: &Value) -> Result<(), String> {
    let text = value
        .as_str()
        .ok_or_else(|| "custom theme must be the theme file text".to_owned())?;
    if !custom_theme_fits_sync(text) {
        return Err(format!("custom theme exceeds {MAX_SYNC_VALUE_BYTES} bytes"));
    }
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(_)) => Ok(()),
        Ok(_) => Err("custom theme must be a JSON object".to_owned()),
        Err(error) => Err(format!("custom theme is not valid JSON: {error}")),
    }
}

fn boolean_key(key: &str) -> bool {
    matches!(
        key,
        "general.auto_check_update"
            | "general.clipboard_watch"
            | "general.floating_ball_enabled"
            | "general.floating_ball_active_only"
            | "ui.show_sidebar_status"
            | "ui.show_sidebar_queues"
            | "ui.show_sidebar_category"
            | "ui.show_sidebar_rss"
            | "ui.show_activity_rss"
            | "ui.show_activity_webhooks"
            | "ui.show_activity_assistant"
            | "ui.show_activity_offline"
            | "ui.show_activity_theme"
            | "ui.show_activity_account"
            | "ui.show_titlebar_pause_all"
            | "ui.show_titlebar_resume_all"
            | "ui.show_titlebar_settings"
            | "ui.show_titlebar_theme"
            | "download.cdn_multi_enabled"
            | "download.auto_resume_on_start"
            | "download.remember_last_save_dir"
            | "download.use_server_time"
            | "download.notify_on_complete"
            | "download.silent_download"
            | "download.keep_awake"
            | "bt.enabled"
            | "bt.enable_dht"
            | "bt.enable_upnp"
            | "bt.enable_utp"
            | "bt.tracker_sub_enabled"
            | "bt.first_last_pieces_first"
            | "bt.guard.enabled"
            | "bt.guard.skip_private"
            | "bt.guard.skip_lan"
            | "bt.guard.cloud_enabled"
            | "ed2k.enable_kad"
            | "ed2k.enable_upnp"
            | "ed2k.server_sub_enabled"
    ) || gen2_daemon_kind(key) == Some(crate::daemon_config::DaemonConfigKind::Bool)
        || key == "desktop.notify_on_fail"
}

fn integer_key(key: &str) -> bool {
    matches!(
        key,
        "appearance.custom_color"
            | "download.max_concurrent_tasks"
            | "download.default_segments"
            | "download.auto_max_connections"
            | "download.cdn_max_nodes"
            | "download.speed_limit_bytes"
            | "download.max_auto_retries"
            | "download.auto_retry_delay_secs"
            | "bt.seed_time_limit_minutes"
            | "bt.seed_inactive_time_limit_minutes"
            | "bt.seed_max_active"
            | "bt.guard.excess_ratio_pct"
            | "bt.guard.min_torrent_mib"
            | "bt.guard.rewind_tolerance_pct"
            | "bt.guard.throttle_kib"
            | "bt.guard.ban_base_hours"
            | "bt.guard.ban_max_days"
            | "bt.guard.ipv6_prefix"
    ) || matches!(
        gen2_daemon_kind(key),
        Some(crate::daemon_config::DaemonConfigKind::Integer { .. })
    )
}

fn float_key(key: &str) -> bool {
    matches!(key, "bt.seed_ratio_limit" | "bt.seed_post_ratio_limit")
        || matches!(
            gen2_daemon_kind(key),
            Some(crate::daemon_config::DaemonConfigKind::Float { .. })
        )
}

fn integer_range(key: &str) -> (i64, i64) {
    match key {
        // Flutter `Color.toARGB32()`：无符号 32 位 ARGB。
        "appearance.custom_color" => (0, i64::from(u32::MAX)),
        "download.max_concurrent_tasks" => (1, 1024),
        "download.default_segments" => (0, crate::daemon_config::MAX_TASK_SEGMENTS as i64),
        "download.auto_max_connections" => (0, 128),
        "download.cdn_max_nodes" => (0, 8),
        "download.max_auto_retries" => (-1, 20),
        "download.auto_retry_delay_secs" => (0, 86_400),
        "bt.guard.excess_ratio_pct" => (110, 2000),
        "bt.guard.min_torrent_mib" => (0, 1_048_576),
        "bt.guard.rewind_tolerance_pct" => (0, 100),
        "bt.guard.throttle_kib" => (1, 1_048_576),
        "bt.guard.ban_base_hours" => (1, 720),
        "bt.guard.ban_max_days" => (1, 365),
        "bt.guard.ipv6_prefix" => (48, 128),
        _ => (0, i64::MAX),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use serde_json::json;

    use super::{
        CUSTOM_THEMES_KEY, FILE_ICON_PACK_KEY, MAX_SYNC_VALUE_BYTES, SYNC_CATALOG_GENERATION,
        SYNC_SETTING_SPECS, SettingOwner, SyncGroup, custom_theme_id, custom_theme_key,
        is_device_value, setting_spec, sync_group, sync_scope_key, validate_value,
    };

    #[test]
    fn catalog_has_exact_unique_flutter_count_and_namespaced_daemon_mapping() {
        let gen1 = SYNC_SETTING_SPECS
            .iter()
            .filter(|spec| spec.since_generation == 1)
            .count();
        assert_eq!(gen1, 83);
        assert_eq!(SYNC_SETTING_SPECS.len(), 137);
        assert_eq!(
            SYNC_SETTING_SPECS
                .iter()
                .map(|spec| spec.key)
                .collect::<HashSet<_>>()
                .len(),
            137
        );
        let spec = setting_spec("download.max_concurrent_tasks").expect("download spec");
        assert_eq!(spec.owner, SettingOwner::Daemon);
        assert_eq!(spec.storage_key, "max_concurrent_tasks");
        assert!(setting_spec("ui.show_sidebar_status").is_some());
        // 侧栏「设备区」显隐是设备本地偏好，永不入目录。
        assert!(setting_spec("ui.show_sidebar_devices").is_none());
        assert!(setting_spec("download.capture_device_rules").is_none());
    }

    #[test]
    fn generation_two_items_validate_through_the_daemon_catalog() {
        assert!(
            SYNC_SETTING_SPECS
                .iter()
                .all(|spec| spec.since_generation <= SYNC_CATALOG_GENERATION)
        );
        assert!(validate_value("download.file_exists_behavior", &json!("skip")).is_ok());
        assert!(validate_value("download.file_exists_behavior", &json!("bogus")).is_err());
        assert!(validate_value("bt.seed_enabled", &json!(true)).is_ok());
        assert!(validate_value("bt.seed_enabled", &json!("true")).is_err());
        assert!(validate_value("proxy.port", &json!("8080")).is_ok());
        assert!(validate_value("proxy.port", &json!(8080)).is_err());
        assert!(validate_value("desktop.sound.task_failed", &json!("system")).is_ok());
        assert!(validate_value("desktop.sound.task_failed", &json!("loud")).is_err());
        // 代理设置默认本机专属（用户 2026-11-30 决定）；代理密码与站点请求头永不进目录。
        assert!(!setting_spec("proxy.mode").expect("proxy").default_synced);
        assert!(setting_spec("proxy.password").is_none());
        assert!(setting_spec("download.site_request_headers").is_none());
    }

    #[test]
    fn groups_and_device_values() {
        assert_eq!(
            sync_group("desktop.sound.task_failed"),
            Some(SyncGroup::Notify)
        );
        assert_eq!(
            sync_group("download.notify_on_complete"),
            Some(SyncGroup::Notify)
        );
        assert_eq!(sync_group("bt.guard.enabled"), Some(SyncGroup::BtGuard));
        assert_eq!(sync_group("proxy.mode"), Some(SyncGroup::Proxy));
        assert_eq!(sync_group("not.a.key"), None);
        assert!(is_device_value(
            "desktop.sound.task_failed",
            &json!("file:/a.wav")
        ));
        assert!(!is_device_value(
            "desktop.sound.task_failed",
            &json!("system")
        ));
    }

    #[test]
    fn validation_preserves_zero_auto_and_negative_infinite_retry_semantics() {
        assert!(validate_value("download.auto_max_connections", &json!(0)).is_ok());
        assert!(validate_value("download.max_auto_retries", &json!(-1)).is_ok());
        assert!(validate_value("bt.seed_then_action", &json!("delete_files")).is_ok());
        assert!(validate_value("bt.seed_then_action", &json!("remove")).is_err());
    }

    #[test]
    fn custom_color_accepts_flutter_argb32_integer_only() {
        assert!(validate_value("appearance.custom_color", &json!(0xFF11_2233_u32)).is_ok());
        assert!(validate_value("appearance.custom_color", &json!(u32::MAX)).is_ok());
        assert!(validate_value("appearance.custom_color", &json!(-1)).is_err());
        assert!(validate_value("appearance.custom_color", &json!("ff112233")).is_err());
    }

    #[test]
    fn file_icon_pack_accepts_canonical_pack_refs_only() {
        for value in ["builtin:material", "custom:my-pack_2"] {
            assert!(
                validate_value(FILE_ICON_PACK_KEY, &json!(value)).is_ok(),
                "{value}"
            );
        }
        for value in [
            json!("material"),
            json!("theme:x"),
            json!("custom:A"),
            json!(1),
        ] {
            assert!(
                validate_value(FILE_ICON_PACK_KEY, &value).is_err(),
                "{value}"
            );
        }
    }

    #[test]
    fn custom_categories_accepts_object_array_or_flutter_json_string_only() {
        assert!(validate_value("custom_categories", &json!([{"id": "a"}])).is_ok());
        assert!(validate_value("custom_categories", &json!([])).is_ok());
        assert!(validate_value("custom_categories", &json!(r#"[{"id":"a"}]"#)).is_ok());
        assert!(validate_value("custom_categories", &json!("not json")).is_err());
        assert!(validate_value("custom_categories", &json!(r#"{"id":"a"}"#)).is_err());
        assert!(validate_value("custom_categories", &json!([1, 2])).is_err());
        assert!(validate_value("custom_categories", &json!(true)).is_err());
    }

    #[test]
    fn custom_theme_keys_round_trip_and_satisfy_the_cloud_key_grammar() {
        let key = custom_theme_key("nord-square_2").expect("canonical id");
        assert_eq!(key, "appearance.custom_themes.nord.square_2");
        assert_eq!(custom_theme_id(&key).as_deref(), Some("nord-square_2"));
        assert_eq!(sync_scope_key(&key), CUSTOM_THEMES_KEY);
        assert_eq!(
            setting_spec(&key).map(|spec| spec.key),
            Some(CUSTOM_THEMES_KEY)
        );
        let longest = "a".repeat(64);
        assert!(custom_theme_key(&longest).is_some());
        // 非规范 id（大写、空段、越长、越界字符）不成键，避免与云端键名规则或文件名冲突。
        for id in [
            "",
            "Nord",
            "a--b",
            "-a",
            "a-",
            "a.b",
            "../x",
            &"a".repeat(65),
        ] {
            assert!(custom_theme_key(id).is_none(), "{id:?}");
        }
        // 范围键本身与非规范后缀都不是主题键。
        for key in [
            CUSTOM_THEMES_KEY,
            "appearance.custom_themes.",
            "appearance.custom_themes.a..b",
            "appearance.custom_themes.A",
        ] {
            assert_eq!(custom_theme_id(key), None, "{key}");
            assert_eq!(sync_scope_key(key), key);
        }
    }

    #[test]
    fn custom_theme_values_are_object_text_within_the_cloud_value_limit() {
        let key = custom_theme_key("ocean").expect("key");
        let spec = setting_spec(&key).expect("theme spec");
        assert_eq!(spec.owner, SettingOwner::Preferences);
        assert!(validate_value(spec.key, &json!(r#"{"meta":{"id":"ocean"}}"#)).is_ok());
        assert!(validate_value(spec.key, &json!({"meta": {}})).is_err());
        assert!(validate_value(spec.key, &json!("[1]")).is_err());
        assert!(validate_value(spec.key, &json!("{")).is_err());
        let padded = format!(r#"{{"pad":"{}"}}"#, "x".repeat(MAX_SYNC_VALUE_BYTES));
        assert!(validate_value(spec.key, &json!(padded)).is_err());
        // 转义计入上限：引号在线上翻倍成 `\"`。
        let quotes = format!(r#"{{"pad":"{}"}}"#, "\\\"".repeat(MAX_SYNC_VALUE_BYTES / 3));
        assert!(validate_value(spec.key, &json!(quotes)).is_err());
    }
}

#[cfg(test)]
mod bt_guard_tests {
    use serde_json::json;

    use super::{SYNC_SETTING_SPECS, SettingOwner, setting_spec, validate_value};
    use crate::daemon_config::{
        DaemonConfigKind, daemon_config_field, normalize_daemon_config_value,
    };

    #[test]
    fn guard_specs_map_to_daemon_keys_with_matching_kinds() {
        let specs: Vec<_> = SYNC_SETTING_SPECS
            .iter()
            .filter(|spec| spec.key.starts_with("bt.guard."))
            .collect();
        assert_eq!(specs.len(), 20);
        for spec in specs {
            assert_eq!(spec.owner, SettingOwner::Daemon, "{}", spec.key);
            assert_eq!(
                spec.storage_key,
                format!("bt_guard_{}", &spec.key["bt.guard.".len()..]),
                "{}",
                spec.key
            );
            let field = daemon_config_field(spec.storage_key).expect("daemon field");
            // 同步层与 daemon 目录的值域必须一致：daemon 默认值能过同步校验。
            let wire = match field.kind {
                DaemonConfigKind::Bool => json!(field.default == "true"),
                DaemonConfigKind::Integer { .. } => json!(field.default.parse::<i64>().unwrap()),
                _ => json!(field.default),
            };
            assert!(validate_value(spec.key, &wire).is_ok(), "{}", spec.key);
        }
    }

    #[test]
    fn guard_ranges_match_daemon_catalog() {
        for (key, lo, hi) in [
            ("excess_ratio_pct", 110_i64, 2000_i64),
            ("min_torrent_mib", 0, 1_048_576),
            ("rewind_tolerance_pct", 0, 100),
            ("throttle_kib", 1, 1_048_576),
            ("ban_base_hours", 1, 720),
            ("ban_max_days", 1, 365),
            ("ipv6_prefix", 48, 128),
        ] {
            let sync = format!("bt.guard.{key}");
            let daemon = format!("bt_guard_{key}");
            assert!(validate_value(&sync, &json!(lo)).is_ok(), "{sync}");
            assert!(validate_value(&sync, &json!(hi)).is_ok(), "{sync}");
            assert!(validate_value(&sync, &json!(lo - 1)).is_err(), "{sync}");
            assert!(validate_value(&sync, &json!(hi + 1)).is_err(), "{sync}");
            assert!(validate_value(&sync, &json!("1")).is_err(), "{sync}");
            assert!(normalize_daemon_config_value(&daemon, &lo.to_string()).is_ok());
            assert!(normalize_daemon_config_value(&daemon, &(lo - 1).to_string()).is_err());
            assert!(normalize_daemon_config_value(&daemon, &(hi + 1).to_string()).is_err());
        }
    }

    #[test]
    fn guard_enums_and_booleans_are_validated() {
        for key in [
            "rule_excessive",
            "rule_rerequest",
            "rule_rewind",
            "rule_lag",
            "rule_fingerprint",
            "cloud_mode",
        ] {
            let sync = format!("bt.guard.{key}");
            for ok in ["off", "observe", "enforce"] {
                assert!(validate_value(&sync, &json!(ok)).is_ok(), "{sync}={ok}");
            }
            assert!(validate_value(&sync, &json!("ban")).is_err(), "{sync}");
            assert!(validate_value(&sync, &json!(true)).is_err(), "{sync}");
        }
        for ok in ["observe", "throttle", "choke", "ban"] {
            assert!(validate_value("bt.guard.downloading_max_action", &json!(ok)).is_ok());
        }
        assert!(validate_value("bt.guard.downloading_max_action", &json!("enforce")).is_err());
        for key in ["enabled", "skip_private", "skip_lan", "cloud_enabled"] {
            let sync = format!("bt.guard.{key}");
            assert!(validate_value(&sync, &json!(true)).is_ok(), "{sync}");
            assert!(validate_value(&sync, &json!("true")).is_err(), "{sync}");
        }
        assert!(validate_value("bt.guard.filter_urls", &json!("https://a\nhttps://b")).is_ok());
        assert!(validate_value("bt.guard.filter_urls", &json!(1)).is_err());
        assert!(validate_value("bt.guard.client_rules", &json!("[]")).is_ok());
        assert!(validate_value("bt.guard.client_rules", &json!([])).is_err());
    }

    #[test]
    fn device_local_and_read_only_guard_keys_are_not_synced() {
        assert!(setting_spec("bt.guard.report_enabled").is_none());
        assert!(setting_spec("bt.guard.cloud_cache").is_none());
    }
}

/// 同步目录只增不改：已发布客户端（尤其原生移动端，按自带目录把同步键写进 `agent.preferences.patch` /
/// `agent.sync.setLocalOnly`）依赖这些键在以后所有主机上仍然存在、归属与存储键不变。
/// 新增键直接追加到 [`SYNC_SETTING_SPECS`]；确需下线某键时，主机必须继续接受它（别名映射），不能从这里删除。
#[cfg(test)]
mod frozen_catalog_tests {
    use super::{SYNC_SETTING_SPECS, SettingOwner};

    const FROZEN: &[(&str, SettingOwner, &str)] = &[
        (
            "appearance.theme_mode",
            SettingOwner::Preferences,
            "appearance.theme_mode",
        ),
        (
            "appearance.dark_theme",
            SettingOwner::Preferences,
            "appearance.dark_theme",
        ),
        (
            "appearance.light_theme",
            SettingOwner::Preferences,
            "appearance.light_theme",
        ),
        (
            "appearance.color_scheme",
            SettingOwner::Preferences,
            "appearance.color_scheme",
        ),
        (
            "appearance.custom_color",
            SettingOwner::Preferences,
            "appearance.custom_color",
        ),
        (
            "appearance.custom_themes",
            SettingOwner::Preferences,
            "appearance.custom_themes",
        ),
        (
            "appearance.file_icon_pack",
            SettingOwner::Preferences,
            "appearance.file_icon_pack",
        ),
        (
            "general.locale",
            SettingOwner::Preferences,
            "general.locale",
        ),
        (
            "general.update_channel",
            SettingOwner::Preferences,
            "general.update_channel",
        ),
        (
            "general.auto_check_update",
            SettingOwner::Preferences,
            "general.auto_check_update",
        ),
        (
            "general.clipboard_watch",
            SettingOwner::Preferences,
            "general.clipboard_watch",
        ),
        (
            "general.floating_ball_enabled",
            SettingOwner::Preferences,
            "general.floating_ball_enabled",
        ),
        (
            "general.floating_ball_active_only",
            SettingOwner::Preferences,
            "general.floating_ball_active_only",
        ),
        (
            "ui.show_sidebar_status",
            SettingOwner::Preferences,
            "ui.show_sidebar_status",
        ),
        (
            "ui.show_sidebar_queues",
            SettingOwner::Preferences,
            "ui.show_sidebar_queues",
        ),
        (
            "ui.show_sidebar_category",
            SettingOwner::Preferences,
            "ui.show_sidebar_category",
        ),
        (
            "ui.show_sidebar_rss",
            SettingOwner::Preferences,
            "ui.show_sidebar_rss",
        ),
        (
            "ui.show_activity_rss",
            SettingOwner::Preferences,
            "ui.show_activity_rss",
        ),
        (
            "ui.show_activity_webhooks",
            SettingOwner::Preferences,
            "ui.show_activity_webhooks",
        ),
        (
            "ui.show_activity_assistant",
            SettingOwner::Preferences,
            "ui.show_activity_assistant",
        ),
        (
            "ui.show_activity_offline",
            SettingOwner::Preferences,
            "ui.show_activity_offline",
        ),
        (
            "ui.show_activity_theme",
            SettingOwner::Preferences,
            "ui.show_activity_theme",
        ),
        (
            "ui.show_activity_account",
            SettingOwner::Preferences,
            "ui.show_activity_account",
        ),
        (
            "ui.show_titlebar_pause_all",
            SettingOwner::Preferences,
            "ui.show_titlebar_pause_all",
        ),
        (
            "ui.show_titlebar_resume_all",
            SettingOwner::Preferences,
            "ui.show_titlebar_resume_all",
        ),
        (
            "ui.show_titlebar_settings",
            SettingOwner::Preferences,
            "ui.show_titlebar_settings",
        ),
        (
            "ui.show_titlebar_theme",
            SettingOwner::Preferences,
            "ui.show_titlebar_theme",
        ),
        (
            "download.max_concurrent_tasks",
            SettingOwner::Daemon,
            "max_concurrent_tasks",
        ),
        (
            "download.default_segments",
            SettingOwner::Daemon,
            "default_segments",
        ),
        (
            "download.auto_max_connections",
            SettingOwner::Daemon,
            "auto_max_connections",
        ),
        (
            "download.cdn_multi_enabled",
            SettingOwner::Daemon,
            "cdn_multi_enabled",
        ),
        (
            "download.cdn_max_nodes",
            SettingOwner::Daemon,
            "cdn_max_nodes",
        ),
        (
            "download.speed_limit_bytes",
            SettingOwner::Daemon,
            "speed_limit_bytes",
        ),
        (
            "download.max_auto_retries",
            SettingOwner::Daemon,
            "max_auto_retries",
        ),
        (
            "download.auto_retry_delay_secs",
            SettingOwner::Daemon,
            "auto_retry_delay_secs",
        ),
        (
            "download.auto_resume_on_start",
            SettingOwner::Daemon,
            "auto_resume_on_start",
        ),
        (
            "download.remember_last_save_dir",
            SettingOwner::Preferences,
            "download.remember_last_save_dir",
        ),
        (
            "download.use_server_time",
            SettingOwner::Daemon,
            "use_server_time",
        ),
        (
            "download.global_user_agent",
            SettingOwner::Daemon,
            "global_user_agent",
        ),
        (
            "download.notify_on_complete",
            SettingOwner::Agent,
            "download.notify_on_complete",
        ),
        (
            "download.silent_download",
            SettingOwner::Agent,
            "download.silent_download",
        ),
        (
            "download.keep_awake",
            SettingOwner::Agent,
            "download.keep_awake",
        ),
        ("bt.enabled", SettingOwner::Daemon, "bt_enabled"),
        ("bt.enable_dht", SettingOwner::Daemon, "bt_enable_dht"),
        ("bt.enable_upnp", SettingOwner::Daemon, "bt_enable_upnp"),
        ("bt.enable_utp", SettingOwner::Daemon, "bt_enable_utp"),
        (
            "bt.custom_trackers",
            SettingOwner::Daemon,
            "bt_custom_trackers",
        ),
        ("bt.piece_order", SettingOwner::Daemon, "bt_piece_order"),
        (
            "bt.first_last_pieces_first",
            SettingOwner::Daemon,
            "bt_first_last_pieces_first",
        ),
        (
            "bt.tracker_sub_enabled",
            SettingOwner::Daemon,
            "bt_tracker_sub_enabled",
        ),
        (
            "bt.tracker_sub_urls",
            SettingOwner::Daemon,
            "bt_tracker_sub_urls",
        ),
        (
            "bt.seed_ratio_limit",
            SettingOwner::Daemon,
            "bt_seed_ratio_limit",
        ),
        (
            "bt.seed_post_ratio_limit",
            SettingOwner::Daemon,
            "bt_seed_post_ratio_limit",
        ),
        (
            "bt.seed_time_limit_minutes",
            SettingOwner::Daemon,
            "bt_seed_time_limit_minutes",
        ),
        (
            "bt.seed_inactive_time_limit_minutes",
            SettingOwner::Daemon,
            "bt_seed_inactive_time_limit_minutes",
        ),
        (
            "bt.seed_limit_operator",
            SettingOwner::Daemon,
            "bt_seed_limit_operator",
        ),
        (
            "bt.seed_then_action",
            SettingOwner::Daemon,
            "bt_seed_then_action",
        ),
        (
            "bt.seed_max_active",
            SettingOwner::Daemon,
            "bt_seed_max_active",
        ),
        ("bt.guard.enabled", SettingOwner::Daemon, "bt_guard_enabled"),
        (
            "bt.guard.rule_excessive",
            SettingOwner::Daemon,
            "bt_guard_rule_excessive",
        ),
        (
            "bt.guard.rule_rerequest",
            SettingOwner::Daemon,
            "bt_guard_rule_rerequest",
        ),
        (
            "bt.guard.rule_rewind",
            SettingOwner::Daemon,
            "bt_guard_rule_rewind",
        ),
        (
            "bt.guard.rule_lag",
            SettingOwner::Daemon,
            "bt_guard_rule_lag",
        ),
        (
            "bt.guard.rule_fingerprint",
            SettingOwner::Daemon,
            "bt_guard_rule_fingerprint",
        ),
        (
            "bt.guard.cloud_mode",
            SettingOwner::Daemon,
            "bt_guard_cloud_mode",
        ),
        (
            "bt.guard.excess_ratio_pct",
            SettingOwner::Daemon,
            "bt_guard_excess_ratio_pct",
        ),
        (
            "bt.guard.min_torrent_mib",
            SettingOwner::Daemon,
            "bt_guard_min_torrent_mib",
        ),
        (
            "bt.guard.rewind_tolerance_pct",
            SettingOwner::Daemon,
            "bt_guard_rewind_tolerance_pct",
        ),
        (
            "bt.guard.throttle_kib",
            SettingOwner::Daemon,
            "bt_guard_throttle_kib",
        ),
        (
            "bt.guard.ban_base_hours",
            SettingOwner::Daemon,
            "bt_guard_ban_base_hours",
        ),
        (
            "bt.guard.ban_max_days",
            SettingOwner::Daemon,
            "bt_guard_ban_max_days",
        ),
        (
            "bt.guard.downloading_max_action",
            SettingOwner::Daemon,
            "bt_guard_downloading_max_action",
        ),
        (
            "bt.guard.skip_private",
            SettingOwner::Daemon,
            "bt_guard_skip_private",
        ),
        (
            "bt.guard.skip_lan",
            SettingOwner::Daemon,
            "bt_guard_skip_lan",
        ),
        (
            "bt.guard.ipv6_prefix",
            SettingOwner::Daemon,
            "bt_guard_ipv6_prefix",
        ),
        (
            "bt.guard.filter_urls",
            SettingOwner::Daemon,
            "bt_guard_filter_urls",
        ),
        (
            "bt.guard.client_rules",
            SettingOwner::Daemon,
            "bt_guard_client_rules",
        ),
        (
            "bt.guard.cloud_enabled",
            SettingOwner::Daemon,
            "bt_guard_cloud_enabled",
        ),
        ("ed2k.enable_kad", SettingOwner::Daemon, "ed2k_enable_kad"),
        ("ed2k.enable_upnp", SettingOwner::Daemon, "ed2k_enable_upnp"),
        ("ed2k.server_list", SettingOwner::Daemon, "ed2k_server_list"),
        (
            "ed2k.server_sub_enabled",
            SettingOwner::Daemon,
            "ed2k_server_sub_enabled",
        ),
        (
            "ed2k.server_sub_urls",
            SettingOwner::Daemon,
            "ed2k_server_sub_urls",
        ),
        (
            "custom_categories",
            SettingOwner::Preferences,
            "custom_categories",
        ),
        (
            "download.file_exists_behavior",
            SettingOwner::Daemon,
            "file_exists_behavior",
        ),
        (
            "download.file_missing_action",
            SettingOwner::Daemon,
            "file_missing_action",
        ),
        (
            "download.dedup_same_url",
            SettingOwner::Daemon,
            "dedup_same_url",
        ),
        (
            "download.hash_after_download",
            SettingOwner::Daemon,
            "hash_after_download",
        ),
        (
            "download.hash_algorithm",
            SettingOwner::Daemon,
            "hash_algorithm",
        ),
        (
            "download.completed_record_retention_days",
            SettingOwner::Daemon,
            "completed_record_retention_days",
        ),
        (
            "download.upload_limit_bytes",
            SettingOwner::Daemon,
            "upload_limit_bytes",
        ),
        (
            "download.user_agent_presets",
            SettingOwner::Preferences,
            "download.user_agent_presets",
        ),
        (
            "general.component_mirror_base",
            SettingOwner::Daemon,
            "component_mirror_base",
        ),
        (
            "desktop.shortcuts.app",
            SettingOwner::Preferences,
            "desktop.shortcuts.app",
        ),
        (
            "desktop.shortcuts.global",
            SettingOwner::Preferences,
            "desktop.shortcuts.global",
        ),
        (
            "desktop.notify_on_fail",
            SettingOwner::Preferences,
            "desktop.notify_on_fail",
        ),
        (
            "desktop.sound.task_started",
            SettingOwner::Preferences,
            "desktop.sound.task_started",
        ),
        (
            "desktop.sound.task_completed",
            SettingOwner::Preferences,
            "desktop.sound.task_completed",
        ),
        (
            "desktop.sound.task_failed",
            SettingOwner::Preferences,
            "desktop.sound.task_failed",
        ),
        (
            "desktop.sound.queue_started",
            SettingOwner::Preferences,
            "desktop.sound.queue_started",
        ),
        (
            "desktop.sound.queue_finished",
            SettingOwner::Preferences,
            "desktop.sound.queue_finished",
        ),
        ("bt.enable_lsd", SettingOwner::Daemon, "bt_enable_lsd"),
        (
            "bt.enable_webseed",
            SettingOwner::Daemon,
            "bt_enable_webseed",
        ),
        (
            "bt.announce_all_tiers",
            SettingOwner::Daemon,
            "bt_announce_all_tiers",
        ),
        (
            "bt.announce_all_trackers",
            SettingOwner::Daemon,
            "bt_announce_all_trackers",
        ),
        (
            "bt.selection_auto_default",
            SettingOwner::Daemon,
            "bt_selection_auto_default",
        ),
        ("bt.seed_enabled", SettingOwner::Daemon, "bt_seed_enabled"),
        ("bt.auto_reseed", SettingOwner::Daemon, "bt_auto_reseed"),
        ("bt.mse_mode", SettingOwner::Daemon, "bt_mse_mode"),
        (
            "bt.utp_congestion",
            SettingOwner::Daemon,
            "bt_utp_congestion",
        ),
        (
            "bt.seed_time_limit_unit",
            SettingOwner::Daemon,
            "bt_seed_time_limit_unit",
        ),
        (
            "bt.seed_inactive_time_limit_unit",
            SettingOwner::Daemon,
            "bt_seed_inactive_time_limit_unit",
        ),
        ("bt.upload_slots", SettingOwner::Daemon, "bt_upload_slots"),
        (
            "bt.max_connections",
            SettingOwner::Daemon,
            "bt_max_connections",
        ),
        (
            "bt.max_connections_per_torrent",
            SettingOwner::Daemon,
            "bt_max_connections_per_torrent",
        ),
        ("bt.proxy_enabled", SettingOwner::Daemon, "bt_proxy_enabled"),
        ("bt.proxy_peers", SettingOwner::Daemon, "bt_proxy_peers"),
        ("bt.proxy_source", SettingOwner::Daemon, "bt_proxy_source"),
        ("bt.i2p_enabled", SettingOwner::Daemon, "bt_i2p_enabled"),
        ("bt.i2p_mixed", SettingOwner::Daemon, "bt_i2p_mixed"),
        ("proxy.mode", SettingOwner::Daemon, "proxy_mode"),
        ("proxy.type", SettingOwner::Daemon, "proxy_type"),
        ("proxy.host", SettingOwner::Daemon, "proxy_host"),
        ("proxy.port", SettingOwner::Daemon, "proxy_port"),
        ("proxy.username", SettingOwner::Daemon, "proxy_username"),
        ("proxy.no_list", SettingOwner::Daemon, "proxy_no_list"),
        (
            "proxy.protocol_http",
            SettingOwner::Daemon,
            "proxy_protocol_http",
        ),
        (
            "proxy.protocol_ftp",
            SettingOwner::Daemon,
            "proxy_protocol_ftp",
        ),
        (
            "proxy.protocol_hls",
            SettingOwner::Daemon,
            "proxy_protocol_hls",
        ),
        (
            "proxy.protocol_dash",
            SettingOwner::Daemon,
            "proxy_protocol_dash",
        ),
        (
            "proxy.protocol_bt",
            SettingOwner::Daemon,
            "proxy_protocol_bt",
        ),
        (
            "proxy.protocol_ed2k",
            SettingOwner::Daemon,
            "proxy_protocol_ed2k",
        ),
        ("proxy.rules", SettingOwner::Daemon, "proxy_rules"),
        ("rss.sources", SettingOwner::Collection, "rss.sources"),
        (
            "webhooks.endpoints",
            SettingOwner::Collection,
            "webhooks.endpoints",
        ),
        (
            "plugins.installed",
            SettingOwner::Collection,
            "plugins.installed",
        ),
        (
            "plugins.settings",
            SettingOwner::Collection,
            "plugins.settings",
        ),
    ];

    #[test]
    fn released_sync_keys_are_never_removed_or_rerouted() {
        for (key, owner, storage_key) in FROZEN {
            let spec = SYNC_SETTING_SPECS
                .iter()
                .find(|spec| spec.key == *key)
                .unwrap_or_else(|| panic!("released sync key `{key}` was removed"));
            assert_eq!(spec.owner, *owner, "owner of `{key}` changed");
            assert_eq!(
                spec.storage_key, *storage_key,
                "storage key of `{key}` changed"
            );
        }
    }
}
