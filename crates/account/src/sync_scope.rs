//! 「在此设备同步的范围」：渲染 `agent.sync.scope` 下发的范围树（组 → 项 → 成员）的纯逻辑——
//! 标签、状态徽标、三态开关、搜索过滤与待处理项的可用操作。
//!
//! 范围树由 agent 按协议目录推导；这里不持有目录副本，目录新增键 / 新分组无需改这里
//! （未知分组回退「其他设置」，未知设置项回退由键名推导的可读文案）。

use std::time::Duration;

use fluxdown_protocol::sync_collections::{
    PLUGIN_SETTINGS_SCOPE, PLUGINS_SCOPE, RSS_SOURCES_SCOPE, WEBHOOK_ENDPOINTS_SCOPE,
    collection_scope_of,
};
use fluxdown_protocol::{
    ErrorReason, SyncGroup, SyncPendingDto, SyncPendingKind, SyncScopeGroupDto, SyncScopeItemDto,
    SyncScopeItemState, SyncStatusDto,
};

/// 协议分组 → 标题 i18n 键（顺序即协议顺序；新增分组必须在此登记，测试会拦截遗漏）。
const GROUP_LABELS: &[(SyncGroup, &str)] = &[
    (SyncGroup::Appearance, "syncScopeAppearance"),
    (SyncGroup::General, "syncScopeGeneral"),
    (SyncGroup::Ui, "syncScopeUi"),
    (SyncGroup::Download, "syncScopeDownload"),
    (SyncGroup::Notify, "syncScopeNotify"),
    (SyncGroup::Proxy, "syncScopeProxy"),
    (SyncGroup::Bt, "syncScopeBt"),
    (SyncGroup::BtGuard, "syncScopeBtGuard"),
    (SyncGroup::Ed2k, "syncScopeEd2k"),
    (SyncGroup::Categories, "syncScopeCategories"),
    (SyncGroup::Rss, "syncScopeRss"),
    (SyncGroup::Webhooks, "syncScopeWebhooks"),
    (SyncGroup::Plugins, "syncScopePlugins"),
];

/// 分组 wire id（`SyncGroup::id`）→ 标题 i18n 键；未知分组归入「其他设置」。
#[must_use]
pub(crate) fn group_label_key(id: &str) -> &'static str {
    GROUP_LABELS
        .iter()
        .find(|(group, _)| group.id() == id)
        .map_or("syncScopeOther", |(_, key)| key)
}

/// 集合范围键 → 标题 i18n 键；非 RSS / Webhook / 插件集合为 `None`。
#[must_use]
pub(crate) fn collection_label_key(key: &str) -> Option<&'static str> {
    match key {
        RSS_SOURCES_SCOPE => Some("syncScopeRss"),
        WEBHOOK_ENDPOINTS_SCOPE => Some("syncScopeWebhooks"),
        PLUGINS_SCOPE => Some("syncScopePluginsInstalled"),
        PLUGIN_SETTINGS_SCOPE => Some("syncScopePluginSettings"),
        _ => None,
    }
}

