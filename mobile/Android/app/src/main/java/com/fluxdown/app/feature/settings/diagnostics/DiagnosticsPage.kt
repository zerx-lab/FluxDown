package com.fluxdown.app.feature.settings.diagnostics

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.Settings
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.key
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.fluxdown.app.R
import com.fluxdown.app.nav.DiagnosticScope
import com.fluxdown.app.nav.Route
import com.fluxdown.app.feature.devices.localizedName
import com.fluxdown.app.feature.settings.LocalSettingsFocus
import com.fluxdown.app.ui.friendlyLocalPath
import com.fluxdown.app.ui.rememberLocalNetworkAccess
import com.fluxdown.core.model.HostRef
import com.fluxdown.core.protocol.HostNotice
import com.fluxdown.app.feature.settings.SettingRowBox
import com.fluxdown.app.feature.settings.SettingsCtx
import com.fluxdown.app.feature.settings.SettingsEntry
import com.fluxdown.app.feature.settings.SettingsPageFrame
import com.fluxdown.app.feature.settings.SettingsSearchContext
import com.fluxdown.app.feature.settings.flowItem
import com.fluxdown.app.feature.settings.rememberSettingsCtx
import com.fluxdown.app.feature.settings.startSettingsIntent
import com.fluxdown.app.i18n.str
import com.fluxdown.app.nav.LocalNavigator
import com.fluxdown.app.nav.SettingsPage
import com.fluxdown.app.shell.LocalAppContainer
import com.fluxdown.app.shell.hostState
import com.fluxdown.core.protocol.DiagnosticQueueWatch
import com.fluxdown.core.protocol.downloadContext
import com.fluxdown.core.protocol.DiagnosticCheckDto
import com.fluxdown.core.protocol.DiagnosticLevel
import com.fluxdown.core.protocol.DiagnosticsLogic
import com.fluxdown.core.protocol.MobileCheckId
import com.fluxdown.core.protocol.MobileFix
import com.fluxdown.fluxui.controls.ButtonSize
import com.fluxdown.fluxui.controls.ButtonVariant
import com.fluxdown.fluxui.controls.FluxActionRow
import com.fluxdown.fluxui.controls.FluxButton
import com.fluxdown.fluxui.controls.FluxKeyValue
import com.fluxdown.fluxui.controls.FluxTag
import com.fluxdown.fluxui.controls.GlassSection
import com.fluxdown.fluxui.controls.Tone
import com.fluxdown.fluxui.icons.FluxIcon
import com.fluxdown.fluxui.icons.FluxIcons
import com.fluxdown.fluxui.material.rememberFlowInGate
import com.fluxdown.fluxui.overlay.FluxToastKind
import com.fluxdown.fluxui.overlay.LocalFluxOverlays
import com.fluxdown.fluxui.theme.FluxText
import com.fluxdown.fluxui.theme.FluxTheme
import com.fluxdown.core.store.Connection
import kotlinx.coroutines.delay
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.text.DateFormat
import java.util.Date

/** LazyColumn 项 key = 搜索条目的 itemKey。 */
private const val SUMMARY_KEY = "summary"
private const val DEVICE_KEY = "device"
private const val HOST_KEY = "host"
private const val ENV_KEY = "env"

