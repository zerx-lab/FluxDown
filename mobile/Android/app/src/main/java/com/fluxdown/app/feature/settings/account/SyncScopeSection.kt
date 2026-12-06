package com.fluxdown.app.feature.settings.account

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import com.fluxdown.app.R
import com.fluxdown.app.feature.settings.flowItem
import com.fluxdown.app.feature.settings.settingsFocus
import com.fluxdown.app.i18n.str
import com.fluxdown.core.protocol.SyncCollectionPolicy
import com.fluxdown.core.protocol.SyncDeletes
import com.fluxdown.core.protocol.SyncGroupState
import com.fluxdown.core.protocol.SyncIncoming
import com.fluxdown.core.protocol.SyncScopeGroup
import com.fluxdown.core.protocol.SyncScopeItem
import com.fluxdown.core.protocol.SyncScopeItemKind
import com.fluxdown.core.protocol.SyncScopeRules
import com.fluxdown.core.protocol.SyncStatusDto
import com.fluxdown.fluxui.controls.FluxActionRow
import com.fluxdown.fluxui.controls.FluxListRow
import com.fluxdown.fluxui.controls.FluxSwitchRow
import com.fluxdown.fluxui.controls.GlassSection
import com.fluxdown.fluxui.controls.GlassSectionScope
import com.fluxdown.fluxui.controls.Tone
import com.fluxdown.fluxui.icons.FluxIcons
import com.fluxdown.fluxui.material.FlowInGate

/*
 * 同步范围 v2 页面：渲染 `agent.sync.scope` 范围树（分组开关、集合 / 成员、集合策略）+ 待处理入口 + 变更记录 + 覆盖 / 恢复。
 * 旧主机（没有 `agent.sync.scope`）不走这里，由账户页渲染内置分组表（[SyncScopeModel.legacy]）。
 * 移动端没有插件功能：宿主把插件组报为 `unsupported` 时只显示原因，不给开关。
 */

private const val RSS_SOURCES_SCOPE = "rss.sources"

/** 追加范围树各区块；返回下一个可用的流入序号。[SyncScopeModel.tree] 为 null 时只在读取失败时给出重试入口。 */
internal fun LazyListScope.syncScopeSections(
    model: SyncScopeModel,
    sync: SyncStatusDto,
    readOnly: Boolean,
    gate: FlowInGate,
    firstIndex: Int,
): Int {
    var index = firstIndex
    val tree = model.tree
    if (tree == null) {
        val failure = model.loadError
        if (failure != null) {
            flowItem(index++, gate, "syncScopeLoadError") {
                GlassSection(title = str(R.string.syncScopeTitle)) {
                    custom(padded = true) { AccountErrorLabel(failure) }
                    row {
                        FluxActionRow(
                            title = str(R.string.accountDevicesRetry),
                            icon = FluxIcons.RefreshCw,
                            enabled = !readOnly,
                            onClick = model::retryLoad,
                        )
                    }
                }
            }
        }
        return index
    }

    // 不带集合的分组（含整组不支持 / 全是本版本不认识的项的分组）：一个区块，每组一个开关 / 原因行。
    // 集合分组按项种类判定（不看分组 id），新主机新增的集合分组同样渲染成员。
    val plain = tree.groups.filter { it.collections.isEmpty() }
    val collections = tree.groups.filter { it.collections.isNotEmpty() }

    if (sync.pendingCount > 0) {
        flowItem(index++, gate, "syncPending") {
            GlassSection {
                row(hasIcon = true) {
                    FluxListRow(
                        title = str(R.string.syncPendingTitle),
                        icon = FluxIcons.TriangleAlert,
                        iconTone = Tone.Amber,
                        value = sync.pendingCount.toString(),
                        chevron = true,
                        enabled = !readOnly,
                        onClick = { model.open(SyncSheet.Pending) },
                    )
                }
            }
        }
    }

    if (plain.isNotEmpty()) {
        flowItem(index++, gate, "syncScope") {
            GlassSection(title = str(R.string.syncScopeTitle), footer = str(R.string.syncScopeDesc)) {
                plain.forEachIndexed { i, group ->
                    row { ScopeGroupRow(model, group, readOnly, anchor = i == 0) }
                }
                model.error?.let { text -> custom(padded = true) { AccountErrorLabel(text) } }
            }
        }
    }

    collections.forEach { group ->
        flowItem(index++, gate, "syncGroup.${group.id}") {
            CollectionGroupSection(model, group, readOnly)
        }
    }

    flowItem(index++, gate, "syncTools") {
        GlassSection {
            row(hasIcon = true) {
                FluxListRow(
                    title = str(R.string.syncHistory),
                    icon = FluxIcons.History,
                    chevron = true,
                    enabled = !readOnly,
                    onClick = { model.open(SyncSheet.History) },
                )
            }
            row(hasIcon = true) {
                FluxActionRow(
                    title = str(R.string.syncOverwriteCloud),
                    icon = FluxIcons.Upload,
                    loading = model.planning == SyncBulkKind.Overwrite,
                    enabled = !readOnly && model.planning == null,
                    onClick = { model.planBulk(SyncBulkKind.Overwrite) },
                )
            }
            row(hasIcon = true) {
                FluxActionRow(
                    title = str(R.string.syncRestoreFromCloud),
                    icon = FluxIcons.CloudDownload,
                    loading = model.planning == SyncBulkKind.Restore,
                    enabled = !readOnly && model.planning == null,
                    onClick = { model.planBulk(SyncBulkKind.Restore) },
                )
            }
            // 同一条错误只在页面上出现一次：有普通分组区块时在那里，否则在这里。
            if (plain.isEmpty()) model.error?.let { text -> custom(padded = true) { AccountErrorLabel(text) } }
        }
    }
    return index
}

