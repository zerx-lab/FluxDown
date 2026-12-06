package com.fluxdown.core.protocol

import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import java.security.MessageDigest
import kotlin.math.max

/*
 * 云端配置同步（`agent.sync.get|enable|disable|now|setLocalOnly` 与 v2 的
 * `scope|setCollectionPolicy|pending|acceptPending|dismissPending|overwriteCloud|restoreFromCloud|history|revert`）。
 * 镜像 `native/protocol/src/agent.rs` 的 `SyncStatusDto` / `SyncScopeDto` / `SyncPendingDto` 等（同 iOS `Sync.swift`）；
 * 范围分组与状态优先级镜像 Web `account/syncGroups.ts`
 * （键表 = `settings.rs::SYNC_SETTING_SPECS`（137 项 = 92 个 daemon 键 + 40 个偏好键 + 1 个自定义主题范围键 + 4 个集合范围键；目录代次 2），
 * 分组 = `settings.rs::sync_group`，与 [SettingsCatalog] 的同步目录一一对应）。
 * 内置分组表 [SyncRules.groups] 只服务没有 `agent.sync.scope` 的旧主机，且只含第 1 代键（设计 §2.8）；新主机一律渲染 [SyncScope]。
 */

/** 同账号下版本低于本机（或从未上报版本）的其他设备；[name] 已是展示名，[appVersion] = null 表示从未上报版本。 */
data class SyncOutdatedDevice(val name: String, val appVersion: String? = null) {
    companion object {
        /** 缺 `name` 的项丢弃。 */
        fun fromJson(v: JsonValue?): SyncOutdatedDevice? {
            if (v !is JsonValue.Obj) return null
            val name = v.strOrNull("name") ?: return null
            return SyncOutdatedDevice(name, v.strOrNull("appVersion"))
        }

        fun listFromJson(v: JsonValue?): List<SyncOutdatedDevice> = (v.arrayOrNull ?: emptyList()).mapNotNull { fromJson(it) }
    }
}

/** `agent.sync` 分区 / `agent.sync.get|setLocalOnly` 结果。 */
data class SyncStatusDto(
    val enabled: Boolean = false,
    val revision: Long = 0,
    val dirtyKeys: List<String> = emptyList(),
    /** 诊断用原始错误文本（UI 优先按 [lastErrorReason] 展示本地化文案）。 */
    val lastError: String? = null,
    /** `ErrorReason` wire 名。 */
    val lastErrorReason: String? = null,
    /** 同步事件流当前已连通。 */
    val connected: Boolean = false,
    /** 因不可自动恢复的错误（设备超限 / 设备未受信任）暂停自动重试，需用户处理后重新启用。 */
    val halted: Boolean = false,
    /** 最近一次成功完成拉取 + 推送的时间（Unix 毫秒）。 */
    val lastSyncedAtUnixMs: Long? = null,
    /** 本设备有效不参与云同步的同步目录键（显式选择、默认本机专属项、未确认的第 2 代新项）。 */
    val localOnlyKeys: List<String> = emptyList(),
    /** 同账号下近期活跃、版本低于本机或从未上报版本的其他设备；旧 agent 缺省 = 空。 */
    val outdatedDevices: List<SyncOutdatedDevice> = emptyList(),
    /** 其他近期活跃设备中比本机更新的最高版本；无 = null。 */
    val newerAppVersion: String? = null,
    /** 待处理项数量（见 `agent.sync.pending`）；旧 agent 缺省 = 0。 */
    val pendingCount: Int = 0,
) {
    companion object {
        /** 分区缺失 / `null` / 非对象 → 全默认（未启用）；旧 agent 不下发的字段取默认。 */
        fun fromJson(v: JsonValue?): SyncStatusDto {
            if (v !is JsonValue.Obj) return SyncStatusDto()
            return SyncStatusDto(
                enabled = v.bool("enabled"),
                revision = v.long("revision"),
                dirtyKeys = v.strings("dirtyKeys"),
                lastError = v.strOrNull("lastError"),
                lastErrorReason = v.strOrNull("lastErrorReason"),
                connected = v.bool("connected"),
                halted = v.bool("halted"),
                lastSyncedAtUnixMs = v.longOrNull("lastSyncedAtUnixMs"),
                localOnlyKeys = v.strings("localOnlyKeys"),
                outdatedDevices = SyncOutdatedDevice.listFromJson(v["outdatedDevices"]),
                newerAppVersion = v.strOrNull("newerAppVersion"),
                pendingCount = v.int("pendingCount").coerceAtLeast(0),
            )
        }
    }
}

/**
 * `agent.sync.setLocalOnly` 参数：把一组同步目录键设为本设备专属 / 恢复同步。
 * [prefer] 只在恢复同步（`localOnly = false`）时有意义：本机值覆盖云端（[SyncPrefer.Local]）或丢弃本机值取云端（[SyncPrefer.Cloud]）；
 * 缺省 = 不发送，agent 按云端处理（旧语义；旧主机也只认这个）。
 */
data class SyncLocalOnlyParams(val keys: List<String>, val localOnly: Boolean, val prefer: SyncPrefer? = null) {
    fun toJson(): JsonValue =
        jsonObjectOmitNulls("keys" to keys, "localOnly" to localOnly, "prefer" to prefer?.wire.takeIf { !localOnly })
}

