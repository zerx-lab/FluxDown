package com.fluxdown.app.feature.settings.diagnostics

import android.content.Context
import android.os.SystemClock
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import com.fluxdown.app.R
import com.fluxdown.app.feature.devices.localizedName
import com.fluxdown.app.i18n.fill
import com.fluxdown.app.i18n.str
import com.fluxdown.app.nav.DiagnosticConflict
import com.fluxdown.app.nav.LocalNavigator
import com.fluxdown.app.nav.Route
import com.fluxdown.app.nav.SettingsPage
import com.fluxdown.app.nav.SheetRoute
import com.fluxdown.app.shell.LocalAppContainer
import com.fluxdown.app.shell.hostState
import com.fluxdown.app.ui.friendlyLocalPath
import com.fluxdown.app.ui.label
import com.fluxdown.core.protocol.diagnosticQueues
import com.fluxdown.fluxui.controls.FluxKeyValue
import com.fluxdown.core.model.HostRef
import com.fluxdown.core.model.Task
import com.fluxdown.core.model.TaskStatus
import com.fluxdown.core.protocol.DownloadCheck
import com.fluxdown.core.protocol.DownloadContext
import com.fluxdown.core.protocol.DownloadFinding
import com.fluxdown.core.protocol.DownloadReport
import com.fluxdown.core.protocol.diagnosticTaskName
import com.fluxdown.fluxui.controls.ButtonSize
import com.fluxdown.fluxui.controls.FluxActionRow
import com.fluxdown.fluxui.controls.FluxButton
import com.fluxdown.fluxui.controls.FluxField
import com.fluxdown.fluxui.controls.FluxTag
import com.fluxdown.fluxui.controls.GlassSection
import com.fluxdown.fluxui.controls.Tone
import com.fluxdown.fluxui.icons.FluxIcons
import com.fluxdown.fluxui.theme.FluxText
import com.fluxdown.fluxui.theme.FluxTheme
import java.text.DateFormat
import java.util.Date
import kotlinx.coroutines.delay