/// 设置同步键 → 设置页现有文案键。逐项显式登记（不靠命名约定推导）；
/// 集合范围键走 [`collection_label_key`]。测试保证目录里每个键都有文案且文案键存在于 en 基线。
const SETTING_LABELS: &[(&str, &str)] = &[
    ("appearance.theme_mode", "themeMode"),
    ("appearance.dark_theme", "themeDarkTheme"),
    ("appearance.light_theme", "themeLightTheme"),
    ("appearance.color_scheme", "themeColor"),
    ("appearance.custom_color", "colorCustom"),
    ("appearance.custom_themes", "themeMore"),
    ("appearance.file_icon_pack", "fileIconPack"),
    ("general.locale", "language"),
    ("general.update_channel", "updateChannel"),
    ("general.auto_check_update", "autoCheckUpdate"),
    ("general.clipboard_watch", "clipboardWatch"),
    ("general.floating_ball_enabled", "floatingBall"),
    (
        "general.floating_ball_active_only",
        "floatingBallActiveOnly",
    ),
    ("general.component_mirror_base", "mobileComponentMirrorBase"),
    ("ui.show_sidebar_status", "showSidebarStatus"),
    ("ui.show_sidebar_queues", "showSidebarQueues"),
    ("ui.show_sidebar_category", "showSidebarCategory"),
    ("ui.show_sidebar_rss", "showSidebarRss"),
    ("ui.show_activity_rss", "showActivityRss"),
    ("ui.show_activity_webhooks", "showActivityWebhooks"),
    ("ui.show_activity_offline", "showActivityOffline"),
    ("ui.show_activity_assistant", "showActivityAssistant"),
    ("ui.show_activity_theme", "showActivityTheme"),
    ("ui.show_activity_account", "showActivityAccount"),
    ("ui.show_titlebar_pause_all", "showTitlebarPauseAll"),
    ("ui.show_titlebar_resume_all", "showTitlebarResumeAll"),
    ("ui.show_titlebar_settings", "showTitlebarSettings"),
    ("ui.show_titlebar_theme", "showTitlebarTheme"),
    ("download.max_concurrent_tasks", "maxConcurrent"),
    ("download.default_segments", "defaultThreads"),
    ("download.auto_max_connections", "autoMaxConnections"),
    ("download.cdn_multi_enabled", "cdnMultiEnabled"),
    ("download.cdn_max_nodes", "cdnMaxNodes"),
    ("download.speed_limit_bytes", "speedLimit"),
    ("download.upload_limit_bytes", "uploadLimit"),
    ("download.max_auto_retries", "autoRetryCount"),
    ("download.auto_retry_delay_secs", "autoRetryDelay"),
    ("download.auto_resume_on_start", "autoResumeOnStart"),
    ("download.remember_last_save_dir", "rememberLastSaveDir"),
    ("download.use_server_time", "useServerTime"),
    ("download.global_user_agent", "userAgent"),
    ("download.user_agent_presets", "userAgentManagePresets"),
    ("download.notify_on_complete", "notifyOnComplete"),
    ("download.silent_download", "silentDownload"),
    ("download.keep_awake", "keepAwakeWhileDownloading"),
    ("download.file_exists_behavior", "fileExistsBehavior"),
    ("download.file_missing_action", "fileMissingAction"),
    ("download.dedup_same_url", "mobileDedupSameUrl"),
    ("download.hash_after_download", "hashAfterDownload"),
    ("download.hash_algorithm", "hashAlgorithm"),
    (
        "download.completed_record_retention_days",
        "completedRecordRetention",
    ),
    ("desktop.shortcuts.app", "shortcutTabApp"),
    ("desktop.shortcuts.global", "shortcutTabGlobal"),
    ("desktop.notify_on_fail", "notifyOnFailure"),
    ("desktop.sound.task_started", "soundTaskStarted"),
    ("desktop.sound.task_completed", "soundTaskCompleted"),
    ("desktop.sound.task_failed", "soundTaskFailed"),
    ("desktop.sound.queue_started", "soundQueueStarted"),
    ("desktop.sound.queue_finished", "soundQueueFinished"),
    ("custom_categories", "customCategories"),
    ("proxy.mode", "proxySettings"),
    ("proxy.type", "proxyType"),
    ("proxy.host", "proxyHost"),
    ("proxy.port", "proxyPort"),
    ("proxy.username", "proxyUsername"),
    ("proxy.no_list", "proxyNoList"),
    ("proxy.protocol_http", "proxyProtocolHttp"),
    ("proxy.protocol_ftp", "proxyProtocolFtp"),
    ("proxy.protocol_hls", "proxyProtocolHls"),
    ("proxy.protocol_dash", "proxyProtocolDash"),
    ("proxy.protocol_bt", "proxyProtocolBt"),
    ("proxy.protocol_ed2k", "proxyProtocolEd2k"),
    ("proxy.rules", "proxyRulesTitle"),
    ("bt.enabled", "btEnabled"),
    ("bt.enable_dht", "btEnableDht"),
    ("bt.enable_upnp", "btEnableUpnp"),
    ("bt.enable_utp", "btEnableUtp"),
    ("bt.enable_lsd", "btEnableLsd"),
    ("bt.enable_webseed", "btEnableWebseed"),
    ("bt.custom_trackers", "btTrackerList"),
    ("bt.piece_order", "btPieceOrder"),
    ("bt.first_last_pieces_first", "btFirstLastPiecesFirst"),
    ("bt.selection_auto_default", "btSelectionAutoDefault"),
    ("bt.announce_all_tiers", "btAnnounceAllTiers"),
    ("bt.announce_all_trackers", "btAnnounceAllTrackers"),
    ("bt.tracker_sub_enabled", "btTrackerSub"),
    ("bt.tracker_sub_urls", "btTrackerSubUrls"),
    ("bt.seed_enabled", "btSeedEnabled"),
    ("bt.auto_reseed", "btAutoReseed"),
    ("bt.seed_ratio_limit", "btSeedRatioLimit"),
    ("bt.seed_post_ratio_limit", "btSeedPostRatioLimit"),
    ("bt.seed_time_limit_minutes", "btSeedTimeLimit"),
    ("bt.seed_time_limit_unit", "btSeedTimeLimitUnit"),
    (
        "bt.seed_inactive_time_limit_minutes",
        "btSeedInactiveTimeLimit",
    ),
    (
        "bt.seed_inactive_time_limit_unit",
        "btSeedInactiveTimeLimitUnit",
    ),
    ("bt.seed_limit_operator", "btSeedConditionsOperator"),
    ("bt.seed_then_action", "btSeedThenAction"),
    ("bt.seed_max_active", "btSeedMaxActive"),
    ("bt.mse_mode", "btMseMode"),
    ("bt.utp_congestion", "btUtpCongestion"),
    ("bt.upload_slots", "btUploadSlots"),
    ("bt.max_connections", "btMaxConnections"),
    (
        "bt.max_connections_per_torrent",
        "btMaxConnectionsPerTorrent",
    ),
    ("bt.proxy_enabled", "btProxyEnabled"),
    ("bt.proxy_peers", "btProxyPeers"),
    ("bt.proxy_source", "btProxySource"),
    ("bt.i2p_enabled", "btI2pEnabled"),
    ("bt.i2p_mixed", "btI2pMixed"),
    ("bt.guard.enabled", "btGuardEnabled"),
    ("bt.guard.rule_excessive", "btGuardRuleExcessive"),
    ("bt.guard.rule_rerequest", "btGuardRuleRerequest"),
    ("bt.guard.rule_rewind", "btGuardRuleRewind"),
    ("bt.guard.rule_lag", "btGuardRuleLag"),
    ("bt.guard.rule_fingerprint", "btGuardRuleFingerprint"),
    ("bt.guard.cloud_mode", "btGuardCloudMode"),
    ("bt.guard.excess_ratio_pct", "btGuardExcessRatio"),
    ("bt.guard.min_torrent_mib", "btGuardMinTorrent"),
    ("bt.guard.rewind_tolerance_pct", "btGuardRewindTolerance"),
    ("bt.guard.throttle_kib", "btGuardThrottleKib"),
    ("bt.guard.ban_base_hours", "btGuardBanBaseHours"),
    ("bt.guard.ban_max_days", "btGuardBanMaxDays"),
    (
        "bt.guard.downloading_max_action",
        "btGuardDownloadingMaxAction",
    ),
    ("bt.guard.skip_private", "btGuardSkipPrivate"),
    ("bt.guard.skip_lan", "btGuardSkipLan"),
    ("bt.guard.ipv6_prefix", "btGuardIpv6Prefix"),
    ("bt.guard.filter_urls", "btGuardFilterUrls"),
    ("bt.guard.client_rules", "btGuardClientRules"),
    ("bt.guard.cloud_enabled", "btGuardCloudEnabled"),
    ("ed2k.enable_kad", "ed2kEnableKad"),
    ("ed2k.enable_upnp", "ed2kEnableUpnp"),
    ("ed2k.server_list", "ed2kServerList"),
    ("ed2k.server_sub_enabled", "ed2kServerSub"),
    ("ed2k.server_sub_urls", "ed2kServerSubUrls"),
];

/// 同步键（设置键 / 集合范围键）→ 标题 i18n 键；目录外的键（成员键等）为 `None`。
#[must_use]
pub(crate) fn scope_label_key(key: &str) -> Option<&'static str> {
    collection_label_key(key).or_else(|| {
        SETTING_LABELS
            .iter()
            .find(|(setting, _)| *setting == key)
            .map(|(_, text)| *text)
    })
}

/// 没有现成文案的同步键：取末段，下划线换空格，首字母大写（`bt.enable_dht` → `Enable dht`）。
#[must_use]
pub(crate) fn humanize_key(key: &str) -> String {
    let label = fluxdown_ui_components::humanize_field(key.rsplit('.').next().unwrap_or(key));
    if label.is_empty() {
        key.to_owned()
    } else {
        label
    }
}

