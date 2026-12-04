package com.fluxdown.app.feature.settings.account

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import com.fluxdown.app.R
import com.fluxdown.core.host.HostException
import com.fluxdown.core.protocol.AccountErrorContext
import com.fluxdown.core.protocol.SyncBulkPlan
import com.fluxdown.core.protocol.SyncLocalOnlyParams
import com.fluxdown.core.protocol.SyncPending
import com.fluxdown.core.protocol.SyncPrefer
import com.fluxdown.core.protocol.SyncScope
import com.fluxdown.core.protocol.SyncScopeGroup
import com.fluxdown.core.protocol.SyncScopeItem
import com.fluxdown.core.protocol.SyncScopeRules
import com.fluxdown.fluxui.icons.FluxIcons
import com.fluxdown.fluxui.overlay.FluxDialogButton
import com.fluxdown.fluxui.overlay.FluxDialogButtonStyle
import com.fluxdown.fluxui.overlay.FluxDialogSpec
import com.fluxdown.fluxui.overlay.FluxOverlayState
import com.fluxdown.fluxui.theme.FluxHaptics
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.launch

/*
 * 同步范围 v2 的页面状态与动作（`agent.sync.scope` 范围树、集合策略、待处理、覆盖 / 恢复、变更记录）。
 * 范围树只在主机支持 `agent.sync.scope` 时存在；旧主机（method-not-found → `Unsupported`）整页回退内置分组表
 * 与 `setLocalOnly`（设计 §2.8），此时本类的写动作不会被界面触发。
 */

internal enum class SyncBulkKind { Overwrite, Restore }

/** 集合策略开关（`SyncCollectionPolicy` 的四个字段）。 */
internal enum class SyncPolicyField { Incoming, Deletes, RssAutoDownload, Credentials }

/** 同步页 / 集合页上的 Sheet；`Fill` / `Bulk` 带自己的载荷。 */
internal sealed interface SyncSheet {
    data object Pending : SyncSheet

    data object History : SyncSheet

    data class Bulk(val kind: SyncBulkKind, val plan: SyncBulkPlan) : SyncSheet

    /** [fromList]：从待处理列表进入（完成 / 返回回到列表）；集合页的草稿行直接进入，完成 / 返回即关闭。 */
    data class Fill(val pending: SyncPending, val fromList: Boolean = true) : SyncSheet
}

/** 一次打开 = 一个路由实例（[id] 唯一）：每次打开都是全新的表单状态。 */
internal class SyncRoute(val id: Long, val sheet: SyncSheet)

internal fun syncGroupKey(group: SyncScopeGroup): String = "group.${group.id}"

internal fun syncItemKey(item: SyncScopeItem): String = "item.${item.key}"

internal fun syncPolicyKey(collection: SyncScopeItem, field: SyncPolicyField): String = "policy.${collection.key}.${field.name}"

