package com.fluxdown.app

import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.util.Log
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.lifecycle.lifecycleScope
import com.fluxdown.app.actions.LocalTaskActions
import com.fluxdown.app.actions.TaskActions
import com.fluxdown.app.data.DeviceSettings
import com.fluxdown.app.feature.devices.hostErrorText
import com.fluxdown.app.feature.newtask.DispatchItem
import com.fluxdown.app.feature.newtask.Dispatcher
import com.fluxdown.app.feature.newtask.UrlEntry
import com.fluxdown.app.feature.newtask.NewDownloadSheet
import com.fluxdown.app.feature.newtask.PublicDownloadGuide
import com.fluxdown.app.feature.newtask.TorrentImport
import com.fluxdown.app.feature.newtask.needsPublicDownloadGuide
import com.fluxdown.app.feature.newtask.skipPublicDownloadGuide
import com.fluxdown.app.i18n.str
import com.fluxdown.app.nav.AppNavigator
import com.fluxdown.app.nav.LocalNavigator
import com.fluxdown.app.nav.SheetRoute
import com.fluxdown.app.service.DownloadServiceController
import com.fluxdown.app.shell.FluxAppRoot
import com.fluxdown.app.shell.LocalAppContainer
import com.fluxdown.app.ui.ExternalLocalDirectory.SilentDestination
import com.fluxdown.app.ui.defaultLocalSaveDir
import com.fluxdown.app.ui.externalLocalDirectory
import com.fluxdown.app.ui.isLocalDirWritable
import com.fluxdown.core.capture.CaptureDeviceRules
import com.fluxdown.core.capture.ExternalDownload
import com.fluxdown.core.capture.ExternalIntake
import com.fluxdown.core.capture.SilentCapture
import com.fluxdown.core.capture.TorrentFile
import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import com.fluxdown.core.model.HostRef
import com.fluxdown.core.protocol.CustomCategoryDto
import com.fluxdown.core.protocol.HostSection
import com.fluxdown.core.protocol.preferences
import com.fluxdown.core.store.Connection
import com.fluxdown.core.store.HostState
import com.fluxdown.fluxui.controls.FluxButton
import com.fluxdown.fluxui.feedback.FluxSpinner
import com.fluxdown.fluxui.overlay.FluxBanner
import com.fluxdown.fluxui.overlay.FluxBannerKind
import com.fluxdown.fluxui.overlay.FluxOverlayHost
import com.fluxdown.fluxui.overlay.FluxPortalHost
import com.fluxdown.fluxui.overlay.FluxPortalState
import com.fluxdown.fluxui.overlay.FluxSheet
import com.fluxdown.fluxui.overlay.FluxToastKind
import com.fluxdown.fluxui.overlay.LocalFluxOverlays
import com.fluxdown.fluxui.overlay.LocalFluxPortal
import com.fluxdown.fluxui.overlay.rememberFluxOverlayState
import com.fluxdown.fluxui.theme.FluxTheme
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

private const val TAG = "FluxExternal"
internal const val EXTERNAL_SNAPSHOT_TIMEOUT_MS = 15_000L

/** Browser handoffs are staggered; wait for a short quiet interval, but never for an entire long batch. */
private const val CONFIRMATION_QUIET_MS = 1_000L
private const val CONFIRMATION_MAX_WAIT_MS = 3_000L

internal sealed interface ExternalSnapshot<out S : Any> {
    data class Available<S : Any>(val origin: S, val state: HostState) : ExternalSnapshot<S>
    data object HostChanged : ExternalSnapshot<Nothing>
    data object TimedOut : ExternalSnapshot<Nothing>
}

/** Only Live comes from an actual snapshot; Connecting/Stale cannot stand in for preferences. */
internal suspend fun <S : Any> awaitExternalSnapshot(
    origin: S?,
    selectedOrigin: StateFlow<S?>,
    states: StateFlow<HostState>,
    afterSnapshot: Long? = null,
    timeoutMs: Long? = EXTERNAL_SNAPSHOT_TIMEOUT_MS,
    matchesHost: (S) -> Boolean = { true },
): ExternalSnapshot<S> {
    fun HostState.resolvesWait(): Boolean =
        connection is Connection.Failed || (!isReadOnly && snapshotGeneration != afterSnapshot)

    suspend fun awaitSnapshot(): ExternalSnapshot<S> {
        val requested = origin ?: selectedOrigin.filterNotNull().first()
        if (!matchesHost(requested)) return ExternalSnapshot.HostChanged
        while (selectedOrigin.value === requested) {
            // Re-read after resuming: a writable emission can already be stale when the waiter runs.
            val latest = states.value
            if (latest.resolvesWait()) return ExternalSnapshot.Available(requested, latest)
            combine(selectedOrigin, states) { selected, state ->
                selected !== requested || state.resolvesWait()
            }.first { it }
        }
        return ExternalSnapshot.HostChanged
    }

    return if (timeoutMs == null) awaitSnapshot()
    else withTimeoutOrNull(timeoutMs) { awaitSnapshot() } ?: ExternalSnapshot.TimedOut
}