@Composable
internal fun DiagnosticsPage() {
    val nav = LocalNavigator.current
    val route = (nav.top as? Route.Settings)?.takeIf { it.page == SettingsPage.Diagnostics } ?: return
    val container = LocalAppContainer.current
    val origin by container.downloadOrigin.collectAsStateWithLifecycle()
    val owner = origin?.session ?: container.session
    val selected = route.diagnosticScope?.takeIf { it.owner === owner }
    val taskId = selected?.taskId
    val state = hostState()
    val generation by remember(taskId) { derivedStateOf { state.value.downloadContext(taskId) } }
    var revocation by remember(owner) { mutableIntStateOf(0) }
    LaunchedEffect(owner) {
        nav.bindDiagnostics(route, owner)
        container.store.notices.collect { if (it.name == HostNotice.sessionRevoked) revocation++ }
    }
    val networkPermission = rememberLocalNetworkAccess()
    val queues = remember(owner, selected, generation, revocation) { DiagnosticQueueWatch(taskId) }
    DisposableEffect(queues) { onDispose(container.store.watchDiagnosticQueues(queues)) }
    val queueRevision by queues.revision.collectAsStateWithLifecycle()
    // 日志导出与诊断授权无关：配置、连接或任务变化不能取消导出、收起日志区或重置滚动，只有换主机才重建。
    val hostRef by container.host.collectAsStateWithLifecycle()
    val focus = LocalSettingsFocus.current
    val gate = rememberFlowInGate()
    val listState = key(hostRef.id) { rememberLazyListState() }
    val logScope = key(hostRef.id) { rememberCoroutineScope() }
    val logModel = key(hostRef.id) { rememberLogExportModel() }
    var logs by remember(hostRef.id) { mutableStateOf(focus.pendingItemKey == LOGS_ITEM_KEY) }
    // 环境检查同样不看设置、任务与队列：只随会话切换或授权撤销重建。
    val context = LocalContext.current
    val environment = key(owner, revocation) {
        val scope = rememberCoroutineScope()
        val issued = revocation
        val tools = remember(context) {
            EnvironmentModel(context, container, owner, scope) { container.session === owner && revocation == issued }
        }
        DisposableEffect(tools) { onDispose { tools.dispose() } }
        tools
    }
    key(owner, selected, generation, revocation, queueRevision) {
        val scope = rememberCoroutineScope()
        val bound = generation
        val issued = revocation
        val issuedQueues = queueRevision
        val current: () -> Boolean = remember {
            {
                nav.top === route && container.session === owner && revocation == issued && queues.revision.value == issuedQueues &&
                    route.diagnosticScope === selected && container.store.state.value.downloadContext(taskId) == bound
            }
        }
        val model = remember(environment) { DiagnosticsModel(context, container, owner, scope, taskId, queues, environment, current) }
        val live = bound.connection == Connection.Live
        val supported = bound.supported
        val loading = bound.loading && taskId != null
        val missing = live && !loading && selected != null && (selected.removed || bound.created != selected.createdAt)
        LaunchedEffect(missing) { if (missing) selected?.removed = true }
        val ready = live && supported && !missing && !loading
        LaunchedEffect(model, ready) { if (ready) model.refresh() }
        DisposableEffect(model) {
            onDispose {
                selected?.conflict = null
                model.dispose()
            }
        }
        LaunchedEffect(model.plan) {
            if (model.plan != null) {
                delay(60_000)
                if (!model.busy) model.cancel(expired = true)
            }
        }
        DiagnosticDialogs(model, bound, current)
        val ctx = rememberSettingsCtx { }
        val overlays = LocalFluxOverlays.current
        val noSettings = str(R.string.mobileNoSettingsApp)
        val copiedText = str(R.string.doctorCopied)
        val shareTitle = str(R.string.mobileDiagShareReport)
        val hostName = hostRef.localizedName()
        val legacyMessage = str(if (live) R.string.androidDiagLegacyPrompt else R.string.androidDiagPhonePrompt, "host" to hostName)
        val legacyTitle = str(R.string.androidDiagOther)
        fun runEnvironment() {
            if (current() && !model.isBusy) {
                model.prompt = DiagnosticPrompt(legacyTitle, legacyMessage) { environment.run(model::retireReport) }
            }
        }
        SettingsPageFrame(title = str(R.string.downloadDiagTitle), onBack = { nav.pop() }, state = listState) {
            var index = 0
            flowItem(index++, gate, SUMMARY_KEY) {
                DownloadPanel(
                    model, hostName, bound, live, missing,
                    onPick = { task ->
                        if (current()) route.diagnosticScope = task?.let { DiagnosticScope(owner, it.taskId, it.createdAt) }
                    },
                    current = current,
                    onReconnect = {
                        if (current()) scope.launch {
                            if (hostRef is HostRef.Remote) networkPermission.ensure()
                            if (current() && container.reconnectHost(owner).isFailure && current()) {
                                overlays.toast(context.str(R.string.androidDiagOffline), FluxToastKind.Error)
                            }
                        }
                    },
                )
            }
            model.report?.takeIf { it.summary.isNotEmpty() }?.let { report ->
                flowItem(index++, gate, "preview") {
                    GlassSection {
                        row { FluxActionRow(str(R.string.androidDiagPreview), { model.preview = !model.preview }, enabled = !model.isBusy) }
                        if (model.preview) {
                            custom(padded = true) { FluxText(report.summary, style = FluxTheme.type.mono) }
                            row {
                                SettingRowBox(ctx, "diagnostics.copy", null) {
                                    FluxActionRow(str(R.string.doctorCopyReport), {
                                        if (current() && report === model.report && !model.isBusy) {
                                            copyText(context, report.summary)
                                            overlays.toast(copiedText, FluxToastKind.Success)
                                        }
                                    }, icon = FluxIcons.Copy)
                                }
                            }
                            row {
                                SettingRowBox(ctx, "diagnostics.share", null) {
                                    FluxActionRow(shareTitle, {
                                        if (current() && report === model.report && !model.isBusy) shareText(context, report.summary, shareTitle)
                                    }, icon = FluxIcons.Share2)
                                }
                            }
                        }
                    }
                }
            }
            flowItem(index++, gate, "environment") {
                GlassSection(title = legacyTitle, footer = str(R.string.mobileDiagDesc)) {
                    if (environment.hasRun) row { SummaryContent(environment) }
                    row {
                        SettingRowBox(ctx, "diagnostics.run", null) {
                            FluxActionRow(
                                title = str(if (environment.isRunning) R.string.doctorRunning else R.string.doctorRun),
                                onClick = ::runEnvironment,
                                icon = FluxIcons.Stethoscope,
                                loading = environment.isRunning,
                                enabled = !model.isBusy,
                            )
                        }
                    }
                    environment.notice?.let { message -> custom(padded = true) { FluxText(str(message)) } }
                }
            }
            val checks = environment.device
            if (checks != null) {
                flowItem(index++, gate, DEVICE_KEY) {
                    GlassSection(title = str(R.string.mobileDiagSectionDevice)) {
                        for (check in checks) {
                            row {
                                val resolved = context.resolve(check)
                                SettingRowBox(ctx, deviceRowId(check.id), null) {
                                    DiagnosticsCheckRow(
                                        title = resolved.title,
                                        subtitle = null,
                                        detail = resolved.detail,
                                        level = resolved.level,
                                        hint = resolved.hint,
                                        repairTitle = resolved.fix?.let { fixLabel(context, it) },
                                        repairBusy = false,
                                        repairEnabled = true,
                                        onRepair = {
                                            resolved.fix?.let { fix ->
                                                startSettingsIntent(context, overlays, fixIntent(context, fix, resolved.fixPackage), noSettings)
                                            }
                                        },
                                    )
                                }
                            }
                        }
                    }
                }
            }
            environment.host?.let { report ->
                flowItem(index++, gate, HOST_KEY) {
                    GlassSection(title = str(R.string.mobileDiagSectionHost, "name" to hostName)) {
                        if (report.checks.isEmpty()) custom(padded = true) { FluxText(str(R.string.downloadDiagUnknown)) }
                        report.checks.forEachIndexed { i, check ->
                            val tag = DiagnosticsLogic.repairTag(i, check)
                            row { HostCheckRow(ctx, model, environment, check, tag, live, hostName) }
                        }
                    }
                }
                flowItem(index++, gate, ENV_KEY) {
                    GlassSection(title = str(R.string.doctorEnvTitle)) {
                        row { FluxKeyValue(str(R.string.currentVersion), report.report.appVersion) }
                        row { FluxKeyValue(str(R.string.mobileDiagEnvPlatform), report.report.platform) }
                        row {
                            val path = report.report.agentDataDir
                            FluxKeyValue(str(R.string.doctorCheckDataDir), if (hostRef is HostRef.Local) friendlyLocalPath(context, path) else path, mono = true)
                        }
                        report.env?.let { env ->
                            row {
                                FluxKeyValue(
                                    str(R.string.doctorCheckDaemon),
                                    "${env.service.serviceVersion} · ${environment.counts(env)}",
                                )
                            }
                            row {
                                FluxKeyValue(str(R.string.doctorCheckLogDir), if (hostRef is HostRef.Local) friendlyLocalPath(context, env.logDir) else env.logDir, mono = true)
                            }
                        }
                    }
                }
            }
            flowItem(index, gate, LOGS_ITEM_KEY) {
                if (logs) {
                    LaunchedEffect(Unit) { withContext(Dispatchers.IO) { cleanStaleExports(context) } }
                    LogsSection(ctx, logModel, logScope)
                } else {
                    GlassSection { row { FluxActionRow(str(R.string.mobileLogsTitle), { logs = true }) } }
                }
            }
        }
    }
}

