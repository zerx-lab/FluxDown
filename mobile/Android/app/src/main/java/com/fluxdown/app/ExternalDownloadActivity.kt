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
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.withResumed
import com.fluxdown.app.actions.LocalTaskActions
import com.fluxdown.app.actions.TaskActions
import com.fluxdown.app.data.DeviceSettings
import com.fluxdown.app.feature.devices.hostErrorText
import com.fluxdown.app.feature.newtask.DispatchItem
import com.fluxdown.app.feature.newtask.Dispatcher
import com.fluxdown.app.feature.newtask.UrlEntry
import com.fluxdown.app.feature.newtask.NewDownloadSheet
import com.fluxdown.app.feature.newtask.NewDownloadDraft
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
import com.fluxdown.app.ui.hasLocalNetworkAccess
import com.fluxdown.app.ui.isLocalDirWritable
import com.fluxdown.app.ui.requiresLocalNetworkAccess
import com.fluxdown.core.capture.CaptureDeviceRules
import com.fluxdown.core.capture.ExternalDownload
import com.fluxdown.core.capture.ExternalIntake
import com.fluxdown.core.capture.SilentCapture
import com.fluxdown.core.capture.TorrentFile
import com.fluxdown.core.host.HostException
import com.fluxdown.core.model.HostRef
import com.fluxdown.core.protocol.CustomCategoryDto
import com.fluxdown.core.protocol.DispatchTarget
import com.fluxdown.core.protocol.HostSection
import com.fluxdown.core.protocol.preferences
import com.fluxdown.core.store.Connection
import com.fluxdown.core.store.HostState
import com.fluxdown.fluxui.controls.FluxButton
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
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

private const val TAG = "FluxExternal"

/** 等主机首个快照（默认目录 / 队列 / 免打扰偏好都在里面）的上限；超时按当前状态继续（弹窗会显示只读提示）。 */
private const val READY_TIMEOUT_MS = 8_000L

internal suspend fun Flow<HostState>.awaitHostOutcome(): HostState =
    first { !it.isReadOnly || it.connection is Connection.Failed }

/** Re-read after resuming: a writable emission can already be stale when the waiter runs. */
internal suspend fun StateFlow<HostState>.awaitTorrentWrite(
    isCurrent: () -> Boolean,
    onFailure: (HostException) -> Unit,
): HostState? {
    while (isCurrent()) {
        val latest = value
        val connection = latest.connection
        if (connection is Connection.Failed) {
            onFailure(connection.error)
            return null
        }
        if (!latest.isReadOnly) return latest
        awaitHostOutcome()
    }
    return null
}

internal suspend fun StateFlow<HostState>.awaitCaptureSource(
    sourceHostId: String,
    host: StateFlow<HostRef>,
): HostState? {
    withTimeoutOrNull(READY_TIMEOUT_MS) {
        combine(host, this@awaitCaptureSource) { current, state ->
            current.id != sourceHostId || !state.isReadOnly || state.connection is Connection.Failed
        }.first { it }
    }
    // A readiness emission may have been superseded while the coroutine was resuming.
    return value.takeIf { host.value.id == sourceHostId && (it.info != null || !it.isReadOnly) }
}

/** An Activity can wait for resume while the same host publishes a different capture policy. */
internal suspend fun Lifecycle.resumedCaptureSource(
    state: StateFlow<HostState>,
    isCurrent: () -> Boolean,
): HostState? {
    withResumed { }
    return state.value.takeIf { isCurrent() && (it.info != null || !it.isReadOnly) }
}

internal data class SuffixCaptureRoute(
    val id: String,
    val target: DispatchTarget?,
    val portable: Boolean,
    private val silentCandidate: DispatchTarget?,
) {
    fun silentTarget(host: HostRef, hasNetworkAccess: () -> Boolean): DispatchTarget? =
        silentCandidate?.takeIf { !it.requiresLocalNetworkAccess(host) || hasNetworkAccess() }
}