/** Sheet 退场动画（`FluxMotion.snap` 弹簧）走完再结束任务，避免弹窗被直接截断。 */
private const val SHEET_EXIT_MS = 250L

/** 种子建完后保留窗口的时长：让成功 / 失败 toast 先展示完再结束任务。 */
private const val TOAST_LINGER_MS = 1_800L

/**
 * 外部下载唤起入口（同 Flutter 版同名 Activity；类名与 manifest 中两个 http(s) 别名都不可改——浏览器可能按
 * 组件名保存了它们）。透明窗口 + 独立任务（`singleInstance`、`taskAffinity=""`、不进最近任务）：只在来源应用
 * （浏览器 / 文件管理器）上方弹出「新建下载」，关闭后结束整个任务、露出来源应用。
 *
 * 来源：浏览器「外部下载器」（X / Via 等的 http(s) VIEW，extra `User-Agent` / `Cookie` / `Referer`）、浏览器扩展
 * （Android 浏览器经 `intent:` URI 显式唤起 http(s) / magnet / ed2k VIEW，另带文件名与请求头 extra；桌面协议
 * `fluxdown://download?…`）、系统分享、`magnet:` / `ed2k://` 链接。待确认的兼容请求按到达顺序合并。
 * 「免打扰下载」开启时不弹窗，按默认设置直接建任务后返回；算不出保存目录、本机目录不可写或建任务失败时退回弹窗。
 * 与主界面共用进程级 [AppContainer]（同一主机会话）。
 */
class ExternalDownloadActivity : ComponentActivity() {
    private val navigator = AppNavigator()

    /** 按到达顺序串行处理（解析可能较重：长 Cookie / 请求头 JSON）。 */
    private val intents = ExternalIntentQueue<IncomingIntent>()
    private var waitingForSnapshot by mutableStateOf(false)

    private class IncomingIntent(val intent: Intent, val source: ExternalSource)
    private val confirmations = ExternalConfirmationQueue()
    private var confirmationJob: Job? = null

    private val torrents = ExternalTorrentQueue<PendingTorrent>(
        closeNow = ::finishAndRemoveTask,
        closeAfterToast = ::closeAfterTorrentToast,
        cancelClose = { closeJob?.cancel() },
        hasOtherSheet = { intents.hasWork || closeJob?.isActive == true || confirmations.hasOtherSheet(navigator.sheet != null) },
    )
    private var closeJob: Job? = null
    private var unwritableDir by mutableStateOf<String?>(null)

