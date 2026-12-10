import Foundation

// 云端配置同步（`agent.sync.*`）。镜像 `native/protocol/src/agent.rs::SyncStatusDto` / `SyncLocalOnlyParams`；
// 范围树（`agent.sync.scope`）、待处理、覆盖 / 恢复、变更记录与集合策略的 DTO 见 `SyncScope.swift`。
// `SyncRules.groups` 镜像 `native/protocol/src/settings.rs::sync_group`（目录代次 2；iOS 键表 `SettingsCatalog`，
// Rust 目录另有 `ui.show_activity_account` 与 `appearance.file_icon_pack` 尚未镜像）；主机不支持
// `agent.sync.scope`（旧主机）时分组开关回退到只含第 1 代键的 `SyncRules.legacyGroups`；新主机一律渲染 agent 下发的范围树。

/// `agent.sync` 分区 / `agent.sync.get|setLocalOnly` 结果。
public struct SyncStatusDto: Sendable, Hashable, Codable {
    public var enabled: Bool
    public var revision: UInt64
    public var dirtyKeys: [String]
    /// 诊断用原始错误文本（UI 优先按 `lastErrorReason` 展示本地化文案）。
    public var lastError: String?
    /// `ErrorReason` wire 名。
    public var lastErrorReason: String?
    /// 同步事件流当前已连通。
    public var connected: Bool
    /// 因不可自动恢复的错误（设备超限 / 设备未受信任）暂停自动重试，需用户处理后重新启用。
    public var halted: Bool
    /// 最近一次成功完成拉取 + 推送的时间（Unix 毫秒）。
    public var lastSyncedAtUnixMs: Int64?
    /// 本设备实际不同步的同步目录键：用户显式选择、默认本机专属项，以及尚未确认的第 2 代新项。
    public var localOnlyKeys: [String]
    /// 同账号其他近期活跃设备中版本低于本 agent、或从未上报版本的设备（agent 省略空列表）。
    public var outdatedDevices: [SyncOutdatedDevice]
    /// 其他近期活跃设备中比本 agent 更新的最高版本；无则 nil。
    public var newerAppVersion: String?
    /// 待处理项数量（`agent.sync.pending`）：待补填凭据、等待授权、需要插件、新增内容待确认、批量删除待确认。
    public var pendingCount: UInt32

    public init(
        enabled: Bool = false, revision: UInt64 = 0, dirtyKeys: [String] = [], lastError: String? = nil,
        lastErrorReason: String? = nil, connected: Bool = false, halted: Bool = false,
        lastSyncedAtUnixMs: Int64? = nil, localOnlyKeys: [String] = [], outdatedDevices: [SyncOutdatedDevice] = [],
        newerAppVersion: String? = nil, pendingCount: UInt32 = 0
    ) {
        self.enabled = enabled
        self.revision = revision
        self.dirtyKeys = dirtyKeys
        self.lastError = lastError
        self.lastErrorReason = lastErrorReason
        self.connected = connected
        self.halted = halted
        self.lastSyncedAtUnixMs = lastSyncedAtUnixMs
        self.localOnlyKeys = localOnlyKeys
        self.outdatedDevices = outdatedDevices
        self.newerAppVersion = newerAppVersion
        self.pendingCount = pendingCount
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        enabled = try c.decodeIfPresent(Bool.self, forKey: .enabled) ?? false
        revision = try c.decodeIfPresent(UInt64.self, forKey: .revision) ?? 0
        dirtyKeys = try c.decodeIfPresent([String].self, forKey: .dirtyKeys) ?? []
        lastError = try c.decodeIfPresent(String.self, forKey: .lastError)
        lastErrorReason = try c.decodeIfPresent(String.self, forKey: .lastErrorReason)
        connected = try c.decodeIfPresent(Bool.self, forKey: .connected) ?? false
        halted = try c.decodeIfPresent(Bool.self, forKey: .halted) ?? false
        lastSyncedAtUnixMs = try c.decodeIfPresent(Int64.self, forKey: .lastSyncedAtUnixMs)
        localOnlyKeys = try c.decodeIfPresent([String].self, forKey: .localOnlyKeys) ?? []
        // 版本提示字段只做展示：类型不符按缺省处理，列表里坏条目逐个丢弃，不让整个状态解码失败。
        outdatedDevices = (try? c.decodeIfPresent([LossyDevice].self, forKey: .outdatedDevices))?.compactMap(\.value) ?? []
        newerAppVersion = (try? c.decodeIfPresent(String.self, forKey: .newerAppVersion)) ?? nil
        pendingCount = try c.decodeIfPresent(UInt32.self, forKey: .pendingCount) ?? 0
    }
}