/** 同步状态阶段（优先级：未启用 → 暂停 → 失败 → 连接中 → 同步中 → 已同步）。 */
enum class SyncPhase { Off, Halted, Error, Connecting, Syncing, Synced }

/** 分组当前状态：全部参与同步 / 全部本设备专属 / 混合（其他客户端逐键设置过）。 */
enum class SyncGroupState { Sync, Local, Mixed }

/** 「在此设备同步的范围」分组 id（顺序 = 页面顺序）。 */
enum class SyncGroupId(val wire: String) {
    Appearance("appearance"), General("general"), Ui("ui"), Download("download"), Bt("bt"), Ed2k("ed2k"), Categories("categories"),
}

/** 「在此设备同步的范围」分组。 */
class SyncGroup(val id: SyncGroupId, val labelKey: String, val keys: List<String>) {
    fun state(localOnlyKeys: Collection<String>): SyncGroupState {
        val local = localOnlyKeys.toHashSet()
        val count = keys.count { it in local }
        return when (count) {
            0 -> SyncGroupState.Sync
            keys.size -> SyncGroupState.Local
            else -> SyncGroupState.Mixed
        }
    }

    /**
     * 点击分组开关后应发送的 `setLocalOnly` 参数：仅「全部参与同步」时切为本设备专属，
     * 其余（本设备专属 / 混合）一律恢复同步。
     */
    fun toggleParams(from: SyncGroupState): SyncLocalOnlyParams =
        SyncLocalOnlyParams(keys = keys, localOnly = from == SyncGroupState.Sync)
}

/**
 * 旧主机（没有 `agent.sync.scope`）的内置分组表：只含第 1 代目录键（83 项），旧 agent 的 `setLocalOnly` 遇到目录外的键会整批拒绝
 * （`UnknownKey`）。第 2 代新增的键与分组（通知 / 代理 / BT 防吸血…）只在新主机的 [SyncScope] 里出现。
 */
object SyncRules {
    val groups: List<SyncGroup> = listOf(
        SyncGroup(
            SyncGroupId.Appearance, "syncScopeAppearance",
            listOf(
                "appearance.theme_mode", "appearance.dark_theme", "appearance.light_theme",
                "appearance.color_scheme", "appearance.custom_color", "appearance.custom_themes",
                "appearance.file_icon_pack",
            ),
        ),
        SyncGroup(
            SyncGroupId.General, "syncScopeGeneral",
            listOf(
                "general.locale", "general.update_channel", "general.auto_check_update", "general.clipboard_watch",
                "general.floating_ball_enabled", "general.floating_ball_active_only",
            ),
        ),
        SyncGroup(
            SyncGroupId.Ui, "syncScopeUi",
            listOf(
                "ui.show_sidebar_status", "ui.show_sidebar_queues", "ui.show_sidebar_category", "ui.show_sidebar_rss",
                "ui.show_activity_rss", "ui.show_activity_webhooks", "ui.show_activity_assistant",
                "ui.show_activity_theme", "ui.show_activity_account",
                "ui.show_titlebar_pause_all", "ui.show_titlebar_resume_all", "ui.show_titlebar_settings",
                "ui.show_titlebar_theme",
            ),
        ),
        SyncGroup(
            SyncGroupId.Download, "syncScopeDownload",
            listOf(
                "download.max_concurrent_tasks", "download.default_segments", "download.auto_max_connections",
                "download.cdn_multi_enabled", "download.cdn_max_nodes", "download.speed_limit_bytes",
                "download.max_auto_retries", "download.auto_retry_delay_secs", "download.auto_resume_on_start",
                "download.remember_last_save_dir", "download.use_server_time", "download.global_user_agent",
                "download.notify_on_complete", "download.silent_download", "download.keep_awake",
            ),
        ),
        SyncGroup(
            SyncGroupId.Bt, "syncScopeBt",
            listOf(
                "bt.enabled", "bt.enable_dht", "bt.enable_upnp", "bt.enable_utp", "bt.custom_trackers",
                "bt.piece_order", "bt.first_last_pieces_first", "bt.tracker_sub_enabled",
                "bt.tracker_sub_urls",
                "bt.seed_ratio_limit", "bt.seed_post_ratio_limit", "bt.seed_time_limit_minutes",
                "bt.seed_inactive_time_limit_minutes", "bt.seed_limit_operator", "bt.seed_then_action",
                "bt.seed_max_active",
                "bt.guard.enabled", "bt.guard.rule_excessive", "bt.guard.rule_rerequest", "bt.guard.rule_rewind",
                "bt.guard.rule_lag", "bt.guard.rule_fingerprint", "bt.guard.cloud_mode", "bt.guard.excess_ratio_pct",
                "bt.guard.min_torrent_mib", "bt.guard.rewind_tolerance_pct", "bt.guard.throttle_kib",
                "bt.guard.ban_base_hours", "bt.guard.ban_max_days", "bt.guard.downloading_max_action",
                "bt.guard.skip_private", "bt.guard.skip_lan", "bt.guard.ipv6_prefix", "bt.guard.filter_urls",
                "bt.guard.client_rules", "bt.guard.cloud_enabled",
            ),
        ),
        SyncGroup(
            SyncGroupId.Ed2k, "syncScopeEd2k",
            listOf(
                "ed2k.enable_kad", "ed2k.enable_upnp", "ed2k.server_list", "ed2k.server_sub_enabled", "ed2k.server_sub_urls",
            ),
        ),
        SyncGroup(SyncGroupId.Categories, "syncScopeCategories", listOf("custom_categories")),
    )