    /** 免打扰建任务失败的原因：交给组合层 toast 后清空。 */
    private var silentFailure by mutableStateOf<HostException?>(null)

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        val container = (application as FluxApplication).container
        // 进程被回收后恢复：弹窗状态已丢失，按原 intent 重新处理（建成即结束，不会重复建任务）。
        enqueue(intent)
        lifecycleScope.launch {
            intents.consume(onProcessed = torrents::closeIfIdle) { incoming ->
                val next = incoming.intent
                if (withContext(Dispatchers.IO) { isTorrentView(next) }) {
                    next.data?.let { torrents.enqueue(PendingTorrent(it, incoming.source)) }
                } else {
                    val request = withContext(Dispatchers.Default) { parse(next) }
                    if (request != null) dispatch(container, incoming.source, request)
                }
            }
        }
        setContent {
            FluxAppRoot(container, navigator) {
                ExternalDownloadStage(
                    failure = silentFailure,
                    waitingForSnapshot = waitingForSnapshot,
                    unwritableDir = unwritableDir,
                    remainingGroups = confirmations.remainingGroups,
                    onUnwritableShown = { unwritableDir = null },
                    torrents = torrents,
                    onFailureShown = { silentFailure = null },
                    onSubmitted = ::keepLocalDownloadsAlive,
                    onDismiss = ::dismissConfirmation,
                )
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        enqueue(intent)
    }

    private fun enqueue(intent: Intent) {
        val container = (application as FluxApplication).container
        val host = container.hostSelection.hostForNewDownloadDraft()
        intents.enqueue(IncomingIntent(intent, ExternalSource(host, container.downloadOrigin.value)))
    }

    private fun closeAfterTorrentToast() {
        closeJob = lifecycleScope.launch {
            delay(TOAST_LINGER_MS)
            closeJob = null
            torrents.closeIfIdle()
        }
    }

    /** VIEW 一个 content / file 种子：MIME 为 `application/x-bittorrent`，或（octet-stream 兜底）文件名以 `.torrent` 结尾。 */
    private fun isTorrentView(intent: Intent): Boolean {
        if (intent.action != Intent.ACTION_VIEW) return false
        val uri = intent.data ?: return false
        if (uri.scheme != "content" && uri.scheme != "file") return false
        return intent.type == TorrentFile.MIME_TYPE || TorrentFile.isTorrentFileName(TorrentImport.displayName(this, uri))
    }

    override fun onDestroy() {
        intents.close()
        super.onDestroy()
    }

    /** 免打扰优先；否则打开表单，有独立目录的请求逐条确认。 */
    private suspend fun dispatch(container: AppContainer, source: ExternalSource, request: ExternalDownload) {
        waitingForSnapshot = true
        val (origin, state) = try {
            val ready = when (val result = source.awaitSnapshot(container)) {
                is ExternalSnapshot.Available -> result
                ExternalSnapshot.HostChanged -> {
                    reportHostChanged()
                    return
                }
                ExternalSnapshot.TimedOut -> {
                    reportHostError(source.host, HostException(HostErrorCode.Timeout))
                    return
                }
            }
            val connection = ready.state.connection
            if (connection is Connection.Failed) {
                reportHostError(ready.origin.host, connection.error)
                return
            }
            ready
        } finally {
            waitingForSnapshot = false
        }
        val host = origin.host
        val session = origin.session
        val plan = SilentCapture.plan(request, state)?.request
        val prefs = state.preferences
        val rule = CaptureDeviceRules.targetId(prefs.string(CaptureDeviceRules.PREFERENCE_KEY, ""), request)
        if (rule != null) {
            val routedRequest = request.copy(routingTargetId = rule)
            val portable = CaptureDeviceRules.canDispatch(request)
            val target = rule.takeIf { portable }?.let { CaptureDeviceRules.target(it, state) }
            if (target != null && !state.isReadOnly && prefs.bool(SilentCapture.SILENT_PREF, false) &&
                request.autoStart != false && torrents.pending.isEmpty() &&
                container.session === session && container.host.value == host
            ) {
                val fileName = request.fileName.takeIf(String::isNotBlank)
                val summary = Dispatcher.run(
                    listOf(DispatchItem(UrlEntry(request.url), fileName, nameIsHint = fileName != null)),
                    target, null, session, container.store.state,
                    { container.session === session && container.host.value == host },
                ) {}
                if (summary.failures > 0) {
                    if (container.session !== session || container.host.value != host) {
                        reportHostChanged()
                        return
                    }
                    offerConfirmation(ExternalConfirmation(routedRequest.copy(routingDispatchFailed = true), targetId = rule, origin = origin))
                    return
                }
                if (summary.uncertain > 0) {
                    android.widget.Toast.makeText(this, getString(R.string.dispatchDeliveryUncertain), android.widget.Toast.LENGTH_LONG).show()
                }
                return
            }
            offerConfirmation(ExternalConfirmation(routedRequest, targetId = rule.takeIf { portable }, origin = origin))
            return
        }
        val local = host is HostRef.Local
        val explicitDir = request.saveDir
        var unwritableDir: String? = null
        if (plan != null && !state.isReadOnly && torrents.pending.isEmpty() &&
            (local || explicitDir == null) &&
            (explicitDir != null || !state.needsPublicDownloadGuide(this, host))
        ) {
            val silentRequest = when {
                !local -> plan
                explicitDir == null -> plan.takeIf { withContext(Dispatchers.IO) { isLocalDirWritable(it.saveDir) } }
                else -> when (val destination = withContext(Dispatchers.IO) {
                    externalLocalDirectory(this@ExternalDownloadActivity).forSilent(explicitDir, trustedDownloadRoots(state))
                }) {
                    SilentDestination.Confirm -> null
                    SilentDestination.Unwritable -> {
                        unwritableDir = explicitDir
                        null
                    }
                    is SilentDestination.Ready -> if (destination.path == plan.saveDir) plan else plan.copy(saveDir = destination.path)
                }
            }
            val latest = container.store.state.value
            if (silentRequest != null && torrents.pending.isEmpty() &&
                container.session === session && container.host.value == host && !latest.isReadOnly &&
                (explicitDir == null || (state.config["default_save_dir"] == latest.config["default_save_dir"] &&
                    state.sections[HostSection.agentPreferences] == latest.sections[HostSection.agentPreferences]))
            ) {
                try {
                    session.createTask(silentRequest)
                    keepLocalDownloadsAlive(host)
                    return
                } catch (e: HostException) {
                    Log.w(TAG, "silent download failed, falling back to the sheet: ${e.code} ${e.message}")
                    silentFailure = e
                }
            }
        }
        offerConfirmation(ExternalConfirmation(request, unwritableDir, origin = origin))
    }

    private fun reportHostChanged() {
        android.widget.Toast.makeText(this, getString(R.string.mobileDownloadDraftHostChanged), android.widget.Toast.LENGTH_LONG).show()
    }

    private fun reportHostError(host: HostRef, error: HostException) {
        android.widget.Toast.makeText(this, hostErrorText(error, host), android.widget.Toast.LENGTH_LONG).show()
    }

    private fun offerConfirmation(confirmation: ExternalConfirmation) {
        if ((application as FluxApplication).container.downloadOrigin.value !== confirmation.origin) {
            reportHostChanged()
            return
        }
        confirmations.offer(confirmation)
        if (navigator.sheet == null) openNextConfirmation()
    }

    private fun showConfirmation(group: ExternalConfirmationGroup) {
        unwritableDir = group.unwritableDir
        navigator.openSheet(group.route)
    }

    private fun dismissConfirmation() {
        if (navigator.sheet == null) return
        confirmations.beginClosing()
        navigator.closeSheet()
        openNextConfirmation(afterExit = true)
    }

    private fun openNextConfirmation(afterExit: Boolean = false) {
        if (confirmationJob?.isActive == true) return
        confirmationJob = lifecycleScope.launch {
            if (afterExit) delay(SHEET_EXIT_MS) else confirmations.awaitBurst()
            while (true) {
                val next = confirmations.afterClosing() ?: break
                if ((application as FluxApplication).container.downloadOrigin.value === next.route.origin) {
                    showConfirmation(next)
                    return@launch
                }
                reportHostChanged()
            }
            torrents.closeIfIdle()
        }
    }

    /** 本机建了任务：趁窗口仍可见拉起前台服务（Android 12+ 禁止后台启动），服务在本机空闲后自行停止。 */
    private fun keepLocalDownloadsAlive(host: HostRef) {
        if (host is HostRef.Local) DownloadServiceController.start(this, "external download")
    }

    /** 分享取文本，VIEW 取 data 与浏览器 extra。 */
    private fun parse(intent: Intent?): ExternalDownload? = when (intent?.action) {
        Intent.ACTION_SEND, Intent.ACTION_SEND_MULTIPLE ->
            ExternalIntake.fromSharedText(intent.getStringExtra(Intent.EXTRA_TEXT)?.takeIf { it.isNotBlank() } ?: clipText(intent))
        Intent.ACTION_VIEW -> ExternalIntake.fromView(
            data = intent.dataString,
            userAgent = intent.getStringExtra(EXTRA_USER_AGENT),
            cookie = intent.getStringExtra(EXTRA_COOKIE),
            referer = intent.getStringExtra(EXTRA_REFERER),
            fileName = intent.getStringExtra(EXTRA_FILE_NAME),
            headersJson = intent.getStringExtra(EXTRA_HEADERS),
            hlsHint = intent.getStringExtra(EXTRA_HLS_HINT),
            routingHintsJson = intent.getStringExtra(EXTRA_CAPTURE_ROUTING_HINTS),
            saveDir = intent.getStringExtra(EXTRA_SAVE_DIR),
        )
        else -> null
    }

    /** ClipData 中首个非空文本（分享缺 `EXTRA_TEXT` 时的兜底）。 */
    private fun clipText(intent: Intent): String? {
        val clip = intent.clipData ?: return null
        for (i in 0 until clip.itemCount) {
            val text = clip.getItemAt(i).text?.toString()
            if (!text.isNullOrBlank()) return text
        }
        return null
    }

    private companion object {
        /** X 浏览器等调用外部下载器时随 VIEW 附带的请求上下文（键名区分大小写）。 */
        const val EXTRA_USER_AGENT = "User-Agent"
        const val EXTRA_COOKIE = "Cookie"
        const val EXTRA_REFERER = "Referer"

        /** 浏览器扩展经 `intent:` URI 附带的上下文，同 `fluxDown/utils/android-intent.ts`。 */
        const val EXTRA_FILE_NAME = "com.fluxdown.extra.FILE_NAME"
        const val EXTRA_HLS_HINT = "com.fluxdown.extra.HLS_HINT"
        const val EXTRA_SAVE_DIR = "com.fluxdown.extra.SAVE_DIR"
        const val EXTRA_HEADERS = "com.fluxdown.extra.HEADERS"
        const val EXTRA_CAPTURE_ROUTING_HINTS = "com.fluxdown.extra.CAPTURE_ROUTING_HINTS"
    }
}

private class ExternalSource(val host: HostRef, private val origin: SheetRoute.DownloadOrigin?) {
    suspend fun awaitSnapshot(
        container: AppContainer,
        boundOrigin: SheetRoute.DownloadOrigin? = origin,
        afterSnapshot: Long? = null,
        timeoutMs: Long? = EXTERNAL_SNAPSHOT_TIMEOUT_MS,
    ): ExternalSnapshot<SheetRoute.DownloadOrigin> = awaitExternalSnapshot(
        boundOrigin, container.downloadOrigin, container.store.state, afterSnapshot, timeoutMs,
    ) { it.host == host }
}

/** 待导入的种子；按引用区分（同一 URI 连续唤起两次也各处理一次）。 */
private class PendingTorrent(val uri: Uri, val source: ExternalSource)

/** Main-thread intake: reserve the activity before any parsing or dispatch can suspend. */
internal class ExternalIntentQueue<T : Any> {
    private val channel = Channel<T>(Channel.UNLIMITED)
    private var outstanding = 0
    val hasWork: Boolean get() = outstanding != 0