/// 版本落后的其他设备：`name` 已是展示名；`appVersion` 缺省 = 该设备从未上报版本。
public struct SyncOutdatedDevice: Codable, Hashable, Sendable {
    public var name: String
    public var appVersion: String?

    public init(name: String, appVersion: String? = nil) {
        self.name = name
        self.appVersion = appVersion
    }

    private enum CodingKeys: String, CodingKey { case name, appVersion }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        name = try c.decode(String.self, forKey: .name)
        appVersion = (try? c.decodeIfPresent(String.self, forKey: .appVersion)) ?? nil
    }
}

/// 数组元素解码失败时记为 nil，由调用方丢弃。
private struct LossyDevice: Decodable {
    let value: SyncOutdatedDevice?
    init(from decoder: any Decoder) throws {
        value = try? SyncOutdatedDevice(from: decoder)
    }
}

/// `agent.sync.setLocalOnly` 重新加入同步时以哪一侧为准（旧主机忽略该字段，按云端处理）。
public enum SyncPrefer: String, Sendable, Hashable, Codable {
    /// 丢弃本机值，按云端值落地（云端没有的键用本机值播种）。
    case cloud
    /// 本机值以当前时刻为编辑时间推送，覆盖云端。
    case local
}

/// `agent.sync.setLocalOnly` 参数：把一组同步目录键（含集合范围键与成员键）设为本设备专属 / 恢复同步
/// （agent 记为逐键显式选择）。`prefer` 只在恢复同步（`localOnly == false`）时有意义；省略 = 云端（旧语义）。
public struct SyncLocalOnlyParams: Sendable, Hashable, Codable {
    public var keys: [String]
    public var localOnly: Bool
    public var prefer: SyncPrefer?

    public init(keys: [String], localOnly: Bool, prefer: SyncPrefer? = nil) {
        self.keys = keys
        self.localOnly = localOnly
        self.prefer = prefer
    }
}

/// 同步状态阶段（优先级：未启用 → 暂停 → 失败 → 连接中 → 同步中 → 已同步）。
public enum SyncPhase: Sendable, Hashable {
    case off, halted, error, connecting, syncing, synced
}

/// 「在此设备同步的范围」分组。
public struct SyncGroup: Sendable, Hashable, Identifiable {
    public enum ID: String, Sendable, Hashable, CaseIterable {
        case appearance, general, ui, download, notify, proxy, bt, btGuard, ed2k, categories
    }

    public let id: ID
    /// 分组标题 i18n 键。
    public let labelKey: String
    public let keys: [String]

    /// 默认本机专属的成员（第 2 代设备相关项）：分组状态判定与「恢复同步」不把它们算作分组主体。
    public var deviceKeys: [String] { keys.filter(SettingsCatalog.defaultLocalSyncKeys.contains) }
    private var coreKeys: [String] { keys.filter { !SettingsCatalog.defaultLocalSyncKeys.contains($0) } }

    /// 分组当前状态：全部参与同步 / 全部本设备专属 / 混合（其他客户端逐键设置过）。
    public enum State: Sendable, Hashable {
        case sync, local, mixed
    }

    /// 有主体成员的分组：只看主体成员（默认本机专属的设备相关项不触发「混合」），主体全部本机专属时
    /// 还要求设备相关项也全部本机专属才算 `.local`；全部是设备相关项的分组（代理）按全部成员判定。
    public func state(localOnlyKeys: [String]) -> State {
        let local = Set(localOnlyKeys)
        let core = coreKeys
        if core.isEmpty {
            let count = keys.filter(local.contains).count
            if count == 0 { return .sync }
            return count == keys.count ? .local : .mixed
        }
        let coreLocal = core.filter(local.contains).count
        if coreLocal == 0 { return .sync }
        if coreLocal < core.count { return .mixed }
        return deviceKeys.allSatisfy(local.contains) ? .local : .mixed
    }