@Composable
private fun HostCheckRow(
    ctx: SettingsCtx,
    model: DiagnosticsModel,
    environment: EnvironmentModel,
    check: DiagnosticCheckDto,
    tag: String,
    live: Boolean,
    hostName: String,
) {
    val context = LocalContext.current
    SettingRowBox(ctx, "diagnostics.host.$tag", null) {
        DiagnosticsCheckRow(
            title = context.checkLabel(check),
            subtitle = check.target.ifEmpty { null },
            detail = check.detail,
            level = check.level,
            hint = context.hintText(check).orEmpty(),
            repairTitle = context.repairLabel(check),
            repairBusy = environment.repairingTag == tag,
            repairEnabled = !model.isBusy && live,
            onRepair = {
                val title = context.repairLabel(check)
                if (title != null && !model.isBusy) {
                    val message = context.str(R.string.androidDiagRepairPrompt, "host" to hostName)
                    model.prompt = DiagnosticPrompt(title, "$message\n${check.target}") {
                        environment.repair(check, tag, model::retireReport)
                    }
                }
            },
        )
    }
}

// ───────────────────────────── 汇总 ─────────────────────────────

@Composable
private fun SummaryContent(model: EnvironmentModel) {
    val c = FluxTheme.colors
    val t = FluxTheme.type
    val issues = model.issueCount
    val icon = when {
        model.host?.checks.isNullOrEmpty() -> FluxIcons.Stethoscope
        issues == 0 -> FluxIcons.BadgeCheck
        else -> FluxIcons.TriangleAlert
    }
    val tint = when {
        model.host?.checks.isNullOrEmpty() -> c.inkMuted
        issues == 0 -> c.mintText
        else -> c.amberText
    }
    val text = when {
        model.host?.checks.isNullOrEmpty() -> str(R.string.downloadDiagUnknown)
        issues == 0 -> str(R.string.doctorAllHealthy)
        else -> str(R.string.doctorIssuesFound, "n" to issues)
    }
    val lastRun = model.lastRunAtMs?.let { ms ->
        str(R.string.doctorLastRun, "time" to DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.MEDIUM).format(Date(ms)))
    }
    Row(
        Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 14.dp),
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        FluxIcon(icon, null, size = 22.dp, tint = tint)
        Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
            FluxText(text, style = t.weight(t.body, 600), color = c.ink)
            if (lastRun != null) FluxText(lastRun, style = t.sm, color = c.inkMuted)
        }
    }
}