internal fun HostState.suffixCaptureRoute(request: ExternalDownload): SuffixCaptureRoute? {
    val prefs = preferences
    val id = CaptureDeviceRules.targetId(prefs.string(CaptureDeviceRules.PREFERENCE_KEY, ""), request) ?: return null
    val portable = CaptureDeviceRules.canDispatch(request)
    val target = id.takeIf { portable }?.let { CaptureDeviceRules.target(it, this, inferred = true) }
    val silent = target?.takeIf {
        prefs.bool(SilentCapture.SILENT_PREF, false) && CaptureDeviceRules.readyForSilentDispatch(it) && request.autoStart != false
    }
    return SuffixCaptureRoute(id, target, portable, silent)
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
 * `fluxdown://download?…`）、系统分享、`magnet:` / `ed2k://` 链接。兼容的后续唤起只在首次提交前追加进同一表单。
 * 「免打扰下载」开启时不弹窗，按默认设置直接建任务后返回；算不出保存目录、本机目录不可写或建任务失败时退回弹窗。
 * 与主界面共用进程级 [AppContainer]（同一主机会话）。
 */
class ExternalDownloadActivity : ComponentActivity() {
    private val navigator = AppNavigator()
    private val container get() = (application as FluxApplication).container

    private val work by lazy { ViewModelProvider(this)[ExternalCaptureWork::class.java] }

    /** 按到达顺序串行处理（解析可能较重：长 Cookie / 请求头 JSON）。 */
    private val intents = Channel<ExternalCapture<Intent>>(Channel.UNLIMITED)
    private var waitingIntents = 0
    private val confirmations = ExternalConfirmationQueue()

    private val torrents = ExternalTorrentQueue<PendingTorrent>(
        closeNow = ::finishAndRemoveTask,
        closeAfterToast = ::closeAfterTorrentToast,
        cancelClose = { closeJob?.cancel() },
        hasOtherSheet = {
            waitingIntents > 0 || confirmations.hasOtherSheet(navigator.sheet != null) || work.queue.deliveryWarningPending
        },
        onRemoved = { work.queue.finish(it.capture) },
    )
    private var closeJob: Job? = null
    private var unwritableDir by mutableStateOf<String?>(null)

    /** 免打扰建任务失败的原因：交给组合层 toast 后清空。 */
    private var silentFailure by mutableStateOf<HostException?>(null)

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        work.attach(this, restoring = savedInstanceState != null) { work.queue.add(pin(intent)) }
        val confirmation = work.confirmation
        if (confirmation != null) navigator.openSheet(confirmation.route)
        work.forEachUnpresented(::schedule)
        lifecycleScope.launch {
            snapshotFlow { work.queue.pendingDeliveryWarning }.collect { pending ->
                if (pending != null) lifecycle.withResumed {
                    work.showDeliveryWarning(::showDeliveryUncertain)
                    torrents.closeIfIdle()
                }
            }
        }
        lifecycleScope.launch {
            torrents.closeIfIdle()
            for (capture in intents) {
                val next = capture.payload
                val stage = capture.stage
                if (stage == CaptureStage.Queued && withContext(Dispatchers.IO) { isTorrentView(next) }) {
                    torrents.enqueue(PendingTorrent(requireNotNull(next.data), capture))
                } else {
                    val request = if (stage is CaptureStage.Confirm && next.action == null) {
                        next.dataString?.let { ExternalDownload(it) }
                    } else withContext(Dispatchers.Default) { parse(next) }
                    when {
                        request == null -> work.queue.finish(capture)
                        stage is CaptureStage.Confirm -> presentConfirmation(capture, request, stage)
                        else -> dispatch(request, capture)
                    }
                }
                waitingIntents--
                torrents.closeIfIdle()
            }
        }
        setContent {
            FluxAppRoot(container, navigator) {
                ExternalDownloadStage(
                    failure = silentFailure,
                    unwritableDir = unwritableDir,
                    onUnwritableShown = { unwritableDir = null },
                    torrents = torrents,
                    onTorrentCreating = { work.queue.setStage(it.capture, CaptureStage.Creating) },
                    draft = work.confirmation?.draft,
                    onFailureShown = { silentFailure = null },
                    onSubmitted = { keepLocalDownloadsAlive(container) },
                    onDismiss = {
                        work.confirmation?.dismiss()
                        work.confirmation = null
                        confirmations.beginClosing()
                        navigator.closeSheet()
                    },
                    onClosed = ::advanceConfirmation,
                )
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        val capture = pin(intent)
        work.queue.add(capture)
        schedule(capture)
    }

    private fun pin(intent: Intent): ExternalCapture<Intent> {
        // Pin the current host before parsing or waiting; a background restore may still be in flight.
        val sourceHostId = container.host.value.id
        val scheme = intent.data?.scheme
        if (intent.action != Intent.ACTION_VIEW || scheme != "content" && scheme != "file") {
            container.hostSelection.supersedeHostRestore()
        }
        // Don't retain arbitrary Parcelable extras, ClipData, or file descriptors supplied by the caller.
        val payload = Intent(intent.action).apply {
            setDataAndType(intent.data, intent.type)
            when (intent.action) {
                Intent.ACTION_VIEW -> {
                    for (key in VIEW_EXTRAS) intent.getStringExtra(key)?.let { putExtra(key, it) }
                }
                Intent.ACTION_SEND, Intent.ACTION_SEND_MULTIPLE -> {
                    val text = intent.getStringExtra(Intent.EXTRA_TEXT)?.takeIf { it.isNotBlank() } ?: clipText(intent)
                    if (text != null) putExtra(Intent.EXTRA_TEXT, text)
                }
            }
        }
        return ExternalCapture(payload, sourceHostId)
    }

    private fun schedule(capture: ExternalCapture<Intent>) {
        waitingIntents++
        intents.trySend(capture)
    }

    private fun closeAfterTorrentToast() {
        closeJob = lifecycleScope.launch {
            delay(TOAST_LINGER_MS)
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
    private suspend fun dispatch(request: ExternalDownload, capture: ExternalCapture<Intent>) {
        val sourceHostId = capture.sourceHostId
        if (container.store.state.awaitCaptureSource(sourceHostId, container.host) == null) {
            offerConfirmation(capture, request, requiresTargetChoice = true)
            return
        }
        val host = container.host.value
        val session = container.session
        val isCurrent = { container.session === session && container.host.value == host }
        // Don't choose a silent route or start a write using the pre-resume settings.
        val state = lifecycle.resumedCaptureSource(container.store.state, isCurrent)
        if (state == null) {
            offerConfirmation(capture, request, requiresTargetChoice = true)
            return
        }
        val routing = state.suffixCaptureRoute(request)
        if (routing != null) {
            val rule = routing.id
            if (routing.target == null) {
                val message = if (routing.portable) R.string.captureRoutingTargetUnavailable
                    else R.string.captureRoutingContextRequired
                android.widget.Toast.makeText(this, getString(message), android.widget.Toast.LENGTH_LONG).show()
            }
            // Never interrupt silent capture with a system prompt or substitute a different route.
            val target = routing.silentTarget(host) { hasLocalNetworkAccess(this) }
            if (target != null && torrents.pending.isEmpty()) {
                work.queue.dispatchSilently(
                    capture,
                    send = {
                        Dispatcher.run(
                            listOf(DispatchItem(UrlEntry(request.url), request.fileName.takeIf(String::isNotBlank))),
                            target, null, session, isCurrent,
                        ) {}
                    },
                    onNotDelivered = {
                        val retryTargetId = rule.takeIf { isCurrent() }
                        CaptureStage.Confirm(rule, retryTargetId, unwritableDir = null, requiresTargetChoice = false)
                    },
                )
                (capture.stage as? CaptureStage.Confirm)?.let { presentConfirmation(capture, request, it) }
                return
            }
            offerConfirmation(capture, request, routingTargetId = rule, targetId = routing.target?.id)
            return
        }
        val plan = SilentCapture.plan(request, state)?.request
        if (request.hasUnusableRoutingContext) {
            android.widget.Toast.makeText(this, getString(R.string.captureRoutingContextRequired), android.widget.Toast.LENGTH_LONG).show()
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
            if (silentRequest != null) lifecycle.withResumed { }
            val latest = container.store.state.value
            if (!isCurrent()) {
                offerConfirmation(capture, request, requiresTargetChoice = true)
                return
            }
            val latestRouting = if (latest === state) null else latest.suffixCaptureRoute(request)
            if (latestRouting != null) {
                offerConfirmation(capture, request, routingTargetId = latestRouting.id, targetId = latestRouting.target?.id)
                return
            }
            if (silentRequest != null && torrents.pending.isEmpty() &&
                !latest.isReadOnly &&
                (latest === state || SilentCapture.plan(request, latest)?.request == plan) &&
                (explicitDir == null || (state.config["default_save_dir"] == latest.config["default_save_dir"] &&
                    state.sections[HostSection.agentPreferences] == latest.sections[HostSection.agentPreferences]))
            ) {
                try {
                    work.queue.setStage(capture, CaptureStage.Creating)
                    session.createTask(silentRequest)
                    work.queue.finish(capture)
                    keepLocalDownloadsAlive(container)
                    return
                } catch (e: HostException) {
                    Log.w(TAG, "silent download failed, falling back to the sheet: ${e.code} ${e.message}")
                    silentFailure = e
                    offerConfirmation(capture, request, retry = true)
                    return
                }
            }
        }
        offerConfirmation(capture, request, unwritableDir = unwritableDir)
    }

    private fun showDeliveryUncertain() {
        android.widget.Toast.makeText(this, getString(R.string.captureRoutingDeliveryUncertain), android.widget.Toast.LENGTH_LONG).show()
    }

    private fun offerConfirmation(
        capture: ExternalCapture<Intent>,
        request: ExternalDownload,
        routingTargetId: String? = request.routingTargetId,
        targetId: String? = null,
        unwritableDir: String? = null,
        requiresTargetChoice: Boolean = false,
        retry: Boolean = false,
    ) {
        val stage = CaptureStage.Confirm(routingTargetId, targetId, unwritableDir, requiresTargetChoice, retry = retry)
        work.queue.setStage(capture, stage)
        presentConfirmation(capture, request, stage)
    }

    private fun presentConfirmation(capture: ExternalCapture<Intent>, request: ExternalDownload, stage: CaptureStage.Confirm) {
        val confirmation = ExternalConfirmation.from(capture, request, stage)
        val active = work.confirmation
        confirmations.offer(active, confirmation)?.let(::showConfirmation)
    }

    private fun showConfirmation(confirmation: ExternalConfirmation) {
        val active = work.confirmation
        if (active != null) {
            active.append(confirmation)
            return
        }
        val session = ExternalConfirmationSession(confirmation, work.queue)
        work.confirmation = session
        unwritableDir = confirmation.unwritableDir
        navigator.openSheet(session.route)
    }

    private fun advanceConfirmation() {
        val next = confirmations.afterClosing()
        if (next != null) showConfirmation(next)
        else torrents.closeIfIdle()
    }

    /** 本机建了任务：趁窗口仍可见拉起前台服务（Android 12+ 禁止后台启动），服务在本机空闲后自行停止。 */
    private fun keepLocalDownloadsAlive(container: AppContainer) {
        if (container.host.value is HostRef.Local) DownloadServiceController.start(this, "external download")
    }

    /** 分享取文本，VIEW 取 data 与浏览器 extra。 */
    private fun parse(intent: Intent?): ExternalDownload? = when (intent?.action) {
        Intent.ACTION_SEND, Intent.ACTION_SEND_MULTIPLE ->
            ExternalIntake.fromSharedText(intent.getStringExtra(Intent.EXTRA_TEXT))
        Intent.ACTION_VIEW -> ExternalIntake.fromView(
            data = intent.dataString,
            userAgent = intent.getStringExtra(EXTRA_USER_AGENT),
            cookie = intent.getStringExtra(EXTRA_COOKIE),
            referer = intent.getStringExtra(EXTRA_REFERER),
            fileName = intent.getStringExtra(EXTRA_FILE_NAME),
            headersJson = intent.getStringExtra(EXTRA_HEADERS),
            browserUserAgentFallback = intent.getStringExtra(EXTRA_BROWSER_USER_AGENT_FALLBACK) == "1",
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

        /** 浏览器扩展在 Android 上经 `intent:` URI 附带的建议文件名与完整请求头（JSON 对象），同 `fluxDown/utils/android-intent.ts`。 */
        const val EXTRA_FILE_NAME = "com.fluxdown.extra.FILE_NAME"
        const val EXTRA_HEADERS = "com.fluxdown.extra.HEADERS"
        const val EXTRA_BROWSER_USER_AGENT_FALLBACK = "com.fluxdown.extra.BROWSER_USER_AGENT_FALLBACK"
        val VIEW_EXTRAS = arrayOf(
            EXTRA_USER_AGENT, EXTRA_COOKIE, EXTRA_REFERER, EXTRA_FILE_NAME, EXTRA_HEADERS, EXTRA_BROWSER_USER_AGENT_FALLBACK,
        )
    }
}

/** 待导入的种子；按引用区分（同一 URI 连续唤起两次也各处理一次）。 */
private class PendingTorrent(val uri: Uri, val capture: ExternalCapture<Intent>)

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
    val sourceHostId: String,
    val unwritableDir: String? = null,
    val targetId: String? = null,
    val requiresTargetChoice: Boolean = false,
    val capture: ExternalCapture<Intent>? = null,
    val destinationConfirmed: Boolean = false,
    val remoteSaveDir: String? = null,
    val localOptions: com.fluxdown.core.host.CreateTaskRequest? = null,
    val retry: Boolean = false,
) {
    fun route() = SheetRoute.NewDownload(
        external = request,
        targetId = targetId,
        sourceHostId = sourceHostId,
        requiresTargetChoice = requiresTargetChoice,
        destinationConfirmed = destinationConfirmed,
        remoteSaveDir = remoteSaveDir,
        localOptions = localOptions,
    )

    companion object {
        fun from(capture: ExternalCapture<Intent>, request: ExternalDownload, stage: CaptureStage.Confirm): ExternalConfirmation {
            val routed = if (request.routingTargetId == stage.routingTargetId) request else request.copy(routingTargetId = stage.routingTargetId)
            return ExternalConfirmation(
                routed, capture.sourceHostId, stage.unwritableDir, stage.targetId, stage.requiresTargetChoice,
                capture, stage.destinationConfirmed, stage.remoteSaveDir, stage.localOptions, stage.retry,
            )
        }
    }
}

internal class ExternalConfirmationQueue {
    private val pending = ArrayDeque<ExternalConfirmation>()
    private var closing = false

    fun hasOtherSheet(sheetOpen: Boolean): Boolean = sheetOpen || closing

    fun offer(active: ExternalConfirmationSession?, incoming: ExternalConfirmation): ExternalConfirmation? =
        offer(active?.first, incoming, appendable = active?.canAppend(incoming.request.url) != false)

    fun offer(current: ExternalConfirmation?, incoming: ExternalConfirmation, appendable: Boolean): ExternalConfirmation? {
        if (closing || pending.isNotEmpty() || (current != null && (!appendable || !current.canMergeWith(incoming)))) {
            pending.addLast(incoming)
            return null
        }
        return incoming
    }

    private fun ExternalConfirmation.canMergeWith(other: ExternalConfirmation): Boolean =
        sourceHostId == other.sourceHostId && targetId == other.targetId && request.url != other.request.url &&
            // The local form shares its primary UA; don't apply it to a different capture.
            request.portableBrowserUserAgent == other.request.portableBrowserUserAgent &&
            canShareDraft() && other.canShareDraft() && request.routingTargetId == other.request.routingTargetId

    private fun ExternalConfirmation.canShareDraft(): Boolean {
        if (retry || destinationConfirmed || requiresTargetChoice || unwritableDir != null ||
            remoteSaveDir != null || localOptions != null ||
            request.saveDir != null || request.autoStart != null
        ) return false
        val rule = request.routingTargetId
        return if (rule != null) rule == targetId && CaptureDeviceRules.canDispatch(request)
        else request.isCanonicalRoutingEnvelope && !request.hasUnrecognizedRoutingMetadata && request.hasPortableRequestContext()
    }

    fun beginClosing() {
        closing = true
    }

    fun afterClosing(): ExternalConfirmation? {
        closing = false
        return pending.removeFirstOrNull()
    }
}

internal class ExternalTorrentQueue<T : Any>(
    private val closeNow: () -> Unit,
    private val closeAfterToast: () -> Unit,
    private val cancelClose: () -> Unit,
    private val hasOtherSheet: () -> Boolean,
    private val onRemoved: (T) -> Unit = {},
) {
    private val queue = mutableStateListOf<T>()
    val pending: List<T> get() = queue

    fun enqueue(item: T) {
        cancelClose()
        queue.add(item)
    }

    private fun removeHead(head: T): Boolean {
        if (queue.firstOrNull() !== head) return false
        onRemoved(queue.removeAt(0))
        return true
    }

    fun cancelWaiting(head: T, state: HostState) {
        if (!state.isReadOnly || state.connection is Connection.Failed) return
        if (!removeHead(head)) return
        cancelClose()
        closeIfIdle()
    }

    fun complete(head: T) {
        if (removeHead(head)) lingerIfIdle()
    }

    fun fail(head: T, report: () -> Unit) {
        if (queue.firstOrNull() !== head) return
        queue.forEach(onRemoved)
        queue.clear()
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
    onSkip: () -> Unit,
    onCancel: () -> Unit,
) {
    val resolved = guide?.resolved != false
    FluxSheet(
        visible = !resolved || state.isReadOnly,
        onDismissRequest = if (resolved) onCancel else onSkip,
        dismissible = guide?.saving != true,
        title = str(if (resolved) R.string.mobileTorrentImportPending else R.string.defaultSaveDir),
    ) {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            if (resolved) {
                if (state.isReadOnly) {
                    FluxBanner(str(R.string.mobileTorrentImportWaitingForHost), kind = FluxBannerKind.Warn)
                    FluxButton(str(R.string.cancel), onClick = onCancel, enabled = guide?.saving != true)
                }
            } else if (guide != null) {
                if (state.isReadOnly) {
                    FluxBanner(str(R.string.mobileDownloadGuideDisconnected), kind = FluxBannerKind.Warn)
                }
                PublicDownloadGuide(
                    enabled = guide.canChooseDirectory(state, host),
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
    unwritableDir: String?,
    onUnwritableShown: () -> Unit,
    torrents: ExternalTorrentQueue<PendingTorrent>,
    onTorrentCreating: (PendingTorrent) -> Unit,
    onFailureShown: () -> Unit,
    draft: NewDownloadDraft?,
    onSubmitted: () -> Unit,
    onDismiss: () -> Unit,
    onClosed: () -> Unit,
) {
    val container = LocalAppContainer.current
    val nav = LocalNavigator.current
    val context = LocalContext.current
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    val overlays = rememberFluxOverlayState()
    val portal = remember { FluxPortalState() }
    val scope = rememberCoroutineScope()
    val haptics = FluxTheme.haptics
    val actions = remember(overlays, haptics) {
        TaskActions(context.applicationContext, scope, { container.session }, container.store, overlays, nav, haptics) {
            container.host.value is HostRef.Local
        }
    }
    val close by rememberUpdatedState(onClosed)
    val head = torrents.pending.firstOrNull()
    val state = container.store.state.collectAsState()
    val host = container.host.collectAsState()
    val settings = remember(context) { DeviceSettings.of(context) }
    val appDir = remember(context) { defaultLocalSaveDir(context).path }
    var guide by remember(head) { mutableStateOf<ExternalTorrentGuide?>(null) }
    var creating by remember(head) { mutableStateOf(false) }
    CompositionLocalProvider(
        LocalFluxOverlays provides overlays,
        LocalTaskActions provides actions,
        LocalFluxPortal provides portal,
    ) {
        Box(Modifier.fillMaxSize()) {
            NewDownloadSheet(route = nav.sheet as? SheetRoute.NewDownload, onDismiss = onDismiss, onSubmitted = onSubmitted, retainedDraft = draft)
            val activeGuide = guide
            if (head != null && !creating && state.value.connection !is Connection.Failed) key(head) {
                ExternalTorrentGuideSheet(
                    guide = activeGuide,
                    state = state.value,
                    host = host.value,
                    onSkip = {
                        if (activeGuide != null && guide === activeGuide) {
                            activeGuide.dismiss(container.store.state.value, container.host.value)
                        }
                    },
                    onCancel = {
                        if (!creating && guide === activeGuide && activeGuide?.saving != true) {
                            torrents.cancelWaiting(head, container.store.state.value)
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
    var opened by remember { mutableStateOf(false) }
    val sheet = nav.sheet
    LaunchedEffect(sheet) {
        if (sheet != null) {
            opened = true
        } else if (opened) {
            delay(SHEET_EXIT_MS)
            close()
        }
    }
    // 种子逐个提交；本机首次使用应用默认目录时等用户选定目录或明确跳过。
    LaunchedEffect(head) {
        if (head == null) return@LaunchedEffect
        fun fail(error: HostException) {
            torrents.fail(head) {
                guide = null
                overlays.toast(context.hostErrorText(error, container.host.value), FluxToastKind.Error)
            }
        }
        suspend fun awaitWritable(): HostState? = container.store.state.awaitTorrentWrite(
            isCurrent = { torrents.pending.firstOrNull() === head },
            onFailure = ::fail,
        )
        val ready = awaitWritable() ?: return@LaunchedEffect
        suspend fun submit(saveDir: String) {
            if (awaitWritable() == null) return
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
                beforeCreate = {
                    if (awaitWritable() == null) false
                    else lifecycle.withResumed {
                        onTorrentCreating(head)
                        creating = true
                        true
                    }
                },
            ).let { if (it > 0) onSubmitted() }
            torrents.complete(head)
        }
        if (ready.needsPublicDownloadGuide(container.host.value, settings.downloadFolderGuideDone, appDir)) {
            val activeGuide = ExternalTorrentGuide(appDir, { settings.downloadFolderGuideDone }, settings::finishDownloadFolderGuide)
            guide = activeGuide
            activeGuide.submitWhenReady({ state.value }, { host.value }, ::fail, ::submit)
        } else {
            submit("")
        }
    }
}