internal class SyncScopeModel(
    private val env: AccountEnv,
    private val scope: CoroutineScope,
    private val haptics: FluxHaptics,
    private val overlays: FluxOverlayState,
) {
    /** 当前主机的同步范围树；旧主机 / 尚未取到为 null。 */
    var tree by mutableStateOf<SyncScope?>(null)
        private set

    /** 主机没有 `agent.sync.scope`：整页回退内置分组表与 `setLocalOnly` 旧语义。 */
    var legacy by mutableStateOf(false)
        private set

    /** 首次读取范围树失败（非旧主机）：页面给出重试入口，不降级为内置分组表。 */
    var loadError by mutableStateOf<String?>(null)
        private set

    /** 待处理项（`agent.sync.pending`）：订阅 / Webhook 页据此显示待补填草稿；旧主机视为没有。 */
    var pending by mutableStateOf<List<SyncPending>>(emptyList())
        private set

    /** 本主机的范围树请求已有结果（成功 / 旧主机 / 失败）；此前页面不渲染分组，避免旧表 → 新树的闪跳。 */
    var attempted by mutableStateOf(false)
        private set

    /** 开关 / 动作失败文案。 */
    var error by mutableStateOf<String?>(null)
        private set

    var route by mutableStateOf<SyncRoute?>(null)
        private set

    /** 覆盖 / 恢复的 `dryRun` 正在进行。 */
    var planning by mutableStateOf<SyncBulkKind?>(null)
        private set

    /** 开关的乐观值：键见 [syncGroupKey] / [syncItemKey] / [syncPolicyKey]；范围树到达即放手。 */
    val optimistic = OptimisticValues<String, Boolean>()

    /** 切换主机 / 每次写动作自增：落后于它的范围树结果作废（之后总有一次更新的读取）。 */
    private var epoch = 0

    /** 只在 [reset]（切换主机 / 同步关闭）自增：跨主机的异步结果（覆盖 / 恢复清单）凭它作废。 */
    private var hostEpoch = 0
    private var nextRouteId = 0L

    /** 切换主机 / 同步关闭：清空一切旧主机的数据与路由。 */
    fun reset() {
        epoch++
        hostEpoch++
        tree = null
        legacy = false
        loadError = null
        attempted = false
        error = null
        route = null
        planning = null
        pending = emptyList()
    }

    /** 读取范围树。不抛 [HostException]：旧主机 → [legacy]；其他失败保留已有树，没有树时进入 [loadError]。 */
    suspend fun load() {
        val mark = epoch
        val value = try {
            env.api().syncScope()
        } catch (e: HostException) {
            if (mark == epoch) {
                if (SyncScopeRules.isScopeUnavailable(e)) {
                    tree = null
                    legacy = true
                    loadError = null
                } else if (tree == null) {
                    loadError = env.error(e, AccountErrorContext.Sync)
                }
                attempted = true
            }
            return
        }
        if (mark != epoch) return
        tree = value
        legacy = false
        loadError = null
        attempted = true
        settle(value)
    }

    /** 读取待处理项。不抛 [HostException]：旧主机 → 空；其他失败保留已有列表。 */
    suspend fun loadPending() {
        val mark = epoch
        try {
            val list = env.api().syncPending()
            if (mark == epoch) pending = list
        } catch (e: HostException) {
            if (mark == epoch && SyncScopeRules.isScopeUnavailable(e)) pending = emptyList()
        }
    }

    private fun settle(tree: SyncScope) {
        tree.groups.forEach { group ->
            optimistic.settle(syncGroupKey(group))
            group.items.forEach(::settleItem)
        }
    }

    private fun settleItem(item: SyncScopeItem) {
        optimistic.settle(syncItemKey(item))
        SyncPolicyField.entries.forEach { optimistic.settle(syncPolicyKey(item, it)) }
        item.children.forEach(::settleItem)
    }

    // ── 开关 ──

    /** 分组开关：切到「同步」时先让用户选以哪一侧为准；切为本设备专属直接发送。 */
    fun toggleGroup(group: SyncScopeGroup) {
        val key = syncGroupKey(group)
        if (group.enablesSync) {
            askPrefer { prefer -> applyToggle(key, group.toggleParams(prefer)) }
        } else {
            applyToggle(key, group.toggleParams(null))
        }
    }

    /** 集合 / 成员开关：同分组开关的取向规则。 */
    fun toggleItem(item: SyncScopeItem) {
        val key = syncItemKey(item)
        if (item.synced) {
            applyToggle(key, item.toggleParams(null))
        } else {
            askPrefer { prefer -> applyToggle(key, item.toggleParams(prefer)) }
        }
    }

    /** 策略开关：[SyncPolicyField.Credentials] 由关到开先弹风险确认，确认后才发送；其余 / 关闭直接发送。 */
    fun setPolicy(collection: SyncScopeItem, field: SyncPolicyField, value: Boolean) {
        if (field == SyncPolicyField.Credentials && value) {
            showSyncCredentialsConfirm(overlays, env) { applyPolicy(collection, field, true) }
        } else {
            applyPolicy(collection, field, value)
        }
    }

    private fun applyPolicy(collection: SyncScopeItem, field: SyncPolicyField, value: Boolean) {
        val params = when (field) {
            SyncPolicyField.Incoming -> SyncScopeRules.policyParams(collection, incomingAsk = value)
            SyncPolicyField.Deletes -> SyncScopeRules.policyParams(collection, deletesKeep = value)
            SyncPolicyField.RssAutoDownload -> SyncScopeRules.policyParams(collection, rssAutoDownload = value)
            SyncPolicyField.Credentials -> SyncScopeRules.policyParams(collection, syncCredentials = value)
        }
        mutate(syncPolicyKey(collection, field), value) { env.api().syncSetCollectionPolicy(params) }
    }

    private fun applyToggle(optimisticKey: String, params: SyncLocalOnlyParams) {
        if (params.keys.isEmpty()) return
        mutate(optimisticKey, !params.localOnly) { env.api().syncSetLocalOnly(params) }
    }

    private fun mutate(optimisticKey: String, value: Boolean, work: suspend () -> Unit) {
        error = null
        epoch++
        scope.launch {
            val failure = optimistic.commit(optimisticKey, value) {
                work()
                load()
            }
            if (failure != null) {
                error = env.error(failure, AccountErrorContext.Sync)
                haptics.reject()
            }
        }
    }

    /** 「哪一侧为准」选择：见 [showSyncPreferDialog]。 */
    private fun askPrefer(onChoose: (SyncPrefer) -> Unit) = showSyncPreferDialog(overlays, env, onChoose)

    // ── Sheet 路由 ──

    fun open(sheet: SyncSheet) {
        route = SyncRoute(++nextRouteId, sheet)
    }

    fun close(target: SyncRoute) {
        if (route === target) route = null
    }

    /** 补填 Sheet 取消 / 完成后回到待处理列表。 */
    fun backToPending(from: SyncRoute) {
        if (route === from) open(SyncSheet.Pending)
    }

    // ── 覆盖 / 恢复 ──

    /** 先 `dryRun` 取清单，再打开确认 Sheet；执行见 [execute]。`dryRun` 期间切换主机：清单属于旧主机，丢弃。 */
    fun planBulk(kind: SyncBulkKind) {
        if (planning != null) return
        val host = hostEpoch
        planning = kind
        error = null
        scope.launch {
            try {
                val api = env.api()
                val plan = when (kind) {
                    SyncBulkKind.Overwrite -> api.syncOverwriteCloud(true)
                    SyncBulkKind.Restore -> api.syncRestoreFromCloud(true)
                }
                if (host == hostEpoch) open(SyncSheet.Bulk(kind, plan))
            } catch (e: HostException) {
                if (host == hostEpoch) {
                    error = env.error(e, AccountErrorContext.Sync)
                    haptics.reject()
                }
            } finally {
                if (host == hostEpoch) planning = null
            }
        }
    }

    // ── Sheet 调用（结果与错误由 Sheet 自己展示） ──

    /** 在当前主机会话上执行一次写调用，随后刷新范围树与待处理项。 @return 失败时的异常；成功为 null。 */
    suspend fun execute(work: suspend AccountApi.() -> Unit): HostException? {
        epoch++
        return try {
            env.api().work()
            load()
            loadPending()
            null
        } catch (e: HostException) {
            e
        }
    }

    /** 以确认过的清单执行覆盖 / 恢复（`dryRun = false`）。 */
    suspend fun applyBulk(kind: SyncBulkKind): HostException? = execute {
        when (kind) {
            SyncBulkKind.Overwrite -> syncOverwriteCloud(false)
            SyncBulkKind.Restore -> syncRestoreFromCloud(false)
        }
    }

    fun messageOf(e: HostException): String = env.error(e, AccountErrorContext.Sync)

    /** 范围树读取失败后的重试入口。 */
    fun retryLoad() {
        loadError = null
        scope.launch { load() }
    }
}