/** 分组标题：已知分组用本地化文案，未知分组（新主机新增）用由 id 推导的可读名。 */
@Composable
private fun groupTitle(group: SyncScopeGroup): String =
    group.labelKey?.let { accountKeyText(it) } ?: group.fallbackLabel.ifBlank { accountKeyText("syncScopeOther") }

@Composable
private fun ScopeGroupRow(model: SyncScopeModel, group: SyncScopeGroup, readOnly: Boolean, anchor: Boolean) {
    val title = groupTitle(group)
    Box(if (anchor) Modifier.settingsFocus("account.syncScope") else Modifier) {
        if (group.toggleItems.isEmpty()) {
            // 整组不支持 / 无法同步 / 本版本不认识：只显示原因，不给开关。
            val reason = group.items.firstNotNullOfOrNull { it.statusKey } ?: "syncStateUnsupported"
            FluxListRow(title = title, subtitle = accountKeyText(reason), enabled = false)
        } else {
            val key = syncGroupKey(group)
            FluxSwitchRow(
                title = title,
                subtitle = group.statusKey?.let { accountKeyText(it) },
                checked = model.optimistic.value(key, group.state() == SyncGroupState.Sync),
                onCheckedChange = { model.toggleGroup(group) },
                enabled = !readOnly && !model.optimistic.isPending(key),
            )
        }
    }
}