/// 同步键的显示名，范围树 / 待处理 / 变更记录 / 覆盖清单共用。agent 给设置项和批量删除的
/// `label` 就是同步键本身，所以先按键（再按 `label`）查文案；成员用 agent 给的显示名；
/// 都没有则由键名推导。
#[must_use]
pub(crate) fn key_label(
    translator: &fluxdown_ui_i18n::Translator,
    key: &str,
    label: &str,
) -> String {
    if let Some(text_key) = scope_label_key(key).or_else(|| scope_label_key(label)) {
        return translator.text(text_key).to_owned();
    }
    if label.is_empty() {
        humanize_key(key)
    } else {
        label.to_owned()
    }
}

/// 范围项的显示名：成员 = agent 给的显示名；集合 / 设置项 = 设置页文案（缺失则推导）。
#[must_use]
pub(crate) fn item_label(
    translator: &fluxdown_ui_i18n::Translator,
    item: &SyncScopeItemDto,
) -> String {
    use fluxdown_protocol::SyncScopeItemKind;
    if item.kind == SyncScopeItemKind::Member {
        return if item.label.is_empty() {
            item.key.clone()
        } else {
            item.label.clone()
        };
    }
    key_label(translator, &item.key, &item.label)
}

/// 待补填字段的文案键（订阅 / Webhook 表单上现有的字段名）；未登记的字段回退字段名推导。
/// `pending_key` 用来区分两类集合共用的 `url`。
#[must_use]
pub(crate) fn fill_field_label_key(pending_key: &str, field: &str) -> Option<&'static str> {
    match (field, collection_scope_of(pending_key)) {
        ("url", Some(WEBHOOK_ENDPOINTS_SCOPE)) => Some("webhookFieldUrl"),
        ("url", Some(RSS_SOURCES_SCOPE)) => Some("rssProviderUrlLabel"),
        ("cookies" | "cookie", _) => Some("rssCookiesLabel"),
        ("proxy_url", _) => Some("rssProxyLabel"),
        ("provider_config", _) => Some("rssProviderConfigLabel"),
        ("headers", _) => Some("webhookFieldHeaders"),
        ("sign_secret", _) => Some("webhookFieldSign"),
        _ => None,
    }
}

/// 待补填字段是否遮蔽显示：通用凭据词之外，Webhook 的 `headers`（常带 `Authorization`）与口令也按密文处理。
#[must_use]
pub(crate) fn fill_field_secret(name: &str) -> bool {
    let lower = name.to_lowercase();
    fluxdown_ui_components::is_secret_field(name)
        || ["pass", "header"].iter().any(|word| lower.contains(word))
}

/// 三态开关的取值。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Toggle {
    Off,
    On,
    Mixed,
}

/// 此项可由用户切换：本设备不支持 / 无法同步的项只展示原因。
#[must_use]
pub(crate) fn toggleable(item: &SyncScopeItemDto) -> bool {
    !matches!(
        item.state,
        SyncScopeItemState::Unsupported | SyncScopeItemState::Unsyncable
    )
}

/// 集合的策略里提供「同时同步凭据」开关：只有带凭据字段的集合（RSS 订阅源 / Webhook / 插件设置）；
/// 已装插件清单不含凭据，不显示。
#[must_use]
pub(crate) fn offers_credentials_sync(collection: &str) -> bool {
    matches!(
        collection,
        RSS_SOURCES_SCOPE | WEBHOOK_ENDPOINTS_SCOPE | PLUGIN_SETTINGS_SCOPE
    )
}

/// 一组顶层项上可切换节点的汇总开关；没有可切换节点时为 `None`。
///
/// 只看给定的顶层项（设置键 / 集合范围键），不展开成员：agent 里成员自己的选择优先于集合，
/// 集合开关不该替成员写下显式选择（与 Web 一致）。
#[must_use]
pub(crate) fn toggle_state(items: &[SyncScopeItemDto]) -> Option<Toggle> {
    let (mut on, mut off) = (0usize, 0usize);
    for item in items.iter().filter(|item| toggleable(item)) {
        if item.synced {
            on += 1;
        } else {
            off += 1;
        }
    }
    match (on, off) {
        (0, 0) => None,
        (_, 0) => Some(Toggle::On),
        (0, _) => Some(Toggle::Off),
        _ => Some(Toggle::Mixed),
    }
}

/// 把一组顶层项切到 `synced` 需要提交的同步键：只含可切换且当前状态不同的项，不含成员。
#[must_use]
pub(crate) fn keys_to_set(items: &[SyncScopeItemDto], synced: bool) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    for item in items
        .iter()
        .filter(|item| toggleable(item) && item.synced != synced)
    {
        if !keys.contains(&item.key) {
            keys.push(item.key.clone());
        }
    }
    keys
}

/// 点击三态开关的目标：部分同步时先全部打开。
#[must_use]
pub(crate) fn toggle_target(state: Toggle) -> bool {
    state != Toggle::On
}

/// 分组三态 → 导航 / 详情头上的状态徽标（与 Web `GROUP_STATE_BADGES` 一致）。
#[must_use]
pub(crate) fn toggle_badge(state: Toggle) -> Badge {
    match state {
        Toggle::On => Badge {
            key: "syncScopeStateOn",
            tone: BadgeTone::Info,
        },
        Toggle::Mixed => Badge {
            key: "syncScopeMixed",
            tone: BadgeTone::Warning,
        },
        Toggle::Off => Badge {
            key: "syncStateLocal",
            tone: BadgeTone::Neutral,
        },
    }
}

/// 范围树按组汇总的组数：全部同步 / 部分同步 / 仅本机；没有可切换项的组不计。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ScopeSummary {
    pub on: usize,
    pub mixed: usize,
    pub off: usize,
}

#[must_use]
pub(crate) fn scope_summary(groups: &[SyncScopeGroupDto]) -> ScopeSummary {
    let mut summary = ScopeSummary::default();
    for group in groups {
        match toggle_state(&group.items) {
            Some(Toggle::On) => summary.on += 1,
            Some(Toggle::Mixed) => summary.mixed += 1,
            Some(Toggle::Off) => summary.off += 1,
            None => {}
        }
    }
    summary
}

/// 按显示名过滤范围树：项名命中则整棵保留，否则只保留命中的后代。空查询原样返回。
#[must_use]
pub(crate) fn filter_items(
    items: &[SyncScopeItemDto],
    query: &str,
    label: &dyn Fn(&SyncScopeItemDto) -> String,
) -> Vec<SyncScopeItemDto> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return items.to_vec();
    }
    filter_lowercase(items, &query, label)
}

fn filter_lowercase(
    items: &[SyncScopeItemDto],
    query: &str,
    label: &dyn Fn(&SyncScopeItemDto) -> String,
) -> Vec<SyncScopeItemDto> {
    items
        .iter()
        .filter_map(|item| {
            if label(item).to_lowercase().contains(query) {
                return Some(item.clone());
            }
            let children = filter_lowercase(&item.children, query, label);
            if children.is_empty() {
                return None;
            }
            let mut kept = item.clone();
            kept.children = children;
            Some(kept)
        })
        .collect()
}