    fun phase(sync: SyncStatusDto): SyncPhase = when {
        !sync.enabled -> SyncPhase.Off
        sync.halted -> SyncPhase.Halted
        sync.lastError != null || sync.lastErrorReason != null -> SyncPhase.Error
        !sync.connected -> SyncPhase.Connecting
        sync.dirtyKeys.isEmpty() -> SyncPhase.Synced
        else -> SyncPhase.Syncing
    }

    /** 失败 / 暂停原因文案键：按 reason 本地化，未映射时回退通用文案（不显示服务端诊断原文）。 */
    fun reasonKey(sync: SyncStatusDto): String =
        sync.lastErrorReason?.let { AccountRules.errorKeyForReason(it, AccountErrorContext.Sync) } ?: "cloudSyncErrorGeneric"

    /** 「已同步 · {time}」的相对时间：刚刚 / n 分钟前 / n 小时前 / n 天前。 */
    sealed interface Ago {
        data object JustNow : Ago

        data class Minutes(val n: Int) : Ago

        data class Hours(val n: Int) : Ago

        data class Days(val n: Int) : Ago
    }

    fun ago(syncedAtMs: Long, nowMs: Long): Ago {
        val seconds = max(0L, (nowMs - syncedAtMs) / 1000)
        return when {
            seconds < 60 -> Ago.JustNow
            seconds < 3600 -> Ago.Minutes((seconds / 60).toInt())
            seconds < 86400 -> Ago.Hours((seconds / 3600).toInt())
            else -> Ago.Days((seconds / 86400).toInt())
        }
    }
}

// ───────────────────────────── 同步范围树（`agent.sync.scope`） ─────────────────────────────

/** 重新加入同步时以哪一侧为准（[SyncLocalOnlyParams.prefer]）：丢弃本机值取云端 / 本机值覆盖云端。 */
enum class SyncPrefer(val wire: String) { Cloud("cloud"), Local("local") }

/**
 * 同步范围项种类：设置键 / 集合范围键 / 集合成员。新主机新增的种类读作 [Unknown]：照常列出，但不给开关
 * （本版本不知道它的语义，也就不替它决定本机专属 / 同步）。
 */
enum class SyncScopeItemKind(val wire: String) {
    Setting("setting"), Collection("collection"), Member("member"), Unknown("unknown");

    companion object {
        fun fromWire(wire: String?): SyncScopeItemKind = entries.firstOrNull { it.wire == wire } ?: Unknown
    }
}

/**
 * 同步范围项状态（服务端优先级已折算，客户端只渲染）。新主机新增的状态读作 [Unknown]：中性展示、不可切换，
 * 不冒充「已同步」。
 */
enum class SyncScopeItemState(val wire: String) {
    Synced("synced"), Dirty("dirty"), Local("local"), Pending("pending"),
    Unsupported("unsupported"), Unsyncable("unsyncable"), TooLarge("tooLarge"), Unknown("unknown");

    companion object {
        fun fromWire(wire: String?): SyncScopeItemState = entries.firstOrNull { it.wire == wire } ?: Unknown
    }
}

/**
 * 集合入站策略：云端新成员自动加入 / 先询问。取值随主机版本增长，所以不是枚举：未知取值原样保留，
 * 改别的策略字段回写时不会被改成默认值。
 */
@JvmInline
value class SyncIncoming(val wire: String) {
    companion object {
        val Auto = SyncIncoming("auto")
        val Ask = SyncIncoming("ask")

        /** 缺失 / 空串读作 [Auto]（serde `#[default]`）。 */
        fun fromWire(wire: String?): SyncIncoming = if (wire.isNullOrEmpty()) Auto else SyncIncoming(wire)
    }
}

/** 集合删除策略：其他设备删除后本机跟随 / 保留。取值规则同 [SyncIncoming]。 */
@JvmInline
value class SyncDeletes(val wire: String) {
    companion object {
        val Follow = SyncDeletes("follow")
        val Keep = SyncDeletes("keep")

        /** 缺失 / 空串读作 [Follow]（serde `#[default]`）。 */
        fun fromWire(wire: String?): SyncDeletes = if (wire.isNullOrEmpty()) Follow else SyncDeletes(wire)
    }
}

/**
 * `SyncCollectionPolicyDto`：集合的入站 / 删除策略（设备本地）；[rssAutoDownload] 仅 RSS 集合有意义；
 * [syncCredentials] 仅 `rss.sources` / `webhooks.endpoints` / `plugins.settings` 有意义（默认关；缺失读作 false）。
 */
data class SyncCollectionPolicy(
    val incoming: SyncIncoming = SyncIncoming.Auto,
    val deletes: SyncDeletes = SyncDeletes.Follow,
    val rssAutoDownload: Boolean = true,
    val syncCredentials: Boolean = false,
) {
    fun toJson(): JsonValue =
        jsonObject(
            "incoming" to incoming.wire,
            "deletes" to deletes.wire,
            "rssAutoDownload" to rssAutoDownload,
            "syncCredentials" to syncCredentials,
        )

    companion object {
        /** 缺失 / 非对象 → 全默认（auto / follow / true / false）。 */
        fun fromJson(v: JsonValue?): SyncCollectionPolicy {
            if (v !is JsonValue.Obj) return SyncCollectionPolicy()
            return SyncCollectionPolicy(
                incoming = SyncIncoming.fromWire(v.strOrNull("incoming")),
                deletes = SyncDeletes.fromWire(v.strOrNull("deletes")),
                rssAutoDownload = v.bool("rssAutoDownload", true),
                syncCredentials = v.bool("syncCredentials", false),
            )
        }
    }
}

