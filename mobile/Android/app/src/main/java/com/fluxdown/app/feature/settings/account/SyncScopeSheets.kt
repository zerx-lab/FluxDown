package com.fluxdown.app.feature.settings.account

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import com.fluxdown.app.R
import com.fluxdown.app.feature.settings.rememberLastNonNull
import com.fluxdown.app.i18n.str
import com.fluxdown.core.host.HostException
import com.fluxdown.core.protocol.SyncAcceptAction
import com.fluxdown.core.protocol.SyncAcceptPendingParams
import com.fluxdown.core.protocol.SyncBulkChange
import com.fluxdown.core.protocol.SyncBulkChangeAction
import com.fluxdown.core.protocol.SyncBulkPlan
import com.fluxdown.core.protocol.SyncHistoryChange
import com.fluxdown.core.protocol.SyncHistoryEntry
import com.fluxdown.core.protocol.SyncPending
import com.fluxdown.core.protocol.SyncPendingAction
import com.fluxdown.core.protocol.SyncPendingFields
import com.fluxdown.core.protocol.SyncPendingKind
import com.fluxdown.core.protocol.SyncRules
import com.fluxdown.fluxui.controls.ButtonSize
import com.fluxdown.fluxui.controls.ButtonVariant
import com.fluxdown.fluxui.controls.FluxButton
import com.fluxdown.fluxui.controls.FluxField
import com.fluxdown.fluxui.controls.FluxListRow
import com.fluxdown.fluxui.controls.FluxPasswordField
import com.fluxdown.fluxui.controls.FluxTag
import com.fluxdown.fluxui.controls.GlassSection
import com.fluxdown.fluxui.controls.Tone
import com.fluxdown.fluxui.feedback.FluxSpinner
import com.fluxdown.fluxui.overlay.FluxBanner
import com.fluxdown.fluxui.overlay.FluxBannerKind
import com.fluxdown.fluxui.overlay.FluxPortal
import com.fluxdown.fluxui.overlay.FluxSheet
import com.fluxdown.fluxui.overlay.FluxSheetHeader
import com.fluxdown.fluxui.theme.FluxText
import com.fluxdown.fluxui.theme.FluxTheme
import kotlinx.coroutines.launch

/* 同步范围 v2 的 Sheet：待处理列表、补填凭据、覆盖 / 恢复确认、变更记录（同 Web / GPUI 同步页）。 */

/** 同步页 Sheet 宿主：每次打开一个新路由（新表单状态），关闭后内容保留到退场动画结束。 */
@Composable
internal fun SyncScopeSheetHost(model: SyncScopeModel, readOnly: Boolean) {
    val shown = rememberLastNonNull(model.route) ?: return
    key(shown.id) {
        val visible = model.route === shown
        when (val sheet = shown.sheet) {
            SyncSheet.Pending -> PendingSheet(model, shown, visible, readOnly)
            SyncSheet.History -> HistorySheet(model, shown, visible, readOnly)
            is SyncSheet.Bulk -> BulkSheet(model, shown, visible, sheet.kind, sheet.plan, readOnly)
            is SyncSheet.Fill -> FillSheet(model, shown, visible, sheet, readOnly)
        }
    }
}

/** 只读列表型 Sheet 骨架：标题 + 关闭钮 + 可滚内容（没有主操作，动作在行内）。 */
@Composable
private fun SyncListSheet(
    visible: Boolean,
    title: String,
    onDismiss: () -> Unit,
    readOnly: Boolean,
    content: @Composable ColumnScope.() -> Unit,
) {
    FluxPortal {
        FluxSheet(
            visible = visible,
            onDismissRequest = onDismiss,
            title = title,
            header = { FluxSheetHeader(title = title, onClose = onDismiss) },
        ) {
            Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(14.dp)) {
                if (readOnly) FluxBanner(str(R.string.localServiceDisconnected), kind = FluxBannerKind.Warn, slim = true)
                content()
            }
        }
    }
}

@Composable
private fun SheetLoading() {
    Box(Modifier.fillMaxWidth().padding(vertical = 24.dp), contentAlignment = Alignment.Center) { FluxSpinner() }
}