    /// 点击分组开关后应发送的 `setLocalOnly` 参数：仅「全部参与同步」时整组切为本设备专属；
    /// 其余（本设备专属 / 混合）恢复同步——有主体成员的分组只恢复主体成员，设备相关项保持本机专属。
    public func toggleParams(from state: State) -> SyncLocalOnlyParams {
        if state == .sync { return SyncLocalOnlyParams(keys: keys, localOnly: true) }
        let core = coreKeys
        return SyncLocalOnlyParams(keys: core.isEmpty ? keys : core, localOnly: false)
    }
}

public enum SyncRules {
    public static let groups: [SyncGroup] = [
        SyncGroup(id: .appearance, labelKey: "syncScopeAppearance", keys: [
            "appearance.theme_mode", "appearance.dark_theme", "appearance.light_theme",
            "appearance.color_scheme", "appearance.custom_color", "appearance.custom_themes",
        ]),
        SyncGroup(id: .general, labelKey: "syncScopeGeneral", keys: [
            "general.locale", "general.update_channel", "general.auto_check_update", "general.clipboard_watch",
            "general.floating_ball_enabled", "general.floating_ball_active_only",
            "general.component_mirror_base", "desktop.shortcuts.app", "desktop.shortcuts.global",
        ]),
        SyncGroup(id: .ui, labelKey: "syncScopeUi", keys: [
            "ui.show_sidebar_status", "ui.show_sidebar_queues", "ui.show_sidebar_category", "ui.show_sidebar_rss",
            "ui.show_activity_rss", "ui.show_activity_webhooks", "ui.show_activity_theme",
            "ui.show_titlebar_pause_all", "ui.show_titlebar_resume_all", "ui.show_titlebar_settings",
            "ui.show_titlebar_theme",
        ]),
        SyncGroup(id: .download, labelKey: "syncScopeDownload", keys: [
            "download.max_concurrent_tasks", "download.default_segments", "download.auto_max_connections",
            "download.cdn_multi_enabled", "download.cdn_max_nodes", "download.speed_limit_bytes",
            "download.max_auto_retries", "download.auto_retry_delay_secs", "download.auto_resume_on_start",
            "download.remember_last_save_dir", "download.use_server_time", "download.global_user_agent",
            "download.silent_download", "download.keep_awake",
            "download.file_exists_behavior", "download.file_missing_action", "download.dedup_same_url",
            "download.hash_after_download", "download.hash_algorithm", "download.completed_record_retention_days",
            "download.upload_limit_bytes", "download.user_agent_presets",
        ]),
        SyncGroup(id: .notify, labelKey: "syncScopeNotify", keys: [
            "download.notify_on_complete", "desktop.notify_on_fail",
            "desktop.sound.task_started", "desktop.sound.task_completed", "desktop.sound.task_failed",
            "desktop.sound.queue_started", "desktop.sound.queue_finished",
        ]),
        SyncGroup(id: .proxy, labelKey: "syncScopeProxy", keys: [
            "proxy.mode", "proxy.type", "proxy.host", "proxy.port", "proxy.username", "proxy.no_list",
            "proxy.protocol_http", "proxy.protocol_ftp", "proxy.protocol_hls", "proxy.protocol_dash",
            "proxy.protocol_bt", "proxy.protocol_ed2k", "proxy.rules",
        ]),
        SyncGroup(id: .bt, labelKey: "syncScopeBt", keys: [
            "bt.enabled", "bt.enable_dht", "bt.enable_upnp", "bt.enable_utp", "bt.custom_trackers",
            "bt.piece_order", "bt.first_last_pieces_first", "bt.tracker_sub_enabled",
            "bt.tracker_sub_urls",
            "bt.seed_ratio_limit", "bt.seed_post_ratio_limit", "bt.seed_time_limit_minutes",
            "bt.seed_inactive_time_limit_minutes", "bt.seed_limit_operator", "bt.seed_then_action",
            "bt.seed_max_active",
            "bt.enable_lsd", "bt.enable_webseed", "bt.announce_all_tiers", "bt.announce_all_trackers",
            "bt.selection_auto_default", "bt.seed_enabled", "bt.auto_reseed", "bt.mse_mode", "bt.utp_congestion",
            "bt.seed_time_limit_unit", "bt.seed_inactive_time_limit_unit",
            "bt.upload_slots", "bt.max_connections", "bt.max_connections_per_torrent", "bt.proxy_enabled",
            "bt.proxy_peers", "bt.proxy_source", "bt.i2p_enabled", "bt.i2p_mixed",
        ]),
        SyncGroup(id: .btGuard, labelKey: "syncScopeBtGuard", keys: [
            "bt.guard.enabled", "bt.guard.rule_excessive", "bt.guard.rule_rerequest", "bt.guard.rule_rewind",
            "bt.guard.rule_lag", "bt.guard.rule_fingerprint", "bt.guard.cloud_mode", "bt.guard.excess_ratio_pct",
            "bt.guard.min_torrent_mib", "bt.guard.rewind_tolerance_pct", "bt.guard.throttle_kib",
            "bt.guard.ban_base_hours", "bt.guard.ban_max_days", "bt.guard.downloading_max_action",
            "bt.guard.skip_private", "bt.guard.skip_lan", "bt.guard.ipv6_prefix", "bt.guard.filter_urls",
            "bt.guard.client_rules", "bt.guard.cloud_enabled",
        ]),
        SyncGroup(id: .ed2k, labelKey: "syncScopeEd2k", keys: [
            "ed2k.enable_kad", "ed2k.enable_upnp", "ed2k.server_list", "ed2k.server_sub_enabled", "ed2k.server_sub_urls",
        ]),
        SyncGroup(id: .categories, labelKey: "syncScopeCategories", keys: ["custom_categories"]),
    ]