    fun enqueue(item: T) {
        outstanding++
        if (channel.trySend(item).isFailure) outstanding--
    }

    suspend fun consume(onProcessed: () -> Unit, process: suspend (T) -> Unit) {
        for (item in channel) {
            try {
                process(item)
            } finally {
                outstanding--
            }
            onProcessed()
        }
    }

    fun close() = channel.cancel()
}

private fun trustedDownloadRoots(state: HostState): Sequence<String> = sequence {
    state.config["default_save_dir"]?.let { yield(it) }
    val prefs = state.preferences
    for (category in CustomCategoryDto.fromPreference(prefs[CustomCategoryDto.PREFERENCE_KEY])) {
        if (!category.isAll && category.saveDir.isNotBlank()) yield(category.saveDir)
    }
    prefs.string(SilentCapture.LAST_SAVE_DIR_PREF, "").takeIf { it.isNotBlank() }?.let { yield(it) }
}

internal data class ExternalConfirmation(
    val request: ExternalDownload,
    val unwritableDir: String? = null,
    val targetId: String? = null,
    val origin: SheetRoute.DownloadOrigin? = null,
)

internal data class ExternalConfirmationGroup(val route: SheetRoute.NewDownload, val unwritableDir: String?)

internal class ExternalConfirmationQueue {
    private val pending = ArrayDeque<PendingGroup>()
    private val arrivals = Channel<Unit>(Channel.CONFLATED)
    val remainingGroups: Int get() = remaining
    private var remaining by mutableStateOf(0)
    private var closing = false