// ───────────────────────────── 待处理 ─────────────────────────────

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun PendingSheet(model: SyncScopeModel, route: SyncRoute, visible: Boolean, readOnly: Boolean) {
    val env = rememberAccountEnv()
    val scope = rememberCoroutineScope()
    val haptics = FluxTheme.haptics
    var items by remember { mutableStateOf<List<SyncPending>?>(null) }
    var busyId by remember { mutableStateOf<String?>(null) }
    var errorText by remember { mutableStateOf<String?>(null) }

    suspend fun reload() {
        try {
            val list = env.api().syncPending()
            items = list
            // 已无待处理项（别的设备先处理了 / 状态计数落后）：直接收起。
            if (list.isEmpty()) model.close(route)
        } catch (e: HostException) {
            if (items == null) items = emptyList()
            errorText = model.messageOf(e)
        }
    }

    LaunchedEffect(Unit) { reload() }

    fun act(item: SyncPending, action: SyncPendingAction) {
        if (busyId != null) return
        if (action == SyncPendingAction.Fill) {
            model.open(SyncSheet.Fill(item))
            return
        }
        busyId = item.id
        errorText = null
        scope.launch {
            val failure = model.execute {
                val accept = action.accept
                when {
                    action == SyncPendingAction.Dismiss -> syncDismissPending(item.id)
                    accept != null -> syncAcceptPending(SyncAcceptPendingParams(item.id, action = accept))
                    else -> syncAcceptPending(SyncAcceptPendingParams(item.id))
                }
            }
            if (failure != null) {
                errorText = model.messageOf(failure)
                haptics.reject()
            } else {
                haptics.confirm()
                reload()
            }
            busyId = null
        }
    }

    SyncListSheet(visible, str(R.string.syncPendingTitle), onDismiss = { model.close(route) }, readOnly = readOnly) {
        val list = items
        if (list == null) {
            SheetLoading()
        } else {
            errorText?.let { AccountErrorLabel(it) }
            list.forEach { item ->
                GlassSection {
                    custom(padded = true) {
                        Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                            FluxTag(accountKeyText(item.kind.labelKey), tone = pendingTone(item.kind))
                            FluxText(item.label.ifBlank { item.key }, style = FluxTheme.type.bodyM, color = FluxTheme.colors.ink)
                            item.sourceDevice?.let { AccountHint(str(R.string.syncPendingFrom, "device" to it)) }
                            if (item.members.isNotEmpty()) AccountBody(item.members.joinToString(", "))
                            FlowRow(
                                Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                                verticalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                item.actions.forEach { action ->
                                    FluxButton(
                                        text = accountKeyText(action.labelKey),
                                        onClick = { act(item, action) },
                                        variant = if (action == item.actions.first()) ButtonVariant.Primary else ButtonVariant.Secondary,
                                        size = ButtonSize.Sm,
                                        enabled = !readOnly && (busyId == null || busyId == item.id),
                                        loading = busyId == item.id,
                                    )
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

private fun pendingTone(kind: SyncPendingKind): Tone = when (kind) {
    SyncPendingKind.Credentials -> Tone.Amber
    SyncPendingKind.Consent, SyncPendingKind.NeedsPlugin, SyncPendingKind.Unknown -> Tone.Neutral
    SyncPendingKind.Incoming -> Tone.Accent
    SyncPendingKind.BulkDelete -> Tone.Coral
}

// ───────────────────────────── 补填凭据 ─────────────────────────────

@Composable
private fun FillSheet(model: SyncScopeModel, route: SyncRoute, visible: Boolean, sheet: SyncSheet.Fill, readOnly: Boolean) {
    val pending = sheet.pending
    val scope = rememberCoroutineScope()
    val haptics = FluxTheme.haptics
    val texts = remember { mutableStateMapOf<String, String>() }
    var busy by remember { mutableStateOf(false) }
    var errorText by remember { mutableStateOf<String?>(null) }
    /** 被服务端指认有问题的表单字段（有则错误文案挂在该字段下，否则显示在表单底部）。 */
    var errorField by remember { mutableStateOf<String?>(null) }

    val filled = pending.missingFields.all { SyncPendingFields.isFilled(it, texts[it].orEmpty()) }
    var markingSafe by remember { mutableStateOf(false) }

    /** [action] = [SyncAcceptAction.UrlHasNoCredentials] 时同时声明订阅地址不含凭据（创建后随订阅上云）。 */
    fun submit(action: SyncAcceptAction? = null) {
        if (busy || !filled) return
        busy = true
        markingSafe = action != null
        errorText = null
        errorField = null
        scope.launch {
            val values = pending.missingFields.associateWith { SyncPendingFields.value(it, texts[it].orEmpty()) }
            val failure = model.execute { syncAcceptPending(SyncAcceptPendingParams(pending.id, values = values, action = action)) }
            if (failure != null) {
                errorText = model.messageOf(failure)
                errorField = SyncPendingFields.errorField(failure.reason, pending.missingFields)
                haptics.reject()
            } else {
                haptics.confirm()
                if (sheet.fromList) model.backToPending(route) else model.close(route)
            }
            busy = false
        }
    }

    AccountSheet(
        visible = visible,
        title = pending.label.ifBlank { pending.key },
        subtitle = listOfNotNull(
            accountKeyText(pending.kind.labelKey),
            pending.sourceDevice?.let { str(R.string.syncPendingFrom, "device" to it) },
        ).joinToString(" · "),
        onDismiss = { model.close(route) },
        confirmText = str(R.string.syncPendingFill),
        canConfirm = filled,
        onConfirm = { submit() },
        busy = busy,
        readOnly = readOnly,
        secondaryText = if (sheet.fromList) str(R.string.back) else null,
        onSecondary = if (sheet.fromList) ({ model.backToPending(route) }) else null,
    ) {
        pending.missingFields.forEach { field ->
            val label = SyncPendingFields.labelKey(pending.key, field)?.let { accountKeyText(it) }
                ?: SyncPendingFields.fallbackLabel(field)
            val text = texts[field].orEmpty()
            when (SyncPendingFields.control(field)) {
                SyncPendingFields.Control.Secret -> FluxPasswordField(
                    value = text,
                    onValueChange = { texts[field] = it },
                    label = label,
                    enabled = !busy,
                )
                SyncPendingFields.Control.Text -> FluxField(
                    value = text,
                    onValueChange = { texts[field] = it },
                    label = label,
                    mono = true,
                    enabled = !busy,
                    keyboardOptions = KeyboardOptions.Default,
                )
                SyncPendingFields.Control.Multiline -> FluxField(
                    value = text,
                    onValueChange = { texts[field] = it },
                    label = label,
                    mono = true,
                    singleLine = false,
                    rows = 3,
                    enabled = !busy,
                )
                SyncPendingFields.Control.Headers -> FluxField(
                    value = text,
                    onValueChange = {
                        texts[field] = it
                        if (errorField == field) {
                            errorField = null
                            errorText = null
                        }
                    },
                    label = label,
                    placeholder = "${str(R.string.webhookHeaderName)}: ${str(R.string.webhookHeaderValue)}",
                    error = errorText.takeIf { errorField == field },
                    mono = true,
                    singleLine = false,
                    rows = 3,
                    enabled = !busy,
                )
            }
        }
        if (pending.canMarkUrlSafe) {
            FluxButton(
                text = accountKeyText(SyncPendingAction.UrlNoCredentials.labelKey),
                onClick = { submit(SyncPendingAction.UrlNoCredentials.accept) },
                modifier = Modifier.fillMaxWidth(),
                variant = ButtonVariant.Secondary,
                enabled = filled && !busy && !readOnly,
                loading = busy && markingSafe,
            )
        }
        if (errorField == null) errorText?.let { AccountErrorLabel(it) }
    }
}

// ───────────────────────────── 覆盖 / 恢复确认 ─────────────────────────────

@Composable
private fun BulkSheet(model: SyncScopeModel, route: SyncRoute, visible: Boolean, kind: SyncBulkKind, plan: SyncBulkPlan, readOnly: Boolean) {
    val scope = rememberCoroutineScope()
    val haptics = FluxTheme.haptics
    var busy by remember { mutableStateOf(false) }
    var errorText by remember { mutableStateOf<String?>(null) }

    fun apply() {
        if (busy || plan.changes.isEmpty()) return
        busy = true
        errorText = null
        scope.launch {
            val failure = model.applyBulk(kind)
            if (failure != null) {
                errorText = model.messageOf(failure)
                haptics.reject()
            } else {
                haptics.confirm()
                model.close(route)
            }
            busy = false
        }
    }

    AccountSheet(
        visible = visible,
        title = str(if (kind == SyncBulkKind.Overwrite) R.string.syncOverwriteCloud else R.string.syncRestoreFromCloud),
        subtitle = str(R.string.syncBulkConfirmTitle),
        onDismiss = { model.close(route) },
        confirmText = str(R.string.syncBulkConfirm),
        canConfirm = plan.changes.isNotEmpty(),
        onConfirm = ::apply,
        busy = busy,
        readOnly = readOnly,
    ) {
        if (plan.changes.isEmpty()) {
            AccountHint(str(R.string.syncBulkEmpty))
        } else {
            GlassSection {
                plan.changes.forEach { change ->
                    row { BulkChangeRow(change) }
                }
            }
        }
        errorText?.let { AccountErrorLabel(it) }
    }
}

@Composable
private fun BulkChangeRow(change: SyncBulkChange) {
    // 本版本不认识的动作只列出条目，不冒充已知动作的标签。
    val tag = when (change.action) {
        SyncBulkChangeAction.Upload -> R.string.syncBulkActionUpload to Tone.Accent
        SyncBulkChangeAction.Apply -> R.string.syncBulkActionApply to Tone.Neutral
        SyncBulkChangeAction.Delete -> R.string.syncBulkActionDelete to Tone.Coral
        SyncBulkChangeAction.Unknown -> null
    }
    if (tag == null) {
        FluxListRow(title = change.label)
    } else {
        FluxListRow(
            title = change.label,
            trailing = { FluxTag(str(tag.first), tone = tag.second) },
        )
    }
}

// ───────────────────────────── 变更记录 ─────────────────────────────

@Composable
private fun HistorySheet(model: SyncScopeModel, route: SyncRoute, visible: Boolean, readOnly: Boolean) {
    val env = rememberAccountEnv()
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val haptics = FluxTheme.haptics
    var entries by remember { mutableStateOf<List<SyncHistoryEntry>?>(null) }
    var busyId by remember { mutableStateOf<String?>(null) }
    var errorText by remember { mutableStateOf<String?>(null) }

    suspend fun reload() {
        try {
            entries = env.api().syncHistory()
        } catch (e: HostException) {
            if (entries == null) entries = emptyList()
            errorText = model.messageOf(e)
        }
    }

    LaunchedEffect(Unit) { reload() }

    fun revert(entry: SyncHistoryEntry) {
        if (busyId != null) return
        busyId = entry.id
        errorText = null
        scope.launch {
            val failure = model.execute { syncRevert(entry.id) }
            if (failure != null) {
                errorText = model.messageOf(failure)
                haptics.reject()
            } else {
                haptics.confirm()
                reload()
            }
            busyId = null
        }
    }

    SyncListSheet(visible, str(R.string.syncHistory), onDismiss = { model.close(route) }, readOnly = readOnly) {
        val list = entries
        if (list == null) {
            SheetLoading()
        } else {
            errorText?.let { AccountErrorLabel(it) }
            if (list.isEmpty()) {
                AccountHint(str(R.string.syncHistoryEmpty))
            } else {
                val now = System.currentTimeMillis()
                GlassSection {
                    list.forEach { entry ->
                        row {
                            val change = when (entry.change) {
                                SyncHistoryChange.Changed -> str(R.string.syncHistoryChanged)
                                SyncHistoryChange.Added -> str(R.string.syncHistoryAdded)
                                SyncHistoryChange.Removed -> str(R.string.syncHistoryRemoved)
                                SyncHistoryChange.Unknown -> null
                            }
                            val ago = AccountText.syncAgo(context, SyncRules.ago(entry.atUnixMs, now))
                            val title = entry.label.ifBlank { entry.key }
                            val subtitle = listOfNotNull(change, entry.deviceName, ago).joinToString(" · ")
                            if (entry.revertible) {
                                FluxListRow(
                                    title = title,
                                    subtitle = subtitle,
                                    trailing = {
                                        FluxButton(
                                            text = str(R.string.syncHistoryRevert),
                                            onClick = { revert(entry) },
                                            variant = ButtonVariant.Ghost,
                                            size = ButtonSize.Sm,
                                            enabled = !readOnly && (busyId == null || busyId == entry.id),
                                            loading = busyId == entry.id,
                                        )
                                    },
                                )
                            } else {
                                FluxListRow(title = title, subtitle = subtitle)
                            }
                        }
                    }
                }
            }
        }
    }
}