/** `agent.sync.setCollectionPolicy` 参数。[collection] = 集合范围键（`rss.sources` 等）。 */
data class SyncCollectionPolicyParams(val collection: String, val policy: SyncCollectionPolicy) {
    fun toJson(): JsonValue = jsonObject("collection" to collection, "policy" to policy.toJson())
}

/**
 * `SyncScopeItemDto`：同步范围的一项（设置键 / 集合范围键 / 集合成员）。不含任何设置值。
 * 设置项的 [label] = 同步键本身；成员的 [label] = 显示名（订阅名 / 端点名）。[policy] 只在集合项上下发。
 */
data class SyncScopeItem(
    val key: String,
    val kind: SyncScopeItemKind,
    val label: String,
    val synced: Boolean,
    val defaultSynced: Boolean,
    val overridden: Boolean,
    val state: SyncScopeItemState,
    /** 状态原因稳定码：`credentials` / `consent` / `needsPlugin` / `localPackage` / `devMode` / `featureMissing` / `needsAppUpdate`。 */
    val reason: String?,
    /** 值含不上云的凭据 / 设备字段。 */
    val hasLocalFields: Boolean,
    val lastDevice: String?,
    val editedAtUnixMs: Long?,
    val policy: SyncCollectionPolicy?,
    val children: List<SyncScopeItem>,
) {
    /**
     * 用户可切换：此设备不支持 / 无法同步的项只展示原因；本版本不认识的种类 / 状态同样只展示
     * （不替未知语义的项决定是否同步）。
     */
    val togglable: Boolean
        get() = kind != SyncScopeItemKind.Unknown &&
            state != SyncScopeItemState.Unsupported &&
            state != SyncScopeItemState.Unsyncable &&
            state != SyncScopeItemState.Unknown

    /** 集合项是否有入站 / 删除策略可调：内置集合范围键，或主机为该集合下发了策略。 */
    val supportsPolicy: Boolean get() = kind == SyncScopeItemKind.Collection && (policy != null || key in SyncMemberKey.scopes)

    /** 点击该项开关后应发送的 `setLocalOnly` 参数：当前同步 → 切为本设备专属；否则恢复同步（[prefer] 决定取向）。 */
    fun toggleParams(prefer: SyncPrefer?): SyncLocalOnlyParams =
        if (synced) SyncLocalOnlyParams(listOf(key), true) else SyncLocalOnlyParams(listOf(key), false, prefer)

    /** 状态徽标 / 副标题文案键（已同步无徽标）；本版本不认识的种类 / 状态给中性的「此处不支持」。 */
    val statusKey: String?
        get() {
            val byState = when (state) {
                SyncScopeItemState.Synced -> null
                SyncScopeItemState.Dirty -> "syncStateDirty"
                SyncScopeItemState.Local -> "syncStateLocal"
                SyncScopeItemState.Pending -> when (reason) {
                    "credentials" -> "syncPendingCredentials"
                    "consent" -> "syncPendingConsent"
                    "needsPlugin" -> "syncPendingNeedsPlugin"
                    else -> "syncPendingTitle"
                }
                SyncScopeItemState.Unsupported, SyncScopeItemState.Unknown ->
                    if (reason == "needsAppUpdate") "syncReasonNeedsAppUpdate" else "syncStateUnsupported"
                SyncScopeItemState.Unsyncable -> when (reason) {
                    "localPackage" -> "syncReasonLocalPackage"
                    "devMode" -> "syncReasonDevMode"
                    else -> "syncStateUnsyncable"
                }
                SyncScopeItemState.TooLarge -> "syncStateTooLarge"
            }
            return byState ?: if (kind == SyncScopeItemKind.Unknown) "syncStateUnsupported" else null
        }

    companion object {
        /** 缺 `key` 的项丢弃；其余字段宽松取默认。 */
        fun fromJson(v: JsonValue?): SyncScopeItem? {
            if (v !is JsonValue.Obj) return null
            val key = v.strOrNull("key") ?: return null
            return SyncScopeItem(
                key = key,
                kind = SyncScopeItemKind.fromWire(v.strOrNull("kind")),
                label = v.str("label", key),
                synced = v.bool("synced"),
                defaultSynced = v.bool("defaultSynced"),
                overridden = v.bool("overridden"),
                state = SyncScopeItemState.fromWire(v.strOrNull("state")),
                reason = v.strOrNull("reason"),
                hasLocalFields = v.bool("hasLocalFields"),
                lastDevice = v.strOrNull("lastDevice"),
                editedAtUnixMs = v.longOrNull("editedAtUnixMs"),
                policy = (v["policy"] as? JsonValue.Obj)?.let { SyncCollectionPolicy.fromJson(it) },
                children = v.list("children").mapNotNull { fromJson(it) },
            )
        }
    }
}

/** `SyncScopeGroupDto`：一个范围分组（[id] = `SyncGroup::id` wire 名，如 `appearance` / `rss` / `plugins`）。 */
data class SyncScopeGroup(val id: String, val items: List<SyncScopeItem>) {
    /** 分组标题文案键；未知分组（新主机新增）为 null，由 [fallbackLabel] 给出可读名。 */
    val labelKey: String? get() = SyncScopeRules.groupLabelKey(id)