    private class PendingGroup(private val first: ExternalConfirmation) {
        val groupable = first.canGroup()
        private val requests = linkedMapOf(first.request.url to first.request)

        fun append(incoming: ExternalConfirmation): Boolean {
            val request = incoming.request
            // The draft addresses entries by URL and has one destination and one primary User-Agent.
            if (first.origin !== incoming.origin || first.targetId != incoming.targetId ||
                !groupable || request.url in requests ||
                first.request.headers != request.headers || first.request.autoStart != request.autoStart ||
                first.request.routingDispatchFailed != request.routingDispatchFailed || !incoming.canGroup()
            ) return false
            requests[request.url] = request
            return true
        }

        fun confirmation() = ExternalConfirmationGroup(
            SheetRoute.NewDownload(externalRequests = requests.values.toList(), targetId = first.targetId, origin = first.origin),
            first.unwritableDir,
        )
    }

    fun hasOtherSheet(sheetOpen: Boolean): Boolean = sheetOpen || closing || pending.isNotEmpty()

    fun offer(incoming: ExternalConfirmation) {
        // Only merge consecutive queued captures; never change a draft being edited or submitted.
        if (pending.lastOrNull()?.append(incoming) != true) {
            pending.addLast(PendingGroup(incoming))
            remaining = pending.size
        }
        arrivals.trySend(Unit)
    }