/**
 * 「哪一侧为准」选择：取消 / 用本机 / 用云端。客户端读不到云端值，所以每次恢复同步都问
 * （同步页的分组 / 集合 / 成员开关与设置行云标共用）。
 */
internal fun showSyncPreferDialog(overlays: FluxOverlayState, env: AccountEnv, onChoose: (SyncPrefer) -> Unit) {
    overlays.showDialog(
        FluxDialogSpec(
            title = env.text(R.string.syncPreferTitle),
            message = env.text(R.string.syncPreferDesc),
            icon = FluxIcons.CloudSync,
            stacked = true,
            buttons = listOf(
                FluxDialogButton(env.text(R.string.cancel)),
                FluxDialogButton(env.text(R.string.syncPreferLocal)) { onChoose(SyncPrefer.Local) },
                FluxDialogButton(env.text(R.string.syncPreferCloud), FluxDialogButtonStyle.Primary) { onChoose(SyncPrefer.Cloud) },
            ),
        ),
    )
}

/** 开启「同时同步凭据」前的风险确认：取消不发送任何请求。 */
internal fun showSyncCredentialsConfirm(overlays: FluxOverlayState, env: AccountEnv, onConfirm: () -> Unit) {
    overlays.showDialog(
        FluxDialogSpec(
            title = env.text(R.string.syncCredentialsConfirmTitle),
            message = env.text(R.string.syncCredentialsConfirmBody),
            icon = FluxIcons.CloudSync,
            buttons = listOf(
                FluxDialogButton(env.text(R.string.cancel)),
                FluxDialogButton(env.text(R.string.syncCredentialsConfirmAction), FluxDialogButtonStyle.Destructive) { onConfirm() },
            ),
        ),
    )
}
