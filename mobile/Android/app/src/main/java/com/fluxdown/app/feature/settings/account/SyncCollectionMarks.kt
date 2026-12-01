package com.fluxdown.app.feature.settings.account

import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.fluxdown.app.R
import com.fluxdown.app.i18n.str
import com.fluxdown.app.shell.LocalAppContainer
import com.fluxdown.app.shell.hostState
import com.fluxdown.core.protocol.AgentSessionDto
import com.fluxdown.core.protocol.HostCapability
import com.fluxdown.core.protocol.HostSection
import com.fluxdown.core.protocol.Json
import com.fluxdown.core.protocol.SyncMemberKey
import com.fluxdown.core.protocol.SyncPending
import com.fluxdown.core.protocol.SyncPendingKind
import com.fluxdown.core.protocol.SyncScopeItemState
import com.fluxdown.core.protocol.SyncStatusDto
import com.fluxdown.core.protocol.has
import com.fluxdown.fluxui.controls.ButtonSize
import com.fluxdown.fluxui.controls.ButtonVariant
import com.fluxdown.fluxui.controls.FluxButton
import com.fluxdown.fluxui.controls.FluxListRow
import com.fluxdown.fluxui.controls.FluxTag
import com.fluxdown.fluxui.controls.GlassSection
import com.fluxdown.fluxui.controls.Tone
import com.fluxdown.fluxui.icons.FluxIcons
import com.fluxdown.fluxui.overlay.LocalFluxOverlays
import com.fluxdown.fluxui.theme.FluxTheme

/*
 * 集合页（订阅 / Webhook）上的同步标记（云同步 v2 §6）：
 * - 成员徽标：本机成员在范围树里是已同步成员时显示「已同步」，说明里带最近写入它的设备；
 * - 待补填草稿：别的设备同步来、缺本机凭据的成员以占位行出现（名称 + 提示 + 补填按钮），补填走同步页同一张补填表单（`agent.sync.acceptPending`）。
 * 登录且同步开启才生效；旧主机（没有范围树 / 待处理）没有徽标也没有草稿。
 */

/** 成员的同步徽标；[device] = 最近写入该成员的设备（可能未知）。 */
internal class SyncMemberBadge(val device: String?)

@Stable
internal class SyncCollectionMarks(
    private val model: SyncScopeModel,
    /** 集合范围键：[SyncMemberKey.RSS_SOURCES_SCOPE] / [SyncMemberKey.WEBHOOK_ENDPOINTS_SCOPE]。 */
    private val collection: String,
    private val active: Boolean,
    val readOnly: Boolean,
) {
    /** 本机成员（订阅 id / 端点 id）的徽标；没有同步或同步未生效为 null。 */
    fun badge(id: String): SyncMemberBadge? {
        if (!active) return null
        val item = model.tree?.find(SyncMemberKey.key(collection, id)) ?: return null
        val syncing = item.synced && (item.state == SyncScopeItemState.Synced || item.state == SyncScopeItemState.Dirty)
        return if (syncing) SyncMemberBadge(item.lastDevice) else null
    }

    /** 本集合的待补填草稿（缺本机凭据、本机还没有的成员）。 */
    val drafts: List<SyncPending>
        get() = if (active) {
            model.pending.filter { it.kind == SyncPendingKind.Credentials && SyncMemberKey.scopeOf(it.key) == collection }
        } else {
            emptyList()
        }

    /** 打开补填表单；完成 / 取消直接回到集合页。 */
    fun fill(draft: SyncPending) = model.open(SyncSheet.Fill(draft, fromList = false))

    /** 补填表单宿主（页面末尾挂载一次）。 */
    @Composable
    fun Sheets() = SyncScopeSheetHost(model, readOnly)
}

/** 绑定当前主机的同步状态；范围树与待处理项随状态推送刷新（同同步页）。 */
@Composable
internal fun rememberSyncCollectionMarks(collection: String): SyncCollectionMarks {
    val container = LocalAppContainer.current
    val host = hostState()
    val hostRef by container.host.collectAsStateWithLifecycle()
    val env = rememberAccountEnv()
    val scope = rememberCoroutineScope()
    val overlays = LocalFluxOverlays.current
    val haptics = FluxTheme.haptics

    val sessionRaw by remember { derivedStateOf { host.value.sections[HostSection.agentSession] } }
    val syncRaw by remember { derivedStateOf { host.value.sections[HostSection.agentSync] } }
    val hasSync by remember { derivedStateOf { host.value.has(HostCapability.agentSync) } }
    val readOnly by remember { derivedStateOf { host.value.isReadOnly } }
    val signedIn = remember(sessionRaw) { AgentSessionDto.fromJson(Json.parseOrNull(sessionRaw)) != null }
    val sync = remember(syncRaw) { SyncStatusDto.fromJson(Json.parseOrNull(syncRaw)) }
    val active = hasSync && signedIn && sync.enabled

    val model = remember(env) { SyncScopeModel(env, scope, haptics, overlays) }
    // 切换主机：旧主机的范围树 / 草稿 / 路由一并清空。
    LaunchedEffect(hostRef.id) { model.reset() }
    LaunchedEffect(hostRef.id, active, readOnly, sync.revision, sync.pendingCount, sync.localOnlyKeys) {
        if (active) {
            if (!readOnly) {
                model.load()
                model.loadPending()
            }
        } else {
            model.reset()
        }
    }
    return remember(model, collection, active, readOnly) { SyncCollectionMarks(model, collection, active, readOnly) }
}

@Composable
internal fun syncBadgeDescription(badge: SyncMemberBadge): String {
    val synced = str(R.string.syncBadgeSynced)
    return badge.device?.let { synced + " · " + str(R.string.syncPendingFrom, "device" to it) } ?: synced
}

/** 「已同步」小标；无障碍说明带来源设备。 */
@Composable
internal fun SyncMemberTag(badge: SyncMemberBadge, modifier: Modifier = Modifier) {
    val description = syncBadgeDescription(badge)
    FluxTag(
        text = str(R.string.syncBadgeSynced),
        modifier = modifier.semantics(mergeDescendants = true) { contentDescription = description },
        icon = FluxIcons.Cloud,
    )
}

/** 待补填草稿区块；没有草稿时不占位。 */
@Composable
internal fun SyncDraftsSection(marks: SyncCollectionMarks, icon: ImageVector, modifier: Modifier = Modifier) {
    val drafts = marks.drafts
    if (drafts.isEmpty()) return
    GlassSection(modifier = modifier, title = accountKeyText(SyncPendingKind.Credentials.labelKey)) {
        drafts.forEach { draft ->
            row(hasIcon = true) {
                FluxListRow(
                    title = draft.label.ifBlank { draft.key },
                    subtitle = str(R.string.syncDraftRowHint),
                    icon = icon,
                    iconTone = Tone.Amber,
                    trailing = {
                        FluxButton(
                            text = str(R.string.syncPendingFill),
                            onClick = { marks.fill(draft) },
                            variant = ButtonVariant.Secondary,
                            size = ButtonSize.Xs,
                            enabled = !marks.readOnly,
                        )
                    },
                )
            }
        }
    }
}