    suspend fun awaitBurst() {
        if (pending.size != 1 || !pending.first().groupable) return
        arrivals.tryReceive()
        withTimeoutOrNull(CONFIRMATION_MAX_WAIT_MS) {
            // Each compatible arrival restarts the quiet interval, but not the overall wait.
            while (pending.size == 1) {
                withTimeoutOrNull(CONFIRMATION_QUIET_MS) { arrivals.receive() } ?: break
            }
        }
    }

    fun beginClosing() {
        closing = true
    }

    fun afterClosing(): ExternalConfirmationGroup? {
        closing = false
        val next = pending.removeFirstOrNull()
        remaining = pending.size
        return next?.confirmation()
    }
}

private fun ExternalConfirmation.canGroup(): Boolean =
    unwritableDir == null && targetId == request.routingTargetId &&
        if (targetId == null) !CaptureDeviceRules.requiresOrigin(request) else CaptureDeviceRules.canDispatch(request)

internal class ExternalTorrentQueue<T : Any>(
    private val closeNow: () -> Unit,
    private val closeAfterToast: () -> Unit,
    private val cancelClose: () -> Unit,
    private val hasOtherSheet: () -> Boolean,
) {
    private val queue = mutableStateListOf<T>()
    val pending: List<T> get() = queue

    fun enqueue(item: T) {
        cancelClose()
        queue.add(item)
    }

    private fun removeHead(head: T): Boolean {
        if (queue.firstOrNull() !== head) return false
        queue.removeAt(0)
        return true
    }

    fun cancelWaiting(head: T, state: HostState, waitingForReconnect: Boolean = false) {
        if (state.connection is Connection.Failed || (!waitingForReconnect && !state.isReadOnly)) return
        if (!removeHead(head)) return
        cancelClose()
        closeIfIdle()
    }

    fun complete(head: T) {
        if (removeHead(head)) lingerIfIdle()
    }

    fun fail(head: T, report: () -> Unit) {
        if (!removeHead(head)) return
        report()
        lingerIfIdle()
    }

    private fun lingerIfIdle() {
        if (queue.isEmpty()) {
            cancelClose()
            closeAfterToast()
        }
    }

    fun closeIfIdle() {
        if (queue.isEmpty() && !hasOtherSheet()) closeNow()
    }
}

/** 只为已确认符合引导条件的种子创建；断连不取消已经展示的引导。 */
internal class ExternalTorrentGuide(
    private val appDir: String,
    private val guideDone: () -> Boolean,
    private val finishGuide: () -> Unit,
    val isCurrent: () -> Boolean = { true },
) {
    var saving by mutableStateOf(false)
    var selectedDirectory by mutableStateOf<String?>(null)
    private var dismissed by mutableStateOf(false)
    val resolved: Boolean get() = dismissed || guideDone()

    private sealed interface Outcome {
        data class Submit(val saveDir: String) : Outcome
        data class Fail(val error: HostException) : Outcome
    }

    fun canChooseDirectory(state: HostState, host: HostRef): Boolean =
        !saving && !resolved && state.needsPublicDownloadGuide(host, done = false, appDir = appDir)

    fun dismiss(state: HostState, host: HostRef) {
        if (saving || dismissed) return
        if (state.isReadOnly && host is HostRef.Local) {
            // 已向用户展示本机引导；跳过只写设备偏好，断连也无需修改主机配置。
            if (!guideDone()) finishGuide()
        } else {
            state.skipPublicDownloadGuide(host, guideDone(), appDir, finishGuide)
        }
        dismissed = true
    }

    /** 空字符串交给主机使用当前默认目录；一次等待只交接一次导入。 */
    suspend fun submitWhenReady(
        stateOf: () -> HostState,
        hostOf: () -> HostRef,
        onFailure: (HostException) -> Unit,
        submit: suspend (String) -> Unit,
    ) {
        val outcome = snapshotFlow<Outcome?> {
            val state = stateOf()
            val connection = state.connection
            if (connection is Connection.Failed) return@snapshotFlow Outcome.Fail(connection.error)
            if (saving || state.isReadOnly) return@snapshotFlow null
            val host = hostOf()
            val directory = selectedDirectory
            when {
                directory != null && host is HostRef.Local -> Outcome.Submit(directory)
                !resolved && state.needsPublicDownloadGuide(host, done = false, appDir = appDir) -> null
                else -> Outcome.Submit("")
            }
        }.filterNotNull().first()
        when (outcome) {
            is Outcome.Submit -> submit(outcome.saveDir)
            is Outcome.Fail -> onFailure(outcome.error)
        }
    }
}

@Composable
private fun ExternalTorrentGuideSheet(
    guide: ExternalTorrentGuide?,
    state: HostState,
    host: HostRef,
    waitingForReconnect: Boolean,
    onSkip: () -> Unit,
    onCancel: () -> Unit,
) {
    val resolved = guide?.resolved != false
    val waitingForHost = waitingForReconnect || state.isReadOnly
    FluxSheet(
        visible = !resolved || waitingForHost,
        onDismissRequest = if (resolved) onCancel else onSkip,
        dismissible = guide?.saving != true,
        title = str(if (resolved) R.string.mobileTorrentImportPending else R.string.defaultSaveDir),
    ) {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            if (resolved) {
                if (waitingForHost) {
                    FluxBanner(str(R.string.mobileTorrentImportWaitingForHost), kind = FluxBannerKind.Warn)
                    FluxButton(str(R.string.cancel), onClick = onCancel, enabled = guide?.saving != true)
                }
            } else if (guide != null) {
                if (state.isReadOnly) {
                    FluxBanner(str(R.string.mobileDownloadGuideDisconnected), kind = FluxBannerKind.Warn)
                }
                PublicDownloadGuide(
                    enabled = guide.canChooseDirectory(state, host),
                    isCurrent = guide.isCurrent,
                    onSavingChange = { guide.saving = it },
                    onSaved = { guide.selectedDirectory = it },
                    onSkip = onSkip,
                    skipEnabled = !guide.saving,
                )
            }
        }
    }
}

