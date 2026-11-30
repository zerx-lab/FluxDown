package com.fluxdown.app.feature.settings

import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.fluxdown.app.R
import com.fluxdown.app.feature.settings.account.OptimisticValues
import com.fluxdown.app.feature.settings.account.SyncScopeModel
import com.fluxdown.app.feature.settings.account.rememberAccountEnv
import com.fluxdown.app.feature.settings.account.showSyncPreferDialog
import com.fluxdown.app.i18n.str
import com.fluxdown.app.shell.LocalAppContainer
import com.fluxdown.app.shell.hostState
import com.fluxdown.core.protocol.AccountErrorContext
import com.fluxdown.core.protocol.AgentSessionDto
import com.fluxdown.core.protocol.HostCapability
import com.fluxdown.core.protocol.HostSection
import com.fluxdown.core.protocol.Json
import com.fluxdown.core.protocol.SettingsCatalog
import com.fluxdown.core.protocol.SyncLocalOnlyParams
import com.fluxdown.core.protocol.SyncPrefer
import com.fluxdown.core.protocol.SyncStatusDto
import com.fluxdown.core.protocol.has
import com.fluxdown.fluxui.controls.CloudMark
import com.fluxdown.fluxui.overlay.FluxToastKind
import com.fluxdown.fluxui.overlay.LocalFluxOverlays
import com.fluxdown.fluxui.theme.FluxTheme
import kotlinx.coroutines.launch

/*
 * 设置行的云同步标记（云同步 v2 §6）：登录且同步开启时，绑定同步目录键的行在标题后显示云标——
 * 已同步 / 仅本机；点按切换本机专属（恢复同步时先问以哪一侧为准，同同步页）。
 * 不在同步目录里的行（[SettingsCatalog.syncKey] 为 null）没有云标；未登录 / 同步关闭 / 主机没有 `agent.sync` 时一律不显示。
 */

@Stable
internal class SyncRowMarks(
    private val active: Boolean,
    /** 主机支持 `agent.sync.scope`（认得第 2 代同步键）；旧主机上第 2 代键的行没有云标。 */
    private val scopeAvailable: Boolean,
    /** 本设备有效不参与同步的同步键（`SyncStatusDto.localOnlyKeys`）。 */
    private val localOnly: Set<String>,
    /** 可点按切换（主机断线时只显示）。 */
    private val interactive: Boolean,
    private val optimistic: OptimisticValues<String, Boolean>,
    private val textOn: String,
    private val textOff: String,
    private val onToggle: (syncKey: String, wantSynced: Boolean) -> Unit,
) {
    /** UI 键（daemon 存储键或偏好键）的云标；没有同步键、同步未生效或主机不认该代次的键为 null。 */
    fun mark(key: String): CloudMark? {
        if (!active) return null
        val syncKey = SettingsCatalog.syncKey(key) ?: return null
        if (!scopeAvailable && SettingsCatalog.isGeneration2(syncKey)) return null
        val synced = optimistic.value(syncKey, syncKey !in localOnly)
        return CloudMark(
            synced = synced,
            description = if (synced) textOn else textOff,
            onToggle = if (interactive && !optimistic.isPending(syncKey)) ({ onToggle(syncKey, !synced) }) else null,
        )
    }
}

@Composable
internal fun rememberSyncRowMarks(): SyncRowMarks {
    val host = hostState()
    val env = rememberAccountEnv()
    val overlays = LocalFluxOverlays.current
    val haptics = FluxTheme.haptics
    val scope = rememberCoroutineScope()
    val hostRef by LocalAppContainer.current.host.collectAsStateWithLifecycle()

    val sessionRaw by remember { derivedStateOf { host.value.sections[HostSection.agentSession] } }
    val syncRaw by remember { derivedStateOf { host.value.sections[HostSection.agentSync] } }
    val hasSync by remember { derivedStateOf { host.value.has(HostCapability.agentSync) } }
    val readOnly by remember { derivedStateOf { host.value.isReadOnly } }
    val signedIn = remember(sessionRaw) { AgentSessionDto.fromJson(Json.parseOrNull(sessionRaw)) != null }
    val sync = remember(syncRaw) { SyncStatusDto.fromJson(Json.parseOrNull(syncRaw)) }
    val localOnly = remember(sync.localOnlyKeys) { sync.localOnlyKeys.toHashSet() }

    val optimistic = remember { OptimisticValues<String, Boolean>() }
    /** 已发出、等待状态推送确认的开关（同步键 → 期望的「同步」值）。 */
    val awaiting = remember { HashMap<String, Boolean>() }
    LaunchedEffect(localOnly) {
        val confirmed = awaiting.filter { (key, wantSynced) -> (key !in localOnly) == wantSynced }.keys.toList()
        confirmed.forEach {
            optimistic.settle(it)
            awaiting.remove(it)
        }
    }

    val textOn = str(R.string.syncRowToggleOn)
    val textOff = str(R.string.syncRowToggleOff)
    val active = hasSync && signedIn && sync.enabled

    // 第 2 代同步键只有支持 `agent.sync.scope` 的新主机认得：先确认范围树可用，再给这些行显示云标。
    val model = remember(env) { SyncScopeModel(env, scope, haptics, overlays) }
    LaunchedEffect(hostRef.id) { model.reset() }
    LaunchedEffect(hostRef.id, active, readOnly, sync.revision, sync.localOnlyKeys) {
        if (active) {
            if (!readOnly) model.load()
        } else {
            model.reset()
        }
    }
    val scopeAvailable = model.tree != null
    return remember(active, scopeAvailable, localOnly, !readOnly, textOn, textOff, env, overlays, haptics) {
        fun commit(syncKey: String, wantSynced: Boolean, prefer: SyncPrefer?) {
            awaiting[syncKey] = wantSynced
            scope.launch {
                val failure = optimistic.commit(syncKey, wantSynced) {
                    env.api().syncSetLocalOnly(SyncLocalOnlyParams(listOf(syncKey), !wantSynced, prefer))
                }
                if (failure != null) {
                    awaiting.remove(syncKey)
                    overlays.toast(env.error(failure, AccountErrorContext.Sync), FluxToastKind.Error)
                    haptics.reject()
                }
            }
        }
        SyncRowMarks(active, scopeAvailable, localOnly, !readOnly, optimistic, textOn, textOff) { syncKey, wantSynced ->
            if (wantSynced) {
                showSyncPreferDialog(overlays, env) { prefer -> commit(syncKey, true, prefer) }
            } else {
                commit(syncKey, false, null)
            }
        }
    }
}