    /** 未知分组的可读名：由分组 id 推导（`btGuard` → `Bt guard`）。 */
    val fallbackLabel: String get() = SyncScopeRules.humanize(id)

    /** 分组开关控制的项：设置键与集合范围键（成员行单独开关）；不支持 / 无法同步 / 本版本不认识的项不参与。 */
    val toggleItems: List<SyncScopeItem> get() = items.filter { it.togglable }

    /**
     * 此组带成员行（订阅 / 端点 / 插件，也包括新主机新增的集合）与集合策略的集合项。
     * 按项种类判定，与分组 id 无关：新增集合分组无需客户端升级就能渲染成员。
     */
    val collections: List<SyncScopeItem>
        get() = items.filter { it.kind == SyncScopeItemKind.Collection && it.togglable }

    /** 去掉集合项后的同组设置项：集合分组里若还有设置键，用它们的分组开关控制。 */
    fun withoutCollections(): SyncScopeGroup = SyncScopeGroup(id, items.filter { it.kind != SyncScopeItemKind.Collection })

    fun state(): SyncGroupState {
        val toggles = toggleItems
        return when (toggles.count { it.synced }) {
            0 -> SyncGroupState.Local
            toggles.size -> SyncGroupState.Sync
            else -> SyncGroupState.Mixed
        }
    }

    /** 点击分组开关会把本组切到「同步」（需要用户选取向）；全部已同步时点击 = 切为本设备专属。 */
    val enablesSync: Boolean get() = state() != SyncGroupState.Sync

    /**
     * 点击分组开关后应发送的 `setLocalOnly` 参数。全部同步 → 只把仍同步的项切为本设备专属；
     * 其余（本设备专属 / 混合）→ 只恢复当前不同步的项（已同步的项不重新取向，避免本机值覆盖他端较新的编辑）。
     */
    fun toggleParams(prefer: SyncPrefer?): SyncLocalOnlyParams {
        val toggles = toggleItems
        return if (state() == SyncGroupState.Sync) {
            SyncLocalOnlyParams(toggles.filter { it.synced }.map { it.key }, true)
        } else {
            SyncLocalOnlyParams(toggles.filter { !it.synced }.map { it.key }, false, prefer)
        }
    }

    /** 分组副标题文案键：混合 → 部分同步；否则有超限 / 待上传项时提示。 */
    val statusKey: String?
        get() = when {
            state() == SyncGroupState.Mixed -> "syncScopeMixed"
            toggleItems.any { it.synced && it.state == SyncScopeItemState.TooLarge } -> "syncStateTooLarge"
            toggleItems.any { it.synced && it.state == SyncScopeItemState.Dirty } -> "syncStateDirty"
            else -> null
        }
}

/** `agent.sync.scope` 结果：分组顺序 = 页面顺序。 */
data class SyncScope(val groups: List<SyncScopeGroup>) {
    /** 按同步键找一项（设置键 / 集合范围键 / 成员键）；找不到为 null。 */
    fun find(key: String): SyncScopeItem? {
        fun search(items: List<SyncScopeItem>): SyncScopeItem? {
            for (item in items) {
                if (item.key == key) return item
                search(item.children)?.let { return it }
            }
            return null
        }
        for (group in groups) search(group.items)?.let { return it }
        return null
    }

    companion object {
        /** 空分组丢弃；非对象读作空树。 */
        fun fromJson(v: JsonValue?): SyncScope = SyncScope(
            v.list("groups").mapNotNull { g ->
                val id = g.strOrNull("id") ?: return@mapNotNull null
                val items = g.list("items").mapNotNull { SyncScopeItem.fromJson(it) }
                if (items.isEmpty()) null else SyncScopeGroup(id, items)
            },
        )
    }
}

object SyncScopeRules {
    private val groupLabelKeys: Map<String, String> = mapOf(
        "appearance" to "syncScopeAppearance",
        "general" to "syncScopeGeneral",
        "ui" to "syncScopeUi",
        "download" to "syncScopeDownload",
        "notify" to "syncScopeNotify",
        "proxy" to "syncScopeProxy",
        "bt" to "syncScopeBt",
        "btGuard" to "syncScopeBtGuard",
        "ed2k" to "syncScopeEd2k",
        "categories" to "syncScopeCategories",
        "rss" to "syncScopeRss",
        "webhooks" to "syncScopeWebhooks",
        "plugins" to "syncScopePlugins",
    )

    /** 已知分组的标题文案键；未知分组为 null（见 [humanize]）。 */
    fun groupLabelKey(id: String): String? = groupLabelKeys[id]

    /**
     * 标识符 → 可读词组：`_` / `.` / `-` 换空格，驼峰处断词，首字母大写（`btGuard` → `Bt guard`）。
     * 供新主机新增的分组 / 集合 / 补填字段在没有专属文案时显示。
     */
    fun humanize(identifier: String): String {
        val out = StringBuilder()
        var previousLower = false
        for (ch in identifier) {
            when {
                ch == '_' || ch == '.' || ch == '-' -> {
                    if (out.isNotEmpty() && out.last() != ' ') out.append(' ')
                    previousLower = false
                }
                ch.isUpperCase() && previousLower -> {
                    out.append(' ').append(ch.lowercaseChar())
                    previousLower = false
                }
                else -> {
                    out.append(ch)
                    previousLower = ch.isLowerCase() || ch.isDigit()
                }
            }
        }
        return out.toString().trim().replaceFirstChar { it.uppercase() }
    }