    /// 旧主机（不支持 `agent.sync.scope`）的分组开关回退：只含第 1 代键——旧主机的 `setLocalOnly` 对目录外的键
    /// 一律 `UnknownKey`，它的 `localOnlyKeys` 也不会出现第 2 代键。第 1 代键为空的分组（代理）不出现。
    public static let legacyGroups: [SyncGroup] = groups.compactMap { group in
        let keys = group.keys.filter { !SettingsCatalog.generation2SyncKeys.contains($0) }
        return keys.isEmpty ? nil : SyncGroup(id: group.id, labelKey: group.labelKey, keys: keys)
    }

    public static func phase(_ sync: SyncStatusDto) -> SyncPhase {
        if !sync.enabled { return .off }
        if sync.halted { return .halted }
        if sync.lastError != nil || sync.lastErrorReason != nil { return .error }
        if !sync.connected { return .connecting }
        return sync.dirtyKeys.isEmpty ? .synced : .syncing
    }

    /// 失败 / 暂停原因文案键：按 reason 本地化，未映射时回退通用文案（不显示服务端诊断原文）。
    public static func reasonKey(_ sync: SyncStatusDto) -> String {
        sync.lastErrorReason.flatMap { AccountRules.errorKey(forReason: $0, context: .sync) } ?? "cloudSyncErrorGeneric"
    }

    /// 「已同步 · {time}」的相对时间：刚刚 / n 分钟前 / n 小时前 / n 天前。
    public enum Ago: Sendable, Hashable {
        case justNow
        case minutes(Int)
        case hours(Int)
        case days(Int)
    }

    public static func ago(syncedAtMs: Int64, nowMs: Int64) -> Ago {
        let seconds = max(0, (nowMs - syncedAtMs) / 1000)
        if seconds < 60 { return .justNow }
        if seconds < 3600 { return .minutes(Int(seconds / 60)) }
        if seconds < 86400 { return .hours(Int(seconds / 3600)) }
        return .days(Int(seconds / 86400))
    }
}