/// 状态徽标的语气。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BadgeTone {
    Neutral,
    Info,
    Warning,
    Danger,
}

/// 状态徽标：文案键 + 语气。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Badge {
    pub key: &'static str,
    pub tone: BadgeTone,
}

/// 范围项状态 → 徽标；已同步不显示徽标。`reason` 取 agent 下发的稳定原因码。
#[must_use]
pub(crate) fn state_badge(state: SyncScopeItemState, reason: Option<&str>) -> Option<Badge> {
    let badge = |key, tone| Some(Badge { key, tone });
    match state {
        SyncScopeItemState::Synced => None,
        SyncScopeItemState::Dirty => badge("syncStateDirty", BadgeTone::Info),
        SyncScopeItemState::Local => badge("syncStateLocal", BadgeTone::Neutral),
        SyncScopeItemState::Pending => match reason {
            Some("credentials") => badge("syncPendingCredentials", BadgeTone::Warning),
            Some("consent") => badge("syncPendingConsent", BadgeTone::Warning),
            Some("needsPlugin") => badge("syncPendingNeedsPlugin", BadgeTone::Warning),
            _ => badge("syncPendingTitle", BadgeTone::Warning),
        },
        SyncScopeItemState::Unsupported => match reason {
            Some("needsAppUpdate") => badge("syncReasonNeedsAppUpdate", BadgeTone::Neutral),
            _ => badge("syncStateUnsupported", BadgeTone::Neutral),
        },
        SyncScopeItemState::Unsyncable => match reason {
            Some("localPackage") => badge("syncReasonLocalPackage", BadgeTone::Neutral),
            Some("devMode") => badge("syncReasonDevMode", BadgeTone::Neutral),
            _ => badge("syncStateUnsyncable", BadgeTone::Neutral),
        },
        SyncScopeItemState::TooLarge => badge("syncStateTooLarge", BadgeTone::Danger),
    }
}

/// 在范围树（含后代）里按同步键找一项。
#[must_use]
pub(crate) fn find_item<'a>(
    items: &'a [SyncScopeItemDto],
    key: &str,
) -> Option<&'a SyncScopeItemDto> {
    items.iter().find_map(|item| {
        if item.key == key {
            Some(item)
        } else {
            find_item(&item.children, key)
        }
    })
}

/// 待处理项类型 → 标题 i18n 键。
#[must_use]
pub(crate) fn pending_kind_key(kind: SyncPendingKind) -> &'static str {
    match kind {
        SyncPendingKind::Credentials => "syncPendingCredentials",
        SyncPendingKind::Consent => "syncPendingConsent",
        SyncPendingKind::NeedsPlugin => "syncPendingNeedsPlugin",
        SyncPendingKind::Incoming => "syncPendingIncoming",
        SyncPendingKind::BulkDelete => "syncPendingBulkDelete",
    }
}

/// 待处理项上的操作。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PendingAction {
    /// 打开补填表单（凭据字段）。
    Fill,
    /// 接受：把对端新增的成员加入本设备。
    Accept,
    /// 忽略：成员改为本机专属。
    Dismiss,
    /// 批量删除：跟随删除。
    BulkFollow,
    /// 批量删除：保留在本机。
    BulkKeep,
    /// 批量删除：撤销删除并重新推送。
    BulkRestore,
}

impl PendingAction {
    #[must_use]
    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::Fill => "syncPendingFill",
            Self::Accept => "syncPendingAccept",
            Self::Dismiss => "syncPendingDismiss",
            Self::BulkFollow => "syncBulkDeleteFollow",
            Self::BulkKeep => "syncBulkDeleteKeep",
            Self::BulkRestore => "syncBulkDeleteRestore",
        }
    }

    /// `agent.sync.acceptPending` 的 `action`（批量删除闸门的三选一）；其余操作为 `None`。
    #[must_use]
    pub(crate) fn bulk_action(self) -> Option<&'static str> {
        match self {
            Self::BulkFollow => Some("follow"),
            Self::BulkKeep => Some("keep"),
            Self::BulkRestore => Some("restore"),
            Self::Fill | Self::Accept | Self::Dismiss => None,
        }
    }
}

/// 每类待处理项可用的操作（按钮顺序）。
#[must_use]
pub(crate) fn pending_actions(kind: SyncPendingKind) -> &'static [PendingAction] {
    match kind {
        SyncPendingKind::Credentials => &[PendingAction::Fill, PendingAction::Dismiss],
        SyncPendingKind::Incoming => &[PendingAction::Accept, PendingAction::Dismiss],
        // 授权在扩展页完成、缺的插件要先安装：接受没有可做的事，只能忽略。
        SyncPendingKind::Consent | SyncPendingKind::NeedsPlugin => &[PendingAction::Dismiss],
        SyncPendingKind::BulkDelete => &[
            PendingAction::BulkFollow,
            PendingAction::BulkKeep,
            PendingAction::BulkRestore,
        ],
    }
}

/// 补填对话框里「地址不含凭据」那次提交的 `agent.sync.acceptPending` `action`。
pub(crate) const URL_NO_CREDENTIALS_ACTION: &str = "urlHasNoCredentials";

/// 该动作的按钮文案键。
pub(crate) const URL_NO_CREDENTIALS_LABEL_KEY: &str = "syncPendingUrlNoCredentials";

/// 订阅凭据待补填项缺的就是 `url`：补填表单里再填一个地址，agent 才能创建订阅。
pub(crate) const URL_FIELD: &str = "url";

/// 订阅（`rss.sources`）的凭据待补填项可声明「地址不含凭据」：agent 按共享字段创建订阅，
/// 并在之后同步这条地址。提交时必须带上补填的 `url`。
#[must_use]
pub(crate) fn offers_url_no_credentials(pending: &SyncPendingDto) -> bool {
    pending.kind == SyncPendingKind::Credentials
        && collection_scope_of(&pending.key) == Some(RSS_SOURCES_SCOPE)
        && pending.missing_fields.iter().any(|name| name == URL_FIELD)
}

/// 覆盖 / 恢复清单里一项动作的徽标语气。
#[must_use]
pub(crate) fn bulk_action_tone(action: &str) -> BadgeTone {
    match action {
        "upload" => BadgeTone::Info,
        "delete" => BadgeTone::Danger,
        _ => BadgeTone::Neutral,
    }
}