@Composable
internal fun DownloadPanel(
    model: DiagnosticsModel,
    hostName: String,
    bound: DownloadContext,
    live: Boolean,
    missing: Boolean,
    onPick: (Task?) -> Unit,
    current: () -> Boolean,
    onReconnect: () -> Unit,
) {
    val nav = LocalNavigator.current
    val state = hostState()
    val taskId = bound.taskId
    val loading = bound.loading && taskId != null
    val supported = bound.supported
    var picking by remember { mutableStateOf(false) }
    val observation = model.observation
    val report = observation?.report
    var deep by remember(report) { mutableStateOf(false) }
    val ready = live && supported && !loading && !missing
    if (picking) {
        TaskPicker(onDismiss = { picking = false }) {
            picking = false
            onPick(it)
        }
    }
    Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
        GlassSection {
            row { FluxActionRow(str(R.string.mobileSettingsSwitchHost, "name" to hostName), { nav.openSheet(SheetRoute.HostSwitch) }) }
            row {
                val text = when {
                    taskId == null -> str(R.string.downloadDiagEnvironment)
                    missing -> str(R.string.androidDiagMissing)
                    loading -> str(R.string.pluginCommonLoading)
                    else -> diagnosticTaskName(bound.fileName.orEmpty()) ?: str(R.string.androidDiagTask)
                }
                var expanded by remember(text) { mutableStateOf(false) }
                Column(Modifier.fillMaxWidth().combinedClickable(
                    enabled = live && supported, role = Role.Button,
                    onLongClick = { expanded = !expanded }, onClick = { picking = true },
                ).padding(16.dp)) {
                    FluxText(text, maxLines = if (expanded) Int.MAX_VALUE else 1, overflow = TextOverflow.MiddleEllipsis, color = FluxTheme.colors.accentHi)
                    if (live && supported) FluxText(str(R.string.androidDiagSearch), style = FluxTheme.type.sm, color = FluxTheme.colors.inkMuted)
                }
            }
            when {
                !live -> row { FluxActionRow(str(R.string.androidDiagReconnect), onReconnect, subtitle = str(R.string.androidDiagOffline), icon = FluxIcons.WifiOff) }
                !supported -> custom(padded = true) { FluxText(str(R.string.androidDiagLegacy)) }
                missing -> custom(padded = true) { FluxText(str(R.string.androidDiagMissing)) }
            }
            if (ready) {
                if (report == null) row {
                    FluxActionRow(str(R.string.downloadDiagQuick), model::refresh, enabled = !model.isBusy,
                        loading = model.busy && model.plan == null && !model.isRunning, icon = FluxIcons.Stethoscope)
                }
                if (report != null && report.checks.isNotEmpty()) row {
                    FluxActionRow(str(R.string.downloadDiagDeep), { deep = !deep }, enabled = !model.isBusy,
                        icon = if (deep) FluxIcons.ChevronUp else FluxIcons.ChevronDown)
                }
                if (deep && report != null) {
                    for (check in report.checks) row {
                        FluxActionRow(str(check.title()), { model.prepare(report, check) }, enabled = !model.isBusy)
                    }
                }
                if (model.plan != null && model.busy) row {
                    FluxActionRow(str(R.string.cancel), { model.cancel() }, tone = Tone.Coral)
                }
            }
            model.notice?.let { message -> custom(padded = true) { FluxText(str(message)) } }
        }
        if (ready && observation != null && report != null) {
            val guide = guidance(observation)
            val action by remember(observation, guide, state) {
                derivedStateOf { state.value.guideAction(bound, guide.action) }
            }
            val stamp = model.collectedAt?.let { DateFormat.getDateTimeInstance().format(Date(it)) }
            Findings(observation, guide, stamp, model.isBusy, action, onRefresh = {
                if (current() && model.report === report) model.refresh()
            }) { selected ->
                if (selected == guide.action && model.canDispatch(report, bound, selected)) {
                    when (selected) {
                        "queue" -> model.queueReport = report
                        "settings" -> nav.push(Route.Settings(SettingsPage.Network))
                        "selection" -> {
                            val id = bound.selection ?: return@Findings
                            (nav.top as? Route.Settings)?.diagnosticScope?.conflict = DiagnosticConflict(id) {
                                model.canDispatch(report, bound, selected)
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun guidance(observation: DownloadObservation): DownloadGuidance {
    val owner = LocalLifecycleOwner.current
    var expired by remember(observation) { mutableStateOf(observation.remainingMillis(SystemClock.elapsedRealtime()) == 0L) }
    LaunchedEffect(owner, observation) {
        if (observation.remainingMillis(SystemClock.elapsedRealtime()) == null) return@LaunchedEffect
        owner.lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            if (!expired) {
                delay(requireNotNull(observation.remainingMillis(SystemClock.elapsedRealtime())))
                expired = true
            }
        }
    }
    return remember(observation, expired) { observation.project(expired) }
}

private fun Context.factText(finding: DownloadFinding): String =
    stringByKey("downloadDiag_${finding.code}")?.fill("value" to (finding.value ?: "—")) ?: str(R.string.downloadDiagUnknown)

@Composable
private fun Findings(
    observation: DownloadObservation,
    guide: DownloadGuidance,
    stamp: String?,
    busy: Boolean,
    action: String?,
    onRefresh: () -> Unit,
    onAction: (String) -> Unit,
) {
    val context = LocalContext.current
    var expanded by remember(observation) { mutableStateOf(false) }
    val key = guide.guide
    GlassSection(footer = stamp?.let { str(R.string.doctorLastRun, "time" to it) }) {
        custom(padded = true) {
            Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                FluxText(context.stringByKey("guideTitle_$key") ?: str(R.string.downloadDiagUnknown), style = FluxTheme.type.h1)
                guide.primary?.let { primary ->
                    val showFact = when (primary.code) {
                        "httpStatus", "queuePosition", "noProgress", "nearTaskLimit", "directoryOk", "directoryCleanup", "writeStalled" -> true
                        else -> key == "netConnect"
                    }
                    if (showFact) FluxText(context.factText(primary))
                }
                guide.peers?.let { FluxText(str(R.string.guidePeers, "value" to it)) }
                FluxText(str(R.string.guideNext), color = FluxTheme.colors.accentHi)
                context.stringByKey("guideStep_$key")?.let { FluxText(it) }
                FluxText(str(R.string.guideVerify), color = FluxTheme.colors.accentHi)
                context.stringByKey("guideCheck_$key")?.let { FluxText(it) }
            }
        }
        val title = when (action) {
            "queue" -> R.string.androidDiagQueue
            "settings" -> R.string.settingsCatProxy
            "selection" -> R.string.androidDiagChoice
            else -> null
        }
        if (action != null && title != null) row {
            FluxActionRow(str(title), { onAction(action) }, enabled = !busy)
        }
        row { FluxActionRow(str(R.string.guideRefresh), onRefresh, enabled = !busy, icon = FluxIcons.Stethoscope) }
        if (guide.alerts.isNotEmpty()) custom(padded = true) {
            Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                FluxText(str(R.string.guideOther), color = FluxTheme.colors.accentHi)
                for (alert in guide.alerts) {
                    FluxText(context.factText(alert))
                    if (alert.code != "tlsIgnored") context.stringByKey("guideStep_${alert.guidanceKey()}")?.let { FluxText(it) }
                }
            }
        }
        if (guide.limits.isNotEmpty()) custom(padded = true) {
            Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                FluxText(str(R.string.guideLimits), color = FluxTheme.colors.accentHi)
                for (limit in guide.limits) {
                    context.stringByKey("guideLimit_${limit.code}")?.let { FluxText(it.fill("value" to limit.limitRate())) }
                }
            }
        }
        if (observation.details.isNotEmpty()) row {
            FluxActionRow(str(R.string.guideDetails), { expanded = !expanded }, icon = if (expanded) FluxIcons.ChevronUp else FluxIcons.ChevronDown)
        }
        if (expanded) for (finding in observation.details) row {
            if (finding == null) FluxText(str(R.string.downloadDiagUnknown), modifier = Modifier.padding(16.dp)) else Finding(finding)
        }
    }
}

@Composable
private fun Finding(finding: DownloadFinding) {
    val layer = when (finding.layer) {
        "device" -> R.string.androidDiagDevice
        "network" -> R.string.androidDiagNetwork
        "policy" -> R.string.androidDiagPolicy
        "task" -> R.string.androidDiagTask
        "protocol" -> R.string.androidDiagProtocol
        else -> null
    }
    val (level, tone) = when (finding.level) {
        "error" -> R.string.doctorLevelError to Tone.Coral
        "warning" -> R.string.doctorLevelWarn to Tone.Amber
        "info" -> R.string.doctorLevelInfo to Tone.Neutral
        "ok" -> R.string.doctorLevelOk to Tone.Mint
        else -> R.string.downloadDiagUnknown to Tone.Neutral
    }
    Column(Modifier.fillMaxWidth().padding(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        FluxTag(if (layer == null) str(level) else "${str(layer)} · ${str(level)}", tone = tone)
        FluxText(LocalContext.current.factText(finding), style = FluxTheme.type.body)
    }
}

private fun DownloadCheck.title() = when (this) {
    DownloadCheck.Current -> R.string.androidDiagCurrent
    DownloadCheck.Direct -> R.string.androidDiagDirect
    DownloadCheck.Directory -> R.string.androidDiagDirectory
}

@Composable
internal fun DiagnosticDialogs(model: DiagnosticsModel, bound: DownloadContext, current: () -> Boolean) {
    val source = model.queueReport
    if (source != null) {
        DiagnosticQueues(model, source, bound)
        return
    }
    val plan = model.plan
    val prompt = model.prompt
    if (model.busy || (plan == null && prompt == null)) return
    val host by LocalAppContainer.current.host.collectAsStateWithLifecycle()
    val title = plan?.let { str(it.check.title()) } ?: prompt?.title.orEmpty()
    val message = if (plan != null) {
        val text = when (plan.check) {
            DownloadCheck.Directory -> R.string.androidDiagDirectoryPrompt
            DownloadCheck.Current -> R.string.androidDiagCurrentPrompt
            DownloadCheck.Direct -> R.string.androidDiagDirectPrompt
        }
        val target = if (plan.check == DownloadCheck.Directory && host is HostRef.Local) friendlyLocalPath(LocalContext.current, plan.target) else plan.target
        str(text, "host" to host.localizedName()) + "\n\n" + target
    } else prompt?.message.orEmpty()
    fun dismiss() {
        if (plan != null) {
            if (model.plan === plan) model.cancel()
        } else if (model.prompt === prompt) model.prompt = null
    }
    Dialog(onDismissRequest = ::dismiss) {
        GlassSection(modifier = Modifier.verticalScroll(rememberScrollState())) {
            custom(padded = true) {
                Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    FluxText(title, style = FluxTheme.type.h1)
                    FluxText(message)
                }
            }
            row {
                FluxActionRow(str(R.string.confirm), {
                    if (current()) {
                        if (plan != null) model.run(plan) else if (prompt != null && model.prompt === prompt) {
                            model.prompt = null
                            prompt.confirm()
                        }
                    } else dismiss()
                })
            }
            row { FluxActionRow(str(R.string.cancel), ::dismiss, tone = Tone.Neutral) }
        }
    }
}

@Composable
private fun DiagnosticQueues(model: DiagnosticsModel, source: DownloadReport, bound: DownloadContext) {
    val state = hostState()
    val host by LocalAppContainer.current.host.collectAsStateWithLifecycle()
    val hostName = host.localizedName()
    val queues by remember(bound) { derivedStateOf { state.value.diagnosticQueues(bound.taskId) } }
    val context = LocalContext.current
    fun dismiss() { if (model.queueReport === source) model.queueReport = null }
    if (queues.size != 1 || !model.canDispatch(source, bound, "queue")) {
        LaunchedEffect(source) { dismiss() }
        return
    }
    Dialog(onDismissRequest = ::dismiss) {
        GlassSection(modifier = Modifier.verticalScroll(rememberScrollState()), title = str(R.string.androidDiagQueue)) {
            for (queue in queues) {
                row {
                    val name = queue.label()
                    Column(Modifier.fillMaxWidth().padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        FluxText(name, style = FluxTheme.type.body)
                        FluxTag(str(if (queue.isRunning) R.string.queueRunningBadge else R.string.queueStoppedBadge),
                            tone = if (queue.isRunning) Tone.Mint else Tone.Amber)
                        if (queue.maxConcurrent > 0) FluxText(str(R.string.queueSummaryConcurrent, "n" to queue.maxConcurrent))
                        if (queue.scheduleEnabled) {
                            FluxKeyValue(str(R.string.queueScheduleStartLabel), queue.scheduleStart.ifEmpty { str(R.string.queueScheduleTimeUnset) })
                            FluxKeyValue(str(R.string.queueScheduleStopLabel), queue.scheduleStop.ifEmpty { str(R.string.queueScheduleTimeUnset) })
                        }
                        if (!queue.isRunning) FluxButton(str(R.string.startQueueAction), {
                            if (model.queueReport === source && model.canDispatch(source, bound, "queue")) {
                                dismiss()
                                model.prompt = DiagnosticPrompt(
                                    context.str(R.string.startQueueAction),
                                    context.str(R.string.androidDiagStartQueuePrompt, "host" to hostName, "queue" to name),
                                ) { model.startQueue(source, bound, queue) }
                            }
                        }, size = ButtonSize.Sm)
                    }
                }
            }
            row { FluxActionRow(str(R.string.close), ::dismiss) }
        }
    }
}

private const val PAGE_SIZE = 12

@Composable
private fun TaskPicker(onDismiss: () -> Unit, onPick: (Task?) -> Unit) {
    val state = hostState()
    var query by remember { mutableStateOf("") }
    var page by remember(query) { mutableIntStateOf(0) }
    val tasks by remember(query, page) {
        derivedStateOf {
            state.value.tasks.asReversed().asSequence().filter { it.fileName.contains(query, ignoreCase = true) }
                .drop(page * PAGE_SIZE).take(PAGE_SIZE + 1).toList()
        }
    }
    val loading by remember { derivedStateOf { state.value.tasksLoading } }
    Dialog(onDismissRequest = onDismiss) {
        GlassSection(modifier = Modifier.verticalScroll(rememberScrollState())) {
            custom(padded = true) { FluxField(query, { query = it }, label = str(R.string.androidDiagSearch)) }
            row { FluxActionRow(str(R.string.downloadDiagEnvironment), { onPick(null) }) }
            if (loading) {
                custom(padded = true) { FluxText(str(R.string.pluginCommonLoading)) }
            } else {
                if (tasks.isEmpty()) custom(padded = true) { FluxText(str(R.string.androidDiagNoMatches)) }
                for (index in 0 until minOf(tasks.size, PAGE_SIZE)) {
                    val task = tasks[index]
                    row { TaskOption(task) { onPick(task) } }
                }
                if (page > 0) row { FluxActionRow(str(R.string.androidDiagPrevious), { page-- }) }
                if (tasks.size > PAGE_SIZE) row { FluxActionRow(str(R.string.androidDiagMore), { page++ }) }
            }
            row { FluxActionRow(str(R.string.cancel), onDismiss) }
        }
    }
}

@Composable
private fun TaskOption(task: Task, pick: () -> Unit) {
    val status = when (task.status) {
        TaskStatus.Pending -> R.string.statusPending
        TaskStatus.Downloading -> R.string.statusDownloading
        TaskStatus.Paused -> R.string.statusPaused
        TaskStatus.Completed -> R.string.statusCompleted
        TaskStatus.Failed -> R.string.statusError
        TaskStatus.Preparing -> R.string.statusPreparing
        TaskStatus.Unknown -> R.string.downloadDiagUnknown
    }
    val created = if (task.createdAt in 1..Long.MAX_VALUE / 1000) DateFormat.getDateTimeInstance().format(Date(task.createdAt * 1000)) else "—"
    var expanded by remember(task.taskId) { mutableStateOf(false) }
    Column(Modifier.fillMaxWidth().combinedClickable(role = Role.Button, onLongClick = { expanded = !expanded }, onClick = pick).padding(16.dp)) {
        FluxText(diagnosticTaskName(task.fileName) ?: str(R.string.androidDiagTask), maxLines = if (expanded) Int.MAX_VALUE else 1, overflow = TextOverflow.MiddleEllipsis)
        FluxText("${str(status)} · $created", style = FluxTheme.type.sm, color = FluxTheme.colors.inkMuted)
    }
}