    /** 同步键的可读名：去掉第一段（分组前缀）后 [humanize]（`notes.items` → `Items`）。 */
    fun humanizeKey(key: String): String {
        val parts = key.split('.')
        return humanize((if (parts.size > 1) parts.drop(1) else parts).joinToString("."))
    }

    /** 主机没有 `agent.sync.scope`（method-not-found 归一为 `Unsupported`）：回退内置分组表与旧语义。 */
    fun isScopeUnavailable(e: HostException): Boolean = e.code == HostErrorCode.Unsupported

    /** 勾选 / 取消某个策略开关后要发送的参数；其余策略字段保持当前值。 */
    fun policyParams(
        collection: SyncScopeItem,
        incomingAsk: Boolean? = null,
        deletesKeep: Boolean? = null,
        rssAutoDownload: Boolean? = null,
        syncCredentials: Boolean? = null,
    ): SyncCollectionPolicyParams {
        val current = collection.policy ?: SyncCollectionPolicy()
        return SyncCollectionPolicyParams(
            collection.key,
            current.copy(
                incoming = incomingAsk?.let { if (it) SyncIncoming.Ask else SyncIncoming.Auto } ?: current.incoming,
                deletes = deletesKeep?.let { if (it) SyncDeletes.Keep else SyncDeletes.Follow } ?: current.deletes,
                rssAutoDownload = rssAutoDownload ?: current.rssAutoDownload,
                syncCredentials = syncCredentials ?: current.syncCredentials,
            ),
        )
    }

    /** 「同时同步凭据」只对带凭据的集合有意义：订阅 / Webhook 端点 / 插件设置（不含 `plugins.installed`）。 */
    fun supportsCredentials(collectionKey: String): Boolean =
        collectionKey == SyncMemberKey.RSS_SOURCES_SCOPE ||
            collectionKey == SyncMemberKey.WEBHOOK_ENDPOINTS_SCOPE ||
            collectionKey == SyncMemberKey.PLUGIN_SETTINGS_SCOPE
}

// ───────────────────────────── 待处理（`agent.sync.pending`） ─────────────────────────────

/** 待处理项种类。新主机新增的种类读作 [Unknown]：照常列出，只给「忽略」（本版本不知道怎么处理它）。 */
enum class SyncPendingKind(val wire: String, val labelKey: String) {
    Credentials("credentials", "syncPendingCredentials"),
    Consent("consent", "syncPendingConsent"),
    NeedsPlugin("needsPlugin", "syncPendingNeedsPlugin"),
    Incoming("incoming", "syncPendingIncoming"),
    BulkDelete("bulkDelete", "syncPendingBulkDelete"),
    Unknown("unknown", "syncPendingTitle");

    companion object {
        fun fromWire(wire: String?): SyncPendingKind = entries.firstOrNull { it.wire == wire } ?: Unknown
    }
}

/**
 * `acceptPending.action`：批量删除闸门的处理动作（跟随 / 保留 / 撤销），以及 RSS 凭据补填时声明
 * 「地址不含凭据」（订阅创建后其地址正常上云）。
 */
enum class SyncAcceptAction(val wire: String) {
    Follow("follow"), Keep("keep"), Restore("restore"), UrlHasNoCredentials("urlHasNoCredentials")
}

/**
 * 待处理项上的用户动作；[accept] 非空 = `acceptPending` 带该 `action`。
 * [UrlNoCredentials] 不在列表行上（它要求先填订阅地址），只在补填表单里出现（见 [SyncPending.canMarkUrlSafe]）。
 */
enum class SyncPendingAction(val labelKey: String, val accept: SyncAcceptAction? = null) {
    Fill("syncPendingFill"),
    Accept("syncPendingAccept"),
    Dismiss("syncPendingDismiss"),
    Follow("syncBulkDeleteFollow", SyncAcceptAction.Follow),
    Keep("syncBulkDeleteKeep", SyncAcceptAction.Keep),
    Restore("syncBulkDeleteRestore", SyncAcceptAction.Restore),
    UrlNoCredentials("syncPendingUrlNoCredentials", SyncAcceptAction.UrlHasNoCredentials),
}