/// 覆盖 / 恢复清单里一项动作（`upload` / `apply` / `delete`）→ 文案键。
#[must_use]
pub(crate) fn bulk_action_key(action: &str) -> &'static str {
    match action {
        "upload" => "syncBulkActionUpload",
        "delete" => "syncBulkActionDelete",
        _ => "syncBulkActionApply",
    }
}

/// 变更记录的变更类型（`changed` / `added` / `removed`）→ 文案键。
#[must_use]
pub(crate) fn history_change_key(change: &str) -> &'static str {
    match change {
        "added" => "syncHistoryAdded",
        "removed" => "syncHistoryRemoved",
        _ => "syncHistoryChanged",
    }
}

/// 配置同步卡片展示的整体阶段。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SyncPhase {
    /// 未登录或未启用。
    Disabled,
    /// 因设备超限 / 设备未受信任暂停自动重试，需处理后重新启用。
    Halted(Option<ErrorReason>),
    /// 最近一次同步失败（会自动重试）。
    Failed(Option<ErrorReason>),
    /// 同步通道尚未连通。
    Connecting,
    /// 有待推送的本地改动。
    Syncing,
    /// 已同步；带最近一次成功时间（Unix 毫秒）。
    Synced(Option<i64>),
}

#[must_use]
pub(crate) fn sync_phase(logged_in: bool, sync: &SyncStatusDto) -> SyncPhase {
    if !logged_in || !sync.enabled {
        return SyncPhase::Disabled;
    }
    if sync.halted {
        return SyncPhase::Halted(sync.last_error_reason);
    }
    let has_error = sync.last_error_reason.is_some()
        || sync
            .last_error
            .as_deref()
            .is_some_and(|error| !error.is_empty());
    if has_error {
        return SyncPhase::Failed(sync.last_error_reason);
    }
    if !sync.connected {
        return SyncPhase::Connecting;
    }
    if !sync.dirty_keys.is_empty() {
        return SyncPhase::Syncing;
    }
    SyncPhase::Synced(sync.last_synced_at_unix_ms)
}

/// 「立即同步」可用：已启用、未暂停（暂停需先重新启用）。
#[must_use]
pub(crate) fn can_sync_now(logged_in: bool, sync: &SyncStatusDto) -> bool {
    logged_in && sync.enabled && !sync.halted
}

/// 相对时间：`(文案键, 数量)`；不足 1 分钟为「刚刚」（数量 0）。
#[must_use]
pub(crate) fn relative_time(now_unix_ms: i64, then_unix_ms: i64) -> (&'static str, i64) {
    let minutes = now_unix_ms.saturating_sub(then_unix_ms).max(0) / 60_000;
    match minutes {
        0 => ("cloudSyncTimeJustNow", 0),
        1..=59 => ("cloudSyncTimeMinutesAgo", minutes),
        60..=1439 => ("cloudSyncTimeHoursAgo", minutes / 60),
        _ => ("cloudSyncTimeDaysAgo", minutes / 1440),
    }
}