/** 透明舞台：展示新建下载、种子引导及其浮层。 */
@Composable
private fun ExternalDownloadStage(
    failure: HostException?,
    waitingForSnapshot: Boolean,
    unwritableDir: String?,
    remainingGroups: Int,
    onUnwritableShown: () -> Unit,
    torrents: ExternalTorrentQueue<PendingTorrent>,
    onFailureShown: () -> Unit,
    onSubmitted: (HostRef) -> Unit,
    onDismiss: () -> Unit,
) {
    val container = LocalAppContainer.current
    val nav = LocalNavigator.current
    val context = LocalContext.current
    val overlays = rememberFluxOverlayState()
    val portal = remember { FluxPortalState() }
    val scope = rememberCoroutineScope()
    val haptics = FluxTheme.haptics
    val actions = remember(overlays, haptics) {
        TaskActions(context.applicationContext, scope, { container.session }, container.store, overlays, nav, haptics) {
            container.host.value is HostRef.Local
        }
    }
    val head = torrents.pending.firstOrNull()
    val state = container.store.state.collectAsState()
    val host = container.host.collectAsState()
    val selectedOrigin = container.downloadOrigin.collectAsState()
    val settings = remember(context) { DeviceSettings.of(context) }
    val appDir = remember(context) { defaultLocalSaveDir(context).path }
    var guide by remember(head) { mutableStateOf<ExternalTorrentGuide?>(null) }
    var creating by remember(head) { mutableStateOf(false) }
    var waitingForReconnect by remember(head) { mutableStateOf(false) }
    CompositionLocalProvider(
        LocalFluxOverlays provides overlays,
        LocalTaskActions provides actions,
        LocalFluxPortal provides portal,
    ) {
        Box(Modifier.fillMaxSize()) {
            val download = nav.sheet as? SheetRoute.NewDownload
            val downloadHost = download?.origin?.host ?: host.value
            NewDownloadSheet(route = download, onDismiss = onDismiss,
                onSubmitted = { onSubmitted(downloadHost) },
                remainingCaptureGroups = remainingGroups)
            if ((waitingForSnapshot || remainingGroups > 0) && nav.sheet == null && head == null) {
                Box(Modifier.align(Alignment.Center)) {
                    FluxSpinner(label = str(R.string.mobileLoading))
                }
            }
            val activeGuide = guide
            if (head != null && !creating && state.value.connection !is Connection.Failed) key(head) {
                ExternalTorrentGuideSheet(
                    guide = activeGuide,
                    state = state.value,
                    host = head.source.host,
                    waitingForReconnect = waitingForReconnect,
                    onSkip = {
                        if (activeGuide != null && guide === activeGuide && activeGuide.isCurrent()) {
                            activeGuide.dismiss(container.store.state.value, head.source.host)
                        }
                    },
                    onCancel = {
                        if (!creating && guide === activeGuide && activeGuide?.saving != true) {
                            torrents.cancelWaiting(head, container.store.state.value, waitingForReconnect)
                        }
                    },
                )
            }
            FluxPortalHost(portal)
            FluxOverlayHost(overlays)
        }
    }
    LaunchedEffect(failure) {
        if (failure != null) {
            overlays.toast(actions.errorText(failure), FluxToastKind.Error)
            onFailureShown()
        }
    }
    LaunchedEffect(unwritableDir) {
        if (unwritableDir != null) {
            overlays.toast(context.str(R.string.mobileSaveDirNotWritable, "dir" to unwritableDir), FluxToastKind.Error)
            onUnwritableShown()
        }
    }
    // 种子逐个提交；本机首次使用应用默认目录时等用户选定目录或明确跳过。
    LaunchedEffect(head) {
        if (head == null) return@LaunchedEffect
        val hostChanged = HostException(HostErrorCode.Unavailable)
        fun fail(error: HostException) {
            torrents.fail(head) {
                guide = null
                val message = if (error === hostChanged) context.str(R.string.mobileDownloadDraftHostChanged)
                    else context.hostErrorText(error, head.source.host)
                overlays.toast(message, FluxToastKind.Error)
            }
        }
        suspend fun awaitWritable(
            origin: SheetRoute.DownloadOrigin? = null,
            afterSnapshot: Long? = null,
        ): ExternalSnapshot.Available<SheetRoute.DownloadOrigin>? {
            if (torrents.pending.firstOrNull() !== head) return null
            // The torrent waiting sheet stays cancellable during a reconnect.
            val latest = if (origin == null) head.source.awaitSnapshot(container, timeoutMs = null)
                else head.source.awaitSnapshot(container, origin, afterSnapshot, timeoutMs = null)
            if (torrents.pending.firstOrNull() !== head) return null
            when (latest) {
                is ExternalSnapshot.Available -> {
                    val connection = latest.state.connection
                    if (connection is Connection.Failed) fail(connection.error) else return latest
                }
                ExternalSnapshot.HostChanged -> fail(hostChanged)
                ExternalSnapshot.TimedOut -> fail(HostException(HostErrorCode.Timeout))
            }
            return null
        }
        val (origin, ready) = awaitWritable() ?: return@LaunchedEffect
        suspend fun submit(saveDir: String) {
            if (awaitWritable(origin) == null) return
            guide = null
            TorrentImport.submit(
                context = context,
                container = container,
                overlays = overlays,
                errorText = actions::errorText,
                uris = listOf(head.uri),
                saveDir = saveDir,
                queueId = "",
                startPaused = false,
                session = origin.session,
                beforeCreate = { afterSnapshot ->
                    if (afterSnapshot != null) {
                        creating = false
                        waitingForReconnect = true
                    }
                    awaitWritable(origin, afterSnapshot)?.state?.also {
                        waitingForReconnect = false
                        creating = true
                    }?.snapshotGeneration
                },
            ).let { if (it > 0) onSubmitted(origin.host) }
            torrents.complete(head)
        }
        if (ready.needsPublicDownloadGuide(origin.host, settings.downloadFolderGuideDone, appDir)) {
            val activeGuide = ExternalTorrentGuide(appDir, { settings.downloadFolderGuideDone }, settings::finishDownloadFolderGuide) {
                container.downloadOrigin.value === origin && torrents.pending.firstOrNull() === head
            }
            guide = activeGuide
            val displaced = HostState(connection = Connection.Failed(hostChanged))
            activeGuide.submitWhenReady(
                { if (selectedOrigin.value === origin) state.value else displaced },
                { origin.host },
                ::fail,
                ::submit,
            )
        } else {
            submit("")
        }
    }
}