// ───────────────────────────── 检查行 ─────────────────────────────

/** 一条检查：标题 + 级别标签（图标 + 文字）、详情、可展开处理建议、可选修复按钮。 */
@Composable
private fun DiagnosticsCheckRow(
    title: String,
    subtitle: String?,
    detail: String,
    level: DiagnosticLevel,
    hint: String,
    repairTitle: String?,
    repairBusy: Boolean,
    repairEnabled: Boolean,
    onRepair: () -> Unit,
) {
    val c = FluxTheme.colors
    val t = FluxTheme.type
    var hintExpanded by remember { mutableStateOf(false) }
    Column(
        Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.Top) {
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                FluxText(title, style = t.weight(t.body, 450), color = c.ink)
                if (subtitle != null) {
                    FluxText(subtitle, style = t.mono, color = c.inkMuted)
                }
            }
            LevelTag(level)
        }
        if (detail.isNotEmpty()) {
            FluxText(detail, style = t.sm, color = c.inkMuted)
        }
        if (hint.isNotEmpty()) {
            Row(
                Modifier
                    .clickable(role = Role.Button) { hintExpanded = !hintExpanded }
                    .padding(vertical = 4.dp),
                horizontalArrangement = Arrangement.spacedBy(4.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                FluxText(str(R.string.mobileDiagHowToFix), style = t.weight(t.sm, 600), color = c.accentHi)
                FluxIcon(
                    if (hintExpanded) FluxIcons.ChevronUp else FluxIcons.ChevronDown,
                    null,
                    size = 16.dp,
                    tint = c.accentHi,
                )
            }
            if (hintExpanded) FluxText(hint, style = t.sm, color = c.ink)
        }
        if (repairTitle != null) {
            FluxButton(
                text = if (repairBusy) str(R.string.doctorRepairing) else repairTitle,
                onClick = onRepair,
                variant = ButtonVariant.Secondary,
                size = ButtonSize.Sm,
                loading = repairBusy,
                enabled = repairEnabled && !repairBusy,
            )
        }
    }
}