/** `SyncPendingDto`。[fields] 只含共享字段（不含凭据）。 */
data class SyncPending(
    val id: String,
    val kind: SyncPendingKind,
    /** 相关同步键（成员键或集合范围键）。 */
    val key: String,
    val label: String,
    /** 需要补填的字段名（`Credentials`）。 */
    val missingFields: List<String>,
    val fields: JsonValue?,
    /** 批量删除闸门：将被删除的成员显示名。 */
    val members: List<String>,
    val sourceDevice: String?,
) {
    /**
     * 移动端可执行的动作。等待授权 / 需要插件都依赖本机插件能力（移动端没有插件功能），只能忽略
     * （成员改为本机专属）；补填凭据必须有可补填的字段，否则同样只能忽略。
     */
    val actions: List<SyncPendingAction>
        get() = when (kind) {
            SyncPendingKind.Credentials ->
                if (missingFields.isEmpty()) listOf(SyncPendingAction.Dismiss) else listOf(SyncPendingAction.Fill, SyncPendingAction.Dismiss)
            SyncPendingKind.Consent, SyncPendingKind.NeedsPlugin, SyncPendingKind.Unknown -> listOf(SyncPendingAction.Dismiss)
            SyncPendingKind.Incoming -> listOf(SyncPendingAction.Accept, SyncPendingAction.Dismiss)
            SyncPendingKind.BulkDelete -> listOf(SyncPendingAction.Follow, SyncPendingAction.Keep, SyncPendingAction.Restore)
        }

    /** RSS 订阅的凭据补填可声明「地址不含凭据」：之后该订阅地址随订阅上云。其他集合没有这个动作。 */
    val canMarkUrlSafe: Boolean
        get() = kind == SyncPendingKind.Credentials && key.startsWith("rss.sources.")

    companion object {
        /** 缺 `id` 的项丢弃；未知种类（新主机新增）保留为 [SyncPendingKind.Unknown]，计数与列表保持一致。 */
        fun fromJson(v: JsonValue?): SyncPending? {
            if (v !is JsonValue.Obj) return null
            val id = v.strOrNull("id") ?: return null
            val kind = SyncPendingKind.fromWire(v.strOrNull("kind"))
            val key = v.str("key")
            return SyncPending(
                id = id,
                kind = kind,
                key = key,
                label = v.str("label", key),
                missingFields = v.strings("missingFields"),
                fields = v["fields"],
                members = v.strings("members"),
                sourceDevice = v.strOrNull("sourceDevice"),
            )
        }

        fun listFromJson(v: JsonValue?): List<SyncPending> = (v.arrayOrNull ?: emptyList()).mapNotNull { fromJson(it) }
    }
}

/** `agent.sync.dismissPending` / `agent.sync.acceptPending`（无补填值）的 id 参数。 */
data class SyncPendingIdParams(val id: String) {
    fun toJson(): JsonValue = jsonObject("id" to id)
}

/** `agent.sync.acceptPending` 参数：[values] = 补填的凭据字段；[action] 见 [SyncAcceptAction]。 */
data class SyncAcceptPendingParams(
    val id: String,
    val values: Map<String, JsonValue> = emptyMap(),
    val action: SyncAcceptAction? = null,
) {
    fun toJson(): JsonValue = jsonObjectOmitNulls("id" to id, "values" to values, "action" to action?.wire)
}

/** 「补填」表单：缺失字段名 → 控件 / 文案 / 提交值。字段名按忽略下划线与大小写归一（线上 camelCase，设计稿 snake_case）。 */
object SyncPendingFields {
    enum class Control { Text, Secret, Multiline, Headers }

    private fun norm(field: String): String = field.replace("_", "").lowercase()

    fun control(field: String): Control = when (norm(field)) {
        "signsecret" -> Control.Secret
        "cookies", "providerconfig" -> Control.Multiline
        "headers" -> Control.Headers
        else -> Control.Text
    }

    /** 复用现有字段文案；没有现成文案的字段返回 null（UI 显示 [fallbackLabel]）。[memberKey] 区分订阅地址与端点地址。 */
    fun labelKey(memberKey: String, field: String): String? = when (norm(field)) {
        "url" -> if (memberKey.startsWith("webhooks.")) "webhookFieldUrl" else "rssUrlLabel"
        "cookies" -> "rssCookiesLabel"
        "proxyurl" -> "rssProxyLabel"
        "headers" -> "webhookFieldHeaders"
        "signsecret" -> "webhookFieldSign"
        else -> null
    }

    /** 没有现成文案的字段（新主机新增）的可读名：`apiToken` → `Api token`。 */
    fun fallbackLabel(field: String): String = SyncScopeRules.humanize(field).ifEmpty { field }

    /**
     * 补填被拒（`syncInvalidHeaders`，线上 `field` 恒为 `headers`）时对应的表单字段；UniFFI 不透传 `RpcErrorData.field`，
     * 所以按 reason 在 [missing] 里找请求头字段。其他原因没有可定位的字段。
     */
    fun errorField(reason: String?, missing: List<String>): String? =
        if (reason == "syncInvalidHeaders") missing.firstOrNull { control(it) == Control.Headers } else null

    /** 表单文本 → `acceptPending.values` 的值：请求头按行 `名称: 值` 解析成对象，其余为去首尾空白的字符串。 */
    fun value(field: String, text: String): JsonValue =
        if (control(field) == Control.Headers) JsonValue.Obj(parseHeaders(text)) else JsonValue.Str(text.trim())

    /** 空白文本 / 请求头解析不出任何一行都算「没填」。 */
    fun isFilled(field: String, text: String): Boolean =
        if (control(field) == Control.Headers) parseHeaders(text).isNotEmpty() else text.isNotBlank()

    fun parseHeaders(text: String): Map<String, JsonValue> {
        val out = LinkedHashMap<String, JsonValue>()
        for (line in text.lineSequence()) {
            val colon = line.indexOf(':')
            if (colon <= 0) continue
            val name = line.substring(0, colon).trim()
            if (name.isEmpty()) continue
            out[name] = JsonValue.Str(line.substring(colon + 1).trim())
        }
        return out
    }
}

// ───────────────────────────── 覆盖 / 恢复 / 变更记录 ─────────────────────────────