/// [`relative_time`] 的显示距下一次变化（跨入下一个分钟 / 小时 / 天档）的时长。
///
/// 相对时间不在任何被追踪的状态里：retained 渲染下必须按它定时 notify，否则一直停在旧值。
#[must_use]
pub(crate) fn relative_time_changes_in(now_unix_ms: i64, then_unix_ms: i64) -> Duration {
    let age = now_unix_ms.saturating_sub(then_unix_ms).max(0);
    let unit: i64 = match age / 60_000 {
        0..=59 => 60_000,
        60..=1439 => 3_600_000,
        _ => 86_400_000,
    };
    Duration::from_millis(u64::try_from(unit - age % unit).unwrap_or(60_000))
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use fluxdown_protocol::SyncScopeItemKind;

    use super::*;
    use fluxdown_protocol::sync_collections::member_key;

    fn node(
        key: &str,
        kind: SyncScopeItemKind,
        synced: bool,
        state: SyncScopeItemState,
    ) -> SyncScopeItemDto {
        SyncScopeItemDto {
            key: key.to_owned(),
            kind,
            label: key.to_owned(),
            synced,
            state,
            ..SyncScopeItemDto::default()
        }
    }

    fn setting(key: &str, synced: bool) -> SyncScopeItemDto {
        let state = if synced {
            SyncScopeItemState::Synced
        } else {
            SyncScopeItemState::Local
        };
        node(key, SyncScopeItemKind::Setting, synced, state)
    }

    fn member(key: &str, synced: bool, state: SyncScopeItemState) -> SyncScopeItemDto {
        node(key, SyncScopeItemKind::Member, synced, state)
    }

    fn collection(key: &str, synced: bool, children: Vec<SyncScopeItemDto>) -> SyncScopeItemDto {
        let mut item = node(
            key,
            SyncScopeItemKind::Collection,
            synced,
            SyncScopeItemState::Synced,
        );
        item.children = children;
        item
    }

    #[test]
    fn every_protocol_group_has_a_label() {
        // 穷举匹配：新增协议分组时这里编译失败，提醒同步登记 `GROUP_LABELS`。
        fn position(group: SyncGroup) -> usize {
            match group {
                SyncGroup::Appearance => 0,
                SyncGroup::General => 1,
                SyncGroup::Ui => 2,
                SyncGroup::Download => 3,
                SyncGroup::Notify => 4,
                SyncGroup::Proxy => 5,
                SyncGroup::Bt => 6,
                SyncGroup::BtGuard => 7,
                SyncGroup::Ed2k => 8,
                SyncGroup::Categories => 9,
                SyncGroup::Rss => 10,
                SyncGroup::Webhooks => 11,
                SyncGroup::Plugins => 12,
            }
        }
        assert_eq!(GROUP_LABELS.len(), position(SyncGroup::Plugins) + 1);
        for (index, (group, key)) in GROUP_LABELS.iter().enumerate() {
            assert_eq!(position(*group), index);
            assert_eq!(group_label_key(group.id()), *key);
        }
        assert_eq!(group_label_key("future-group"), "syncScopeOther");
    }

    fn baseline() -> serde_json::Map<String, serde_json::Value> {
        serde_json::from_str(include_str!("../../../assets/i18n/en.json")).expect("en.json")
    }

    fn has_text(baseline: &serde_json::Map<String, serde_json::Value>, key: &str) -> bool {
        baseline
            .get(key)
            .is_some_and(|value| value.as_str().is_some_and(|text| !text.is_empty()))
    }

    #[test]
    fn every_label_key_exists_in_the_baseline() {
        let baseline = baseline();
        let mut keys: Vec<&str> = GROUP_LABELS.iter().map(|(_, key)| *key).collect();
        keys.extend([
            "syncScopeOther",
            "syncScopePluginsInstalled",
            "syncScopePluginSettings",
            "syncPendingFrom",
            "syncHistory",
            "syncHistoryRevert",
            "syncHistoryEmpty",
            "syncBulkConfirmTitle",
            "syncBulkConfirm",
            "syncBulkEmpty",
            "syncOverwriteCloud",
            "syncRestoreFromCloud",
            "syncPreferTitle",
            "syncPreferDesc",
            "syncPreferLocal",
            "syncPreferCloud",
            "syncPolicyIncomingAsk",
            "syncPolicyDeletesKeep",
            "syncPolicyRssAutoDownload",
            "syncPolicyCredentials",
            "syncPolicyCredentialsDesc",
            "syncCredentialsConfirmTitle",
            "syncCredentialsConfirmBody",
            "syncCredentialsConfirmAction",
            "cancel",
            "syncPluginSyncInstall",
            "syncPluginSyncSettings",
            "syncAutoInstallNotice",
            "syncScopeSearch",
            "syncMoreActions",
        ]);
        for state in [
            SyncScopeItemState::Dirty,
            SyncScopeItemState::Local,
            SyncScopeItemState::Pending,
            SyncScopeItemState::Unsupported,
            SyncScopeItemState::Unsyncable,
            SyncScopeItemState::TooLarge,
        ] {
            for reason in [
                None,
                Some("credentials"),
                Some("consent"),
                Some("needsPlugin"),
                Some("localPackage"),
                Some("devMode"),
                Some("needsAppUpdate"),
                Some("featureMissing"),
            ] {
                if let Some(badge) = state_badge(state, reason) {
                    keys.push(badge.key);
                }
            }
        }
        for kind in [
            SyncPendingKind::Credentials,
            SyncPendingKind::Consent,
            SyncPendingKind::NeedsPlugin,
            SyncPendingKind::Incoming,
            SyncPendingKind::BulkDelete,
        ] {
            keys.push(pending_kind_key(kind));
            keys.extend(
                pending_actions(kind)
                    .iter()
                    .map(|action| action.label_key()),
            );
        }
        keys.push(URL_NO_CREDENTIALS_LABEL_KEY);
        for action in ["upload", "apply", "delete"] {
            keys.push(bulk_action_key(action));
        }
        for change in ["changed", "added", "removed"] {
            keys.push(history_change_key(change));
        }
        for scope in [
            RSS_SOURCES_SCOPE,
            WEBHOOK_ENDPOINTS_SCOPE,
            PLUGINS_SCOPE,
            PLUGIN_SETTINGS_SCOPE,
        ] {
            keys.push(collection_label_key(scope).expect("collection label"));
        }
        for key in keys {
            assert!(
                baseline
                    .get(key)
                    .is_some_and(|value| value.as_str().is_some_and(|text| !text.is_empty())),
                "missing i18n key {key}"
            );
        }
    }

    #[test]
    fn every_catalog_key_resolves_to_an_existing_label() {
        let baseline = baseline();
        for spec in fluxdown_protocol::SYNC_SETTING_SPECS {
            let label = scope_label_key(spec.key);
            assert!(label.is_some(), "no label for sync key {}", spec.key);
            let label = label.expect("checked above");
            assert!(
                has_text(&baseline, label),
                "{}: missing i18n key {label}",
                spec.key
            );
        }
        // 自定义主题集合既是目录键也是范围里的集合项：同样要有文案。
        assert!(scope_label_key(fluxdown_protocol::CUSTOM_THEMES_KEY).is_some());
        assert_eq!(scope_label_key("rss.sources.0123456789abcdef"), None);
        assert_eq!(scope_label_key("future.key"), None);
    }

    #[test]
    fn setting_label_table_has_no_stale_or_duplicate_entries() {
        let baseline = baseline();
        let mut seen = std::collections::HashSet::new();
        for (key, label) in SETTING_LABELS {
            assert!(
                fluxdown_protocol::setting_spec(key).is_some(),
                "{key} is not in the sync catalog"
            );
            assert!(
                collection_label_key(key).is_none(),
                "{key} is a collection, labelled by collection_label_key"
            );
            assert!(seen.insert(*key), "duplicate entry {key}");
            assert!(
                has_text(&baseline, label),
                "{key}: missing i18n key {label}"
            );
        }
    }

    #[test]
    fn fill_field_labels_exist_and_secrets_are_masked() {
        let baseline = baseline();
        let rss = member_key(RSS_SOURCES_SCOPE, "https://feed.example/rss");
        let hook = member_key(WEBHOOK_ENDPOINTS_SCOPE, "hook");
        for (pending_key, field, expected) in [
            (&rss, "url", "rssProviderUrlLabel"),
            (&hook, "url", "webhookFieldUrl"),
            (&rss, "cookies", "rssCookiesLabel"),
            (&rss, "proxy_url", "rssProxyLabel"),
            (&rss, "provider_config", "rssProviderConfigLabel"),
            (&hook, "headers", "webhookFieldHeaders"),
            (&hook, "sign_secret", "webhookFieldSign"),
        ] {
            let label = fill_field_label_key(pending_key, field);
            assert_eq!(label, Some(expected), "{field}");
            assert!(has_text(&baseline, expected), "missing i18n key {expected}");
        }
        assert_eq!(fill_field_label_key(&rss, "unknown_field"), None);
        for secret in ["cookies", "headers", "sign_secret", "password", "token"] {
            assert!(fill_field_secret(secret), "{secret}");
        }
        for plain in ["url", "proxy_url", "provider_config", "name"] {
            assert!(!fill_field_secret(plain), "{plain}");
        }
    }

    #[test]
    fn display_names_prefer_catalog_text_then_agent_label_then_the_key() {
        let translator = fluxdown_ui_i18n::I18nCatalog::load_embedded()
            .expect("embedded catalog")
            .translator("en");
        // 设置项：agent 的 `label` 就是同步键。
        assert_eq!(
            key_label(&translator, "bt.enable_dht", "bt.enable_dht"),
            translator.text("btEnableDht")
        );
        // 批量删除：`label` 是集合范围键。
        assert_eq!(
            key_label(&translator, "pending.id", RSS_SOURCES_SCOPE),
            translator.text("syncScopeRss")
        );
        let member = member_key(RSS_SOURCES_SCOPE, "https://feed.example/rss");
        assert_eq!(key_label(&translator, &member, "My feed"), "My feed");
        assert_eq!(key_label(&translator, "future.some_key", ""), "Some key");
        assert_eq!(humanize_key("bt.enable_dht"), "Enable dht");
        assert_eq!(humanize_key("proxy_rules"), "Proxy rules");
        assert_eq!(humanize_key(""), "");
    }

    #[test]
    fn group_switch_is_tri_state_over_every_toggleable_node() {
        let all_on = vec![setting("a", true), setting("b", true)];
        assert_eq!(toggle_state(&all_on), Some(Toggle::On));
        let all_off = vec![setting("a", false), setting("b", false)];
        assert_eq!(toggle_state(&all_off), Some(Toggle::Off));
        let mixed = vec![setting("a", true), setting("b", false)];
        assert_eq!(toggle_state(&mixed), Some(Toggle::Mixed));
        assert_eq!(toggle_state(&[]), None);
        // 集合开着、成员有一个被单独关掉：集合开关只管集合自己，成员不参与汇总。
        let tree = vec![collection(
            "rss.sources",
            true,
            vec![
                member("rss.sources.a", true, SyncScopeItemState::Synced),
                member("rss.sources.b", false, SyncScopeItemState::Local),
            ],
        )];
        assert_eq!(toggle_state(&tree), Some(Toggle::On));
        assert!(keys_to_set(&tree, true).is_empty());
        assert_eq!(keys_to_set(&tree, false), vec!["rss.sources".to_owned()]);
        assert!(toggle_target(Toggle::Mixed));
        assert!(toggle_target(Toggle::Off));
        assert!(!toggle_target(Toggle::On));
    }

    #[test]
    fn credentials_sync_toggle_only_for_credential_collections() {
        assert!(offers_credentials_sync(RSS_SOURCES_SCOPE));
        assert!(offers_credentials_sync(WEBHOOK_ENDPOINTS_SCOPE));
        assert!(offers_credentials_sync(PLUGIN_SETTINGS_SCOPE));
        assert!(!offers_credentials_sync(PLUGINS_SCOPE));
        assert!(!offers_credentials_sync("future.collection"));
    }

    #[test]
    fn unsupported_and_unsyncable_nodes_never_count_or_toggle() {
        let tree = vec![collection(
            "plugins.installed",
            true,
            vec![
                member("plugins.installed.a", true, SyncScopeItemState::Synced),
                member("plugins.installed.b", false, SyncScopeItemState::Unsyncable),
                member(
                    "plugins.installed.c",
                    false,
                    SyncScopeItemState::Unsupported,
                ),
            ],
        )];
        assert_eq!(toggle_state(&tree), Some(Toggle::On));
        assert!(keys_to_set(&tree, true).is_empty());
        assert_eq!(
            keys_to_set(&tree, false),
            vec!["plugins.installed".to_owned()]
        );
        let blocked = vec![
            member("m", false, SyncScopeItemState::Unsyncable),
            node(
                "n",
                SyncScopeItemKind::Setting,
                true,
                SyncScopeItemState::Unsupported,
            ),
        ];
        assert_eq!(toggle_state(&blocked), None);
        assert!(keys_to_set(&blocked, true).is_empty());
        assert!(keys_to_set(&blocked, false).is_empty());
    }

    #[test]
    fn switching_a_group_submits_only_keys_that_change() {
        let items = vec![
            setting("a", true),
            setting("b", false),
            collection(
                "webhooks.endpoints",
                false,
                vec![member(
                    "webhooks.endpoints.x",
                    false,
                    SyncScopeItemState::Local,
                )],
            ),
        ];
        assert_eq!(
            keys_to_set(&items, true),
            vec!["b".to_owned(), "webhooks.endpoints".to_owned()]
        );
        assert_eq!(keys_to_set(&items, false), vec!["a".to_owned()]);
    }

    #[test]
    fn search_keeps_matching_items_and_the_matching_branches_of_collections() {
        let items = vec![
            setting("bt.enable_dht", true),
            collection(
                "rss.sources",
                true,
                vec![
                    member("rss.sources.nyaa", true, SyncScopeItemState::Synced),
                    member("rss.sources.mikan", true, SyncScopeItemState::Synced),
                ],
            ),
        ];
        let label = |item: &SyncScopeItemDto| item.label.clone();
        assert_eq!(filter_items(&items, "  ", &label).len(), 2);
        let found = filter_items(&items, "NYAA", &label);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].key, "rss.sources");
        assert_eq!(found[0].children.len(), 1);
        assert_eq!(found[0].children[0].key, "rss.sources.nyaa");
        // 集合名命中：整棵保留。
        assert_eq!(
            filter_items(&items, "rss.sources", &label)[0]
                .children
                .len(),
            2
        );
        assert!(filter_items(&items, "zzz", &label).is_empty());
    }

    #[test]
    fn badges_follow_state_and_reason() {
        assert_eq!(state_badge(SyncScopeItemState::Synced, None), None);
        assert_eq!(
            state_badge(SyncScopeItemState::Dirty, None).map(|badge| badge.key),
            Some("syncStateDirty")
        );
        assert_eq!(
            state_badge(SyncScopeItemState::Pending, Some("credentials")).map(|b| b.key),
            Some("syncPendingCredentials")
        );
        assert_eq!(
            state_badge(SyncScopeItemState::Unsyncable, Some("localPackage")).map(|b| b.key),
            Some("syncReasonLocalPackage")
        );
        assert_eq!(
            state_badge(SyncScopeItemState::Unsyncable, Some("devMode")).map(|b| b.key),
            Some("syncReasonDevMode")
        );
        assert_eq!(
            state_badge(SyncScopeItemState::Unsupported, Some("needsAppUpdate")).map(|b| b.key),
            Some("syncReasonNeedsAppUpdate")
        );
        assert_eq!(
            state_badge(SyncScopeItemState::Unsupported, Some("featureMissing")).map(|b| b.key),
            Some("syncStateUnsupported")
        );
        assert_eq!(
            state_badge(SyncScopeItemState::TooLarge, None).map(|badge| badge.tone),
            Some(BadgeTone::Danger)
        );
    }

    #[test]
    fn pending_items_offer_the_documented_actions() {
        assert_eq!(
            pending_actions(SyncPendingKind::Credentials),
            &[PendingAction::Fill, PendingAction::Dismiss]
        );
        assert_eq!(
            pending_actions(SyncPendingKind::Incoming),
            &[PendingAction::Accept, PendingAction::Dismiss]
        );
        // 授权在扩展页、缺插件要先安装：接受无事可做，只能忽略。
        for kind in [SyncPendingKind::Consent, SyncPendingKind::NeedsPlugin] {
            assert_eq!(pending_actions(kind), &[PendingAction::Dismiss]);
        }
        let bulk = pending_actions(SyncPendingKind::BulkDelete);
        assert_eq!(
            bulk.iter()
                .map(|action| action.bulk_action())
                .collect::<Vec<_>>(),
            vec![Some("follow"), Some("keep"), Some("restore")]
        );
        assert!(
            [
                SyncPendingKind::Credentials,
                SyncPendingKind::Consent,
                SyncPendingKind::NeedsPlugin,
                SyncPendingKind::Incoming
            ]
            .into_iter()
            .flat_map(pending_actions)
            .all(|action| action.bulk_action().is_none())
        );
    }

    #[test]
    fn url_has_no_credentials_is_offered_only_for_rss_credentials_missing_a_url() {
        let pending = |kind, key: String, fields: &[&str]| SyncPendingDto {
            id: "p".to_owned(),
            kind,
            key,
            label: String::new(),
            missing_fields: fields.iter().map(|name| (*name).to_owned()).collect(),
            fields: serde_json::Value::Null,
            members: Vec::new(),
            source_device: None,
        };
        let rss = member_key(RSS_SOURCES_SCOPE, "https://feed.example/rss");
        assert!(offers_url_no_credentials(&pending(
            SyncPendingKind::Credentials,
            rss.clone(),
            &["url", "cookie"]
        )));
        assert!(!offers_url_no_credentials(&pending(
            SyncPendingKind::Credentials,
            rss.clone(),
            &["cookie"]
        )));
        assert!(!offers_url_no_credentials(&pending(
            SyncPendingKind::Incoming,
            rss,
            &["url"]
        )));
        assert!(!offers_url_no_credentials(&pending(
            SyncPendingKind::Credentials,
            member_key(WEBHOOK_ENDPOINTS_SCOPE, "hook"),
            &["url"]
        )));
        assert_eq!(URL_NO_CREDENTIALS_ACTION, "urlHasNoCredentials");
    }

    #[test]
    fn find_item_reaches_nested_members() {
        let tree = vec![
            setting("a", true),
            collection(
                "plugins.installed",
                true,
                vec![member(
                    "plugins.installed.x",
                    true,
                    SyncScopeItemState::Synced,
                )],
            ),
        ];
        assert_eq!(
            find_item(&tree, "plugins.installed.x").map(|item| item.kind),
            Some(SyncScopeItemKind::Member)
        );
        assert_eq!(
            find_item(&tree, "plugins.installed").map(|item| item.children.len()),
            Some(1)
        );
        assert!(find_item(&tree, "missing").is_none());
    }

    #[test]
    fn bulk_actions_have_distinct_tones() {
        assert_eq!(bulk_action_tone("upload"), BadgeTone::Info);
        assert_eq!(bulk_action_tone("delete"), BadgeTone::Danger);
        assert_eq!(bulk_action_tone("apply"), BadgeTone::Neutral);
    }

    fn status(enabled: bool) -> SyncStatusDto {
        SyncStatusDto {
            enabled,
            connected: true,
            ..SyncStatusDto::default()
        }
    }

    #[test]
    fn phase_follows_priority_disabled_halted_failed_connecting_syncing_synced() {
        assert_eq!(sync_phase(false, &status(true)), SyncPhase::Disabled);
        assert_eq!(sync_phase(true, &status(false)), SyncPhase::Disabled);

        let mut halted = status(true);
        halted.halted = true;
        halted.last_error_reason = Some(ErrorReason::OnlineDeviceLimit);
        assert_eq!(
            sync_phase(true, &halted),
            SyncPhase::Halted(Some(ErrorReason::OnlineDeviceLimit))
        );

        let mut failed = status(true);
        failed.last_error = Some("boom".to_owned());
        assert_eq!(sync_phase(true, &failed), SyncPhase::Failed(None));
        failed.last_error_reason = Some(ErrorReason::CloudUnreachable);
        assert_eq!(
            sync_phase(true, &failed),
            SyncPhase::Failed(Some(ErrorReason::CloudUnreachable))
        );

        let mut connecting = status(true);
        connecting.connected = false;
        assert_eq!(sync_phase(true, &connecting), SyncPhase::Connecting);

        let mut syncing = status(true);
        syncing.dirty_keys = vec!["ui.show_sidebar_rss".to_owned()];
        assert_eq!(sync_phase(true, &syncing), SyncPhase::Syncing);

        let mut synced = status(true);
        synced.last_synced_at_unix_ms = Some(42);
        assert_eq!(sync_phase(true, &synced), SyncPhase::Synced(Some(42)));
    }

    #[test]
    fn empty_error_text_is_not_a_failure() {
        let mut synced = status(true);
        synced.last_error = Some(String::new());
        assert_eq!(sync_phase(true, &synced), SyncPhase::Synced(None));
    }

    #[test]
    fn sync_now_needs_login_enabled_and_not_halted() {
        assert!(can_sync_now(true, &status(true)));
        assert!(!can_sync_now(false, &status(true)));
        assert!(!can_sync_now(true, &status(false)));
        let mut halted = status(true);
        halted.halted = true;
        assert!(!can_sync_now(true, &halted));
    }

    #[test]
    fn relative_time_buckets() {
        let now = 10_000_000_000;
        assert_eq!(
            relative_time(now, now - 30_000),
            ("cloudSyncTimeJustNow", 0)
        );
        assert_eq!(
            relative_time(now, now - 5 * 60_000),
            ("cloudSyncTimeMinutesAgo", 5)
        );
        assert_eq!(
            relative_time(now, now - 3 * 3_600_000),
            ("cloudSyncTimeHoursAgo", 3)
        );
        assert_eq!(
            relative_time(now, now - 2 * 86_400_000),
            ("cloudSyncTimeDaysAgo", 2)
        );
        // 时钟回拨（未来时间）按刚刚处理。
        assert_eq!(relative_time(now, now + 5_000), ("cloudSyncTimeJustNow", 0));
    }

    #[test]
    fn relative_time_changes_exactly_when_the_label_changes() {
        let then = 10_000_000_000;
        for age in [
            0,
            59_999,
            60_000,
            90_000,
            59 * 60_000 + 1,
            3_600_000,
            5 * 3_600_000 + 7,
            1439 * 60_000 + 30_000,
            86_400_000,
            3 * 86_400_000 + 1,
        ] {
            let now = then + age;
            let delay =
                i64::try_from(relative_time_changes_in(now, then).as_millis()).expect("delay fits");
            assert!(delay > 0, "age {age}");
            assert_eq!(
                relative_time(now + delay - 1, then),
                relative_time(now, then),
                "age {age}: label must hold until the deadline"
            );
            assert_ne!(
                relative_time(now + delay, then),
                relative_time(now, then),
                "age {age}: label must change at the deadline"
            );
        }
    }
}