/** 级别标签：图标 + 文字（状态不只靠颜色）。 */
@Composable
private fun LevelTag(level: DiagnosticLevel) {
    val (tone, icon) = when (level) {
        DiagnosticLevel.Ok -> Tone.Mint to FluxIcons.CircleCheck
        DiagnosticLevel.Warn -> Tone.Amber to FluxIcons.TriangleAlert
        DiagnosticLevel.Error -> Tone.Coral to FluxIcons.CircleX
        DiagnosticLevel.Info, is DiagnosticLevel.Unknown -> Tone.Neutral to FluxIcons.Info
    }
    FluxTag(str(level.labelRes()), tone = tone, icon = icon)
}

// ───────────────────────────── 系统入口 ─────────────────────────────

private fun fixLabel(context: Context, fix: MobileFix): String = when (fix) {
    MobileFix.BatteryOptimization, MobileFix.BatterySaver -> context.str(R.string.mobileDiagAndFixBattery)
    MobileFix.NotificationSettings, MobileFix.AppDetails, MobileFix.DataSaver -> context.str(R.string.doctorActionOpenSettings)
}

private fun fixIntent(context: Context, fix: MobileFix, otherPackage: String?): Intent {
    val pkg = Uri.fromParts("package", otherPackage ?: context.packageName, null)
    return when (fix) {
        MobileFix.NotificationSettings ->
            Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName)
        MobileFix.BatteryOptimization -> Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS)
        MobileFix.BatterySaver -> Intent(Settings.ACTION_BATTERY_SAVER_SETTINGS)
        MobileFix.AppDetails -> Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, pkg)
        MobileFix.DataSaver -> Intent(Settings.ACTION_IGNORE_BACKGROUND_DATA_RESTRICTIONS_SETTINGS, pkg)
    }
}

private fun copyText(context: Context, text: String) {
    val clipboard = context.getSystemService(ClipboardManager::class.java)
    clipboard.setPrimaryClip(ClipData.newPlainText("FluxDown diagnostics", text))
}

private fun shareText(context: Context, text: String, title: String) {
    val send = Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, text)
    val chooser = Intent.createChooser(send, title).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    context.startActivity(chooser)
}

private fun deviceRowId(id: MobileCheckId): String = "diagnostics.device.${id.wire}"

// ───────────────────────────── 搜索 / 读数 ─────────────────────────────

/** 设置搜索索引：运行 / 复制报告、各设备检查、日志行（主机检查项取决于运行结果，不入索引）。 */
internal fun diagnosticsSearchEntries(ctx: SettingsSearchContext): List<SettingsEntry> {
    val page = SettingsPage.Diagnostics
    val name = ctx.str(R.string.downloadDiagTitle)
    val entries = ArrayList<SettingsEntry>()
    entries += ctx.entry("diagnostics.quick", page, SUMMARY_KEY, R.string.downloadDiagQuick, R.string.androidDiagDescription, name, FluxIcons.Stethoscope)
    entries += ctx.entry("diagnostics.run", page, "environment", R.string.doctorRun, R.string.mobileDiagDesc, name, FluxIcons.Stethoscope)
    entries += ctx.entry("diagnostics.copy", page, SUMMARY_KEY, R.string.doctorCopyReport, null, name, FluxIcons.Stethoscope)
    entries += ctx.entry("diagnostics.share", page, SUMMARY_KEY, R.string.mobileDiagShareReport, null, name, FluxIcons.Stethoscope)
    val device = "$name › ${ctx.str(R.string.mobileDiagSectionDevice)}"
    for (id in MobileCheckId.entries) {
        entries += ctx.entry(deviceRowId(id), page, "environment", id.titleRes(), null, device, FluxIcons.Smartphone)
    }
    entries += logSearchEntries(ctx, page, "$name › ${ctx.str(R.string.mobileLogsTitle)}")
    return entries
}

/** 设置首页读数：最近一次运行的结论；从未运行 / 已换主机为 null。 */
internal fun diagnosticsReadout(ctx: SettingsSearchContext): String? = DiagnosticsSummary.readout(ctx)