/** `agent.sync.overwriteCloud` / `restoreFromCloud` 参数：`dryRun` 只返回清单，确认后再以 `false` 执行。 */
data class SyncBulkParams(val dryRun: Boolean) {
    fun toJson(): JsonValue = jsonObject("dryRun" to dryRun)
}

/** 清单项动作：推送本机值 / 写入云端值 / 删除。新主机新增的动作读作 [Unknown]：只列出，不冒充已知动作。 */
enum class SyncBulkChangeAction(val wire: String) {
    Upload("upload"), Apply("apply"), Delete("delete"), Unknown("unknown");

    companion object {
        fun fromWire(wire: String?): SyncBulkChangeAction = entries.firstOrNull { it.wire == wire } ?: Unknown
    }
}

data class SyncBulkChange(val key: String, val label: String, val action: SyncBulkChangeAction)

/** `SyncBulkPlanDto`：覆盖 / 恢复的变更清单（`dryRun`）或执行结果（[applied]）。 */
data class SyncBulkPlan(val changes: List<SyncBulkChange>, val applied: Boolean) {
    companion object {
        fun fromJson(v: JsonValue?): SyncBulkPlan = SyncBulkPlan(
            changes = v.list("changes").mapNotNull { c ->
                val key = c.strOrNull("key") ?: return@mapNotNull null
                SyncBulkChange(key, c.str("label", key), SyncBulkChangeAction.fromWire(c.strOrNull("action")))
            },
            applied = v.bool("applied"),
        )
    }
}

/** 变更记录的变更种类。新主机新增的种类读作 [Unknown]。 */
enum class SyncHistoryChange(val wire: String) {
    Changed("changed"), Added("added"), Removed("removed"), Unknown("unknown");

    companion object {
        fun fromWire(wire: String?): SyncHistoryChange = entries.firstOrNull { it.wire == wire } ?: Unknown
    }
}

/** `SyncHistoryEntryDto`：应用到本机的一条云端变更（不含值）。 */
data class SyncHistoryEntry(
    val id: String,
    val key: String,
    val label: String,
    val change: SyncHistoryChange,
    val deviceName: String?,
    val atUnixMs: Long,
    val revertible: Boolean,
) {
    companion object {
        fun fromJson(v: JsonValue?): SyncHistoryEntry? {
            if (v !is JsonValue.Obj) return null
            val id = v.strOrNull("id") ?: return null
            val key = v.str("key")
            return SyncHistoryEntry(
                id = id,
                key = key,
                label = v.str("label", key),
                change = SyncHistoryChange.fromWire(v.strOrNull("change")),
                deviceName = v.strOrNull("deviceName"),
                atUnixMs = v.long("atUnixMs"),
                revertible = v.bool("revertible"),
            )
        }

        fun listFromJson(v: JsonValue?): List<SyncHistoryEntry> = (v.arrayOrNull ?: emptyList()).mapNotNull { fromJson(it) }
    }
}

/** `agent.sync.revert` 参数：撤销一条变更记录（恢复变更前的本机值并推送）。 */
data class SyncHistoryRevertParams(val id: String) {
    fun toJson(): JsonValue = jsonObject("id" to id)
}

// ───────────────────────────── 集合成员键 ─────────────────────────────

/**
 * 集合成员的同步键（镜像 `native/protocol/src/sync_collections.rs` 的 `member_key` / `collection_scope_of`，
 * 同 Web `syncMember.ts`）：`<范围键>.<sha256(成员 id) 前 24 位小写十六进制>`。
 * 成员 id（订阅 id / 端点 id）含 `@` / `-` 等不满足云端键名规则的字符，所以键段取哈希。
 * 订阅 / 端点页用它把本机成员对上范围树里的成员项与待补填草稿。
 */
object SyncMemberKey {
    const val RSS_SOURCES_SCOPE = "rss.sources"
    const val WEBHOOK_ENDPOINTS_SCOPE = "webhooks.endpoints"
    const val PLUGINS_SCOPE = "plugins.installed"
    const val PLUGIN_SETTINGS_SCOPE = "plugins.settings"

    /** 全部集合范围键。 */
    val scopes: List<String> = listOf(RSS_SOURCES_SCOPE, WEBHOOK_ENDPOINTS_SCOPE, PLUGINS_SCOPE, PLUGIN_SETTINGS_SCOPE)

    /** 成员键段长度（十六进制字符数）。 */
    const val SEGMENT_LEN = 24

    /** 集合成员 id -> 同步键。 */
    fun key(scope: String, id: String): String {
        val digest = MessageDigest.getInstance("SHA-256").digest(id.toByteArray(Charsets.UTF_8))
        val hex = StringBuilder(digest.size * 2)
        for (b in digest) {
            val v = b.toInt() and 0xff
            hex.append(HEX[v ushr 4]).append(HEX[v and 0x0f])
        }
        return "$scope.${hex.substring(0, SEGMENT_LEN)}"
    }

    /** 成员键所属的集合范围键；不是集合成员键时为 null。 */
    fun scopeOf(key: String): String? = scopes.firstOrNull { scope ->
        key.startsWith("$scope.") && key.length == scope.length + 1 + SEGMENT_LEN &&
            key.substring(scope.length + 1).all { it in '0'..'9' || it in 'a'..'f' }
    }

    /** [memberKey] 是 [id] 在 [scope] 下的成员键。 */
    fun matches(memberKey: String, scope: String, id: String): Boolean = memberKey == key(scope, id)

    private const val HEX = "0123456789abcdef"
}