/** 订阅 / Webhook / 插件及新主机新增的集合：集合开关 + 入站 / 删除策略 + 成员逐项开关。 */
@Composable
private fun CollectionGroupSection(model: SyncScopeModel, group: SyncScopeGroup, readOnly: Boolean) {
    val optimistic = model.optimistic
    val icon = groupIcon(group.id)
    GlassSection(title = groupTitle(group)) {
        // 集合分组里的非集合设置键（若有）仍由分组开关控制，不因为没有成员行而被隐藏。
        val settings = group.withoutCollections()
        if (settings.toggleItems.isNotEmpty()) row { ScopeGroupRow(model, settings, readOnly, anchor = false) }
        group.items.filter { it.kind == SyncScopeItemKind.Collection }.forEach { collection ->
            val key = syncItemKey(collection)
            row {
                val title = collectionTitle(group, collection)
                val status = collection.statusKey?.let { accountKeyText(it) }
                if (collection.togglable) {
                    FluxSwitchRow(
                        title = title,
                        subtitle = status,
                        checked = optimistic.value(key, collection.synced),
                        onCheckedChange = { model.toggleItem(collection) },
                        enabled = !readOnly && !optimistic.isPending(key),
                    )
                } else {
                    FluxListRow(title = title, subtitle = status, enabled = false)
                }
            }
            if (collection.togglable && optimistic.value(key, collection.synced)) {
                if (collection.supportsPolicy) {
                    val policy = collection.policy ?: SyncCollectionPolicy()
                    policyRow(model, collection, SyncPolicyField.Incoming, R.string.syncPolicyIncomingAsk, policy.incoming == SyncIncoming.Ask, readOnly)
                    policyRow(model, collection, SyncPolicyField.Deletes, R.string.syncPolicyDeletesKeep, policy.deletes == SyncDeletes.Keep, readOnly)
                    if (collection.key == RSS_SOURCES_SCOPE) {
                        policyRow(model, collection, SyncPolicyField.RssAutoDownload, R.string.syncPolicyRssAutoDownload, policy.rssAutoDownload, readOnly)
                    }
                    if (SyncScopeRules.supportsCredentials(collection.key)) {
                        policyRow(
                            model, collection, SyncPolicyField.Credentials, R.string.syncPolicyCredentials, policy.syncCredentials, readOnly,
                            subtitleRes = R.string.syncPolicyCredentialsDesc,
                        )
                    }
                }
                collection.children.forEach { member -> memberRow(model, member, icon, readOnly) }
            }
        }
    }
}

private fun GlassSectionScope.policyRow(
    model: SyncScopeModel,
    collection: SyncScopeItem,
    field: SyncPolicyField,
    titleRes: Int,
    checked: Boolean,
    readOnly: Boolean,
    subtitleRes: Int? = null,
) {
    val key = syncPolicyKey(collection, field)
    row {
        FluxSwitchRow(
            title = str(titleRes),
            subtitle = subtitleRes?.let { str(it) },
            checked = model.optimistic.value(key, checked),
            onCheckedChange = { model.setPolicy(collection, field, it) },
            enabled = !readOnly && !model.optimistic.isPending(key),
        )
    }
}

private fun GlassSectionScope.memberRow(model: SyncScopeModel, member: SyncScopeItem, icon: ImageVector, readOnly: Boolean) {
    val key = syncItemKey(member)
    row(hasIcon = true) {
        val status = member.statusKey?.let { accountKeyText(it) }
        if (member.togglable) {
            FluxSwitchRow(
                title = member.label.ifBlank { member.key },
                subtitle = status,
                icon = icon,
                checked = model.optimistic.value(key, member.synced),
                onCheckedChange = { model.toggleItem(member) },
                enabled = !readOnly && !model.optimistic.isPending(key),
            )
        } else {
            FluxListRow(title = member.label.ifBlank { member.key }, subtitle = status, icon = icon, enabled = false)
        }
    }
}

/**
 * 集合行标题：插件组有「安装」与「配置」两个集合，各用专属文案；订阅 / Webhook 等单集合分组沿用分组标题；
 * 新主机新增的多集合分组按集合键推导可读名。
 */
@Composable
private fun collectionTitle(group: SyncScopeGroup, collection: SyncScopeItem): String = when {
    collection.key == "plugins.installed" -> str(R.string.syncPluginSyncInstall)
    collection.key == "plugins.settings" -> str(R.string.syncPluginSyncSettings)
    group.items.count { it.kind == SyncScopeItemKind.Collection } > 1 -> SyncScopeRules.humanizeKey(collection.key)
    else -> groupTitle(group)
}

private fun groupIcon(groupId: String): ImageVector = when (groupId) {
    "rss" -> FluxIcons.Rss
    "webhooks" -> FluxIcons.Webhook
    else -> FluxIcons.Puzzle
}
