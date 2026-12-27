package com.fluxdown.app.capture

import android.content.Context
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.SystemClock
import android.widget.Toast
import com.fluxdown.app.R
import com.fluxdown.app.diag.AppDiagnostics
import com.fluxdown.app.files.defaultLocalSaveDir
import com.fluxdown.app.files.isLocalDirWritable
import com.fluxdown.app.files.prepareLocalSaveDir
import com.fluxdown.app.host.CallRegistry
import com.fluxdown.app.host.HostContext
import com.fluxdown.app.host.HostDomain
import com.fluxdown.app.host.HostLink
import com.fluxdown.app.host.HostSurface
import com.fluxdown.app.host.LOCAL_HOST_ID
import com.fluxdown.app.host.awaitLive
import com.fluxdown.app.host.bool
import com.fluxdown.app.host.failure
import com.fluxdown.app.host.failureOf
import com.fluxdown.app.i18n.str
import com.fluxdown.app.tile.requestDownloadTile
import com.fluxdown.core.bridge.BridgeException
import com.fluxdown.core.bridge.Failure
import com.fluxdown.core.capture.CaptureDelivery
import com.fluxdown.core.capture.CapturePlan
import com.fluxdown.core.capture.CapturePlanner
import com.fluxdown.core.capture.CaptureQueue
import com.fluxdown.core.capture.CaptureRequest
import com.fluxdown.core.capture.CaptureResult
import com.fluxdown.core.capture.CaptureRoute
import com.fluxdown.core.capture.CaptureSource
import com.fluxdown.core.capture.DispatchTarget
import com.fluxdown.core.capture.ExternalSaveDir
import com.fluxdown.core.capture.IntentContent
import com.fluxdown.core.capture.IntentIntake
import com.fluxdown.core.capture.IntentRequest
import com.fluxdown.core.capture.OpeningCapture
import com.fluxdown.core.capture.PublicDownloadGuide
import com.fluxdown.core.capture.RoutingError
import com.fluxdown.core.capture.SaveDirState
import com.fluxdown.core.capture.ThisPhone
import com.fluxdown.core.capture.TorrentToken
import com.fluxdown.core.capture.attempt
import com.fluxdown.core.capture.inSlots
import com.fluxdown.core.capture.mergeSelection
import com.fluxdown.core.capture.ExternalDownload
import com.fluxdown.core.host.HostErrorCode
import com.fluxdown.core.host.HostException
import com.fluxdown.core.json.Json
import com.fluxdown.core.json.str
import com.fluxdown.core.store.HostState
import java.io.File
import java.io.FileNotFoundException
import java.io.IOException
import java.util.UUID
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.async
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/** 确认窗；[CaptureDomain] 决定它何时出现内容、何时关闭。 */
internal interface CaptureWindow {
    /** 同一个窗口在界面重建、进程重建之后不变，新开的窗口一定不同。 */
    val key: String

    /** 正在等主机：显示可以返回取消的等待状态。 */
    fun showWaiting()

    /** 需要用户确认：加载界面。 */
    fun showConfirmation()

    /** 关闭并回到来源应用。 */
    fun close()
}

/**
 * 外部唤起：识别、免打扰处理、排队交给确认窗。处理过程属于进程，不随窗口重建中断；
 * 用户关闭窗口则放弃还没处理的部分。
 */
internal class CaptureDomain(private val context: HostContext) : HostDomain {
    private class Incoming(
        val source: CaptureSource,
        /** 在后台线程解析。 */
        val parse: () -> IntentRequest,
        /** 打开窗口的那次唤起才有：系统重建窗口时会原样再交来一次。 */
        val windowKey: String?,
        val generation: Int,
        val arrivedAt: Long = SystemClock.elapsedRealtime(),

        /** 内置浏览器的请求才有。 */
        val batch: BrowserBatch? = null,
    ) {
        /** 解析出的链接；处理中途出错时用来退回确认窗。 */
        var links: IntentRequest.Links? = null
        var stage: Stage = Stage.Open
    }

    /** 一次唤起处理到了哪一步，决定意外出错时怎么收尾。 */
    private sealed interface Stage {
        /** 还没有结果，也肯定没有发出请求。 */
        data object Open : Stage

        /** 请求可能已经发出，还没有答复：不能再建一次。 */
        class Sending(val link: HostLink, val target: String?) : Stage

        /** 已经有结果，或已经交给用户确认。 */
        data object Settled : Stage
    }

    /** 内置浏览器一次交来的几项：逐项处理，全部处理完再把需要确认的合并后交给所在的界面。 */
    private class BrowserBatch(var remaining: Int, val done: () -> Unit, val deliver: (CaptureRequest) -> Unit) {
        val confirmed = ArrayList<CaptureRequest>()
    }

    private val app = context.app
    private val handled = HandledCapture(app)
    private val intake = Channel<Incoming>(Channel.UNLIMITED)
    private var outstanding = 0

    /** 用户关闭窗口后加一；之前收到的唤起不再继续。 */
    private var generation = 0

    /** 上一次等来源或存储占用了较长时间后结束的时刻；排在后面的唤起从这里起才开始等主机。 */
    private var stalledUntil = 0L

    private val queue = CaptureQueue()
    private val opening = OpeningCapture()
    private var delivery: Job? = null
    private var firstOffer = 0L
    private var lastOffer = 0L

    private var window: CaptureWindow? = null
    private var openedKey: String? = null
    private var surface: HostSurface? = null
    private var toast: Toast? = null

    /** 最近由内置浏览器直接交给界面的请求：id → 是否用默认目录。它们不排队。 */
    private val direct = LinkedHashMap<String, Boolean>()

    override fun register(calls: CallRegistry) {
        calls.on("capture.done") { args ->
            val result = CaptureResult.of(args.string("result")) ?: throw BridgeException.invalid("unknown result")
            finish(args.string("id"), result)
        }
        calls.on("tile.request") { mapOf("result" to requestDownloadTile(activity)) }
        calls.on("clipboard.read") { mapOf("text" to Clipboard.read(activity)) }
        calls.on("clipboard.write") { args ->
            Clipboard.write(activity, args.string("text"), args.boolOrNull("sensitive") == true)
        }
    }

    override fun start() {
        context.scope.launch {
            // 所有唤起共用这一个循环：无论哪一个出什么错，都不能让它退出。
            for (incoming in intake) {
                attempt { if (isCurrent(incoming)) process(incoming) }?.let { failed(incoming, it) }
                outstanding--
                attempt { incoming.batch?.let(::processed) }?.let { AppDiagnostics.failure("capture: browser hand-off failed", it) }
                attempt { settleWindow() }?.let { AppDiagnostics.failure("capture: window not updated", it) }
            }
        }
    }

    override fun onSurfaceReady(surface: HostSurface) {
        if (surface.kind != HostSurface.Kind.Capture) return
        this.surface = surface
        // 界面重建过：正在确认的请求再交一次。
        val current = queue.current
        if (current != null) surface.send("capture", current.toWire()) else deliverNext()
    }

    override fun onSurfaceDestroyed(surface: HostSurface) {
        if (this.surface === surface) this.surface = null
    }

    // ── 窗口 ──

    /** 窗口创建。[content] 为 null 表示内容已经由 [offerClipboard] 交来。 */
    fun attach(window: CaptureWindow, content: IntentContent?) {
        this.window = window
        val recreated = openedKey == window.key
        openedKey = window.key
        if (recreated || content == null) settleWindow() else accept(content, window.key)
    }

    /** 窗口已经打开时又收到一次唤起。 */
    fun accept(content: IntentContent) = accept(content, windowKey = null)

    /** 磁贴读到的剪贴板文字；没有链接时打开空的新建下载。 */
    fun offerClipboard(text: String?) =
        enqueue(CaptureSource.Tile, windowKey = null) { IntentIntake.fromText(text) ?: IntentRequest.Unrecognized }

    /**
     * 内置浏览器里触发的下载，与外部唤起走同一套免打扰、设备规则与目录校验；需要确认时交给 [deliver]，
     * 不打开确认窗。关闭确认窗不影响它。
     *
     * [items] 的每一项单独决定能否直接建任务；同一项里有多条链接时总是先确认，网页自己给出的多条链接必须放在一项里。
     * 全部处理完、需要确认的也已交出之后调用 [done]。
     */
    fun offerBrowser(items: List<List<ExternalDownload>>, done: () -> Unit = {}, deliver: (CaptureRequest) -> Unit) {
        val batch = BrowserBatch(items.size, done, deliver)
        for (downloads in items) {
            outstanding++
            val parse = { IntentRequest.Links(downloads, text = null) }
            intake.trySend(Incoming(CaptureSource.Browser, parse, windowKey = null, generation, batch = batch)).getOrThrow()
        }
    }

    private fun processed(batch: BrowserBatch) {
        if (--batch.remaining > 0) return
        try {
            for (request in mergeSelection(batch.confirmed)) {
                remember(request)
                batch.deliver(request)
            }
        } finally {
            batch.done()
        }
    }

    /** [finishing] 为 false 时只是系统回收，稍后会用同一个 key 重建。 */
    fun detach(window: CaptureWindow, finishing: Boolean) {
        if (this.window !== window) return
        this.window = null
        if (!finishing) return
        generation++
        openedKey = null
        delivery?.cancel()
        // 正在确认的那一个可能已经提交了种子，内容留给提交过程用。
        queue.current?.let { queue.finish(it.id) }
        while (true) {
            val abandoned = queue.next() ?: break
            queue.finish(abandoned.id)
            release(abandoned.torrents)
        }
    }

    private fun accept(content: IntentContent, windowKey: String?) {
        val shared = content.action == IntentIntake.ACTION_SEND || content.action == IntentIntake.ACTION_SEND_MULTIPLE
        enqueue(if (shared) CaptureSource.Share else CaptureSource.Url, windowKey) { IntentIntake.parse(content) }
    }

    private fun enqueue(source: CaptureSource, windowKey: String?, parse: () -> IntentRequest) {
        outstanding++
        intake.trySend(Incoming(source, parse, windowKey, generation)).getOrThrow()
    }

    private fun isCurrent(incoming: Incoming) = incoming.batch != null || incoming.generation == generation

    private fun settleWindow() {
        val window = window ?: return
        if (!queue.isEmpty) window.showConfirmation() else if (outstanding == 0) window.close()
    }

    // ── 处理 ──

    private suspend fun process(incoming: Incoming) {
        if (incoming.windowKey != null && handled.matches(incoming.windowKey)) {
            AppDiagnostics.event("capture: already handled before the process restarted")
            return
        }
        when (val request = withContext(Dispatchers.Default) { incoming.parse() }) {
            is IntentRequest.Links -> links(incoming, request)
            is IntentRequest.Files -> torrents(incoming, request.uris)
            IntentRequest.Unrecognized ->
                if (incoming.source == CaptureSource.Tile) {
                    offer(incoming, CaptureRequest(newId(), incoming.source, emptyList()))
                } else {
                    AppDiagnostics.event("capture: no link")
                    showToast(app.str(R.string.appCaptureNoLink))
                }
        }
    }

    /** 处理 [incoming] 时出了没有预料到的错误：记下来，并给用户一个结果。 */
    private suspend fun failed(incoming: Incoming, error: Throwable) {
        val unrecovered = attempt {
            AppDiagnostics.failure("capture: request failed", error)
            recover(incoming, error)
        } ?: return
        attempt { showToast(app.str(R.string.appErrorInternal)) }
        attempt { AppDiagnostics.failure("capture: recovery failed", unrecovered) }
    }

    private fun recover(incoming: Incoming, error: Throwable) {
        when (val stage = incoming.stage) {
            is Stage.Sending ->
                settled(incoming, stage.link, "uncertain", null, stage.target, app.str(R.string.dispatchDeliveryUncertain))
            Stage.Settled -> Unit
            Stage.Open -> {
                if (!isCurrent(incoming)) return
                val request = incoming.links
                if (request == null) {
                    showToast(app.str(R.string.appErrorInternal))
                    return
                }
                val link = context.hosts.current.value
                val plan = CapturePlanner.editOnly(request.downloads)
                    ?: CapturePlanner.confirm(incoming.source, request.downloads, link.state.value, thisPhone = null)
                confirm(Pending(incoming, link, request.text, uncheckedDir(request)), plan, fallingBack(error))
            }
        }
    }

    /** 指定的目录没有核对过，由用户确认。 */
    private fun uncheckedDir(request: IntentRequest.Links) =
        if (request.downloads.firstOrNull()?.saveDir == null) SaveDirState.None else SaveDirState.Confirm

    private suspend fun torrents(incoming: Incoming, addresses: List<String>) {
        val uris = addresses.map(Uri::parse)
        val tokens = arrayOfNulls<TorrentToken>(uris.size)
        val problems = arrayOfNulls<String>(uris.size)
        val startBefore = SystemClock.elapsedRealtime() + SHARE_TIMEOUT_MS
        try {
            inSlots(
                uris.size, PARALLEL_READS,
                mayStart = { isCurrent(incoming) && SystemClock.elapsedRealtime() < startBefore },
            ) { index ->
                val read = limited(READ_TIMEOUT_MS) { TorrentRead.from(app, uris[index]) }
                when (read) {
                    // 读一个存一个：总量由 TorrentStore 限制，不会等全部读完才一起放进去。
                    is TorrentRead.Loaded -> tokens[index] = context.torrents.add(read.name, read.data)
                    is TorrentRead.Rejected -> problems[index] = read.text
                    null -> Unit
                }
                read != null
            }
        } catch (e: Throwable) {
            release(tokens.filterNotNull())
            throw e
        }
        stalledUntil = SystemClock.elapsedRealtime()
        val loaded = tokens.filterNotNull()
        AppDiagnostics.event("capture: torrents=${loaded.size}/${uris.size}")
        if (!isCurrent(incoming)) {
            release(loaded)
            return
        }
        val firstFailed = tokens.indexOfFirst { it == null }
        if (firstFailed >= 0) showToast(problems[firstFailed] ?: TorrentRead.unreadable(app, uris[firstFailed]).text)
        if (loaded.isNotEmpty()) offer(incoming, CaptureRequest(newId(), incoming.source, emptyList(), torrents = loaded))
    }

    private suspend fun links(incoming: Incoming, request: IntentRequest.Links) {
        incoming.links = request
        val link = context.hosts.current.value
        CapturePlanner.editOnly(request.downloads)?.let { plan ->
            confirm(Pending(incoming, link, request.text, uncheckedDir(request)), plan, failure = null)
            return
        }
        var failure: Failure? = null
        val state = try {
            // 浏览器所在的界面自己显示连接状态，主机没连上时立即交给用户。
            if (incoming.batch != null) link.state.value else awaitHost(incoming, link)
        } catch (e: HostException) {
            failure = fallingBack(e)
            link.state.value
        }
        if (!isCurrent(incoming)) return
        val targets = CapturePlanner.ruleTargets(incoming.source, request.downloads, state)
        val thisPhone = thisPhone(incoming, link, targets.filterNotNull())
        if (!isCurrent(incoming)) return

        val local = link.hostId == LOCAL_HOST_ID
        // 一次唤起的多条链接共用同一个指定目录；其他主机上的路径在这里无从校验。
        val requestedDir = request.downloads.firstOrNull()?.saveDir
        val dir = when {
            requestedDir == null -> null
            !local -> ExternalSaveDir.Checked(requestedDir, SaveDirState.Confirm)
            else -> limited(WRITE_TIMEOUT_MS) { saveDirPolicy(app).check(requestedDir, ExternalSaveDir.trustedRoots(state)) }
                ?: ExternalSaveDir.Checked(requestedDir, SaveDirState.Unwritable)
        }
        val dirState = dir?.state ?: SaveDirState.None
        val downloads = if (dir == null) request.downloads else request.downloads.map { it.copy(saveDir = dir.path) }

        val needsGuide = local && needsFolderGuide(state)
        val staysHere = local || (thisPhone != null && targets.all { it != null && thisPhone.owns(it) })
        val pending = Pending(incoming, link, request.text, dirState)
        // 等待期间切换过主机就不再替用户决定下到哪里；登录状态不能不问就发给另一台主机。
        val decides = failure == null && context.hosts.current.value === link &&
            !CapturePlanner.sharesLogin(incoming.source, downloads, staysHere)
        val confirm = CapturePlanner.confirm(incoming.source, downloads, state, thisPhone)
        val plan = if (decides) {
            CapturePlanner.plan(incoming.source, downloads, dirState, state, needsGuide, thisPhone)
        } else {
            confirm
        }
        when (plan) {
            is CapturePlan.Create -> create(pending, plan, confirm)
            is CapturePlan.Dispatch -> dispatch(pending, plan)
            is CapturePlan.Confirm -> confirm(pending, plan, failure)
        }
    }

    /** 规则命中的设备 [targets] 里有这部手机时返回它。本机主机可能还在启动，等它的时限与等当前主机共用。 */
    private suspend fun thisPhone(incoming: Incoming, link: HostLink, targets: List<String>): ThisPhone? {
        val (linked, cloud) = targets.partition { it.startsWith(DispatchTarget.LINK_PREFIX) }
        val fingerprint = if (linked.isEmpty()) null else ThisPhone.fingerprintOf(context.hosts.accessKey(link.hostId))
        val local = context.hosts.local
        // 云设备是不是这部手机，只有本机主机知道。
        if (cloud.isEmpty() && linked.none(ThisPhone(fingerprint, local.state.value)::owns)) return null
        if (incoming.batch == null) {
            try {
                awaitHost(incoming, local)
            } catch (e: HostException) {
                AppDiagnostics.event("capture: this phone's own host is not available (${e.code.wire})")
            }
        }
        val state = local.state.value
        if (targets.none(ThisPhone(fingerprint, state)::owns)) return null
        return ThisPhone(fingerprint, state, needsFolderGuide(state))
    }

    /** 还没有选过保存位置，默认的又是应用专属目录，卸载时会一起删除。[state] 是本机主机的状态。 */
    suspend fun needsFolderGuide(state: HostState): Boolean {
        val appDir = limited(READ_TIMEOUT_MS) { defaultLocalSaveDir(app).path }
        return PublicDownloadGuide.isNeeded(appDir, context.prefs.bool(PublicDownloadGuide.DONE_PREF, false), state)
    }

    /** 一次唤起中与链接本身无关的部分。 */
    private class Pending(val incoming: Incoming, val link: HostLink, val text: String?, val dirState: SaveDirState)

    /** 等主机给出首个快照；从收到唤起算起，一批唤起不会逐条超时。 */
    private suspend fun awaitHost(incoming: Incoming, link: HostLink): HostState = showingWait {
        val waited = SystemClock.elapsedRealtime() - maxOf(incoming.arrivedAt, stalledUntil)
        link.awaitLive((SNAPSHOT_TIMEOUT_MS - waited).coerceAtLeast(1))
    }

    /** [block] 迟迟没有结果时让窗口显示可以取消的等待状态。 */
    private suspend fun <T> showingWait(block: suspend () -> T): T {
        val waiting = context.scope.launch {
            delay(WAITING_DELAY_MS)
            if (surface == null && queue.isEmpty) window?.showWaiting()
        }
        try {
            return block()
        } finally {
            waiting.cancel()
        }
    }

    /**
     * 在 IO 线程访问来源应用或存储卡，超时返回 null。它们可能一直没有响应，而唤起是逐个处理的，
     * 不能让一个堵住后面全部。阻塞的线程自行结束，结果丢弃。
     */
    private suspend fun <T : Any> limited(timeoutMs: Long, block: () -> T): T? {
        val work = context.scope.async(Dispatchers.IO) { block() }
        try {
            val result = showingWait { withTimeoutOrNull(timeoutMs) { work.await() } }
            if (result == null) {
                stalledUntil = SystemClock.elapsedRealtime()
                AppDiagnostics.event("capture: no response in ${timeoutMs}ms")
            }
            return result
        } finally {
            work.cancel()
        }
    }

    private suspend fun create(pending: Pending, plan: CapturePlan.Create, fallback: CapturePlan.Confirm) {
        val link = if (plan.onThisPhone) context.hosts.local else pending.link
        val local = link.hostId == LOCAL_HOST_ID
        // 指定的目录在校验时已经试写过。
        if (local && pending.dirState == SaveDirState.None) {
            saveDirProblem(plan.request.saveDir)?.let { problem ->
                confirm(pending, fallback, fallingBack(problem))
                return
            }
        }
        // 打不开会话时请求肯定没有发出，不能算作无法确认。
        val session = try {
            link.session()
        } catch (e: HostException) {
            confirm(pending, fallback, fallingBack(e))
            return
        }
        if (!begin(pending, link, target = null)) return
        val taskId = try {
            Json.parse(session.invoke(plan.method, plan.paramsJson())).str("taskId")
        } catch (e: HostException) {
            if (CaptureDelivery.isCreateUncertain(e, remote = !local)) {
                settled(
                    pending.incoming, link, "uncertain", taskId = null, target = null,
                    app.str(R.string.dispatchDeliveryUncertain),
                )
            } else {
                notSent(pending)
                confirm(pending, fallback, fallingBack(e))
            }
            return
        }
        settled(pending.incoming, link, "created", taskId, target = null, app.str(R.string.mobileDownloadStarted))
        // 前台服务只能在窗口还可见时启动。
        if (local) withTimeoutOrNull(SERVICE_START_MS) { context.localActivity.first { it.busy } }
    }

    /** 本机保存目录现在不能写入的原因；可以写入时为 null。 */
    private suspend fun saveDirProblem(dir: String): BridgeException? = try {
        val checked = limited(WRITE_TIMEOUT_MS) { prepareLocalSaveDir(dir) }
        if (checked != null) null else app.failure(
            HostErrorCode.Timeout.wire, "the save directory did not respond", R.string.mobileLocalFolderTimeout, "dir" to dir,
        )
    } catch (e: IOException) {
        app.failure(
            BridgeException.Code.IO_ERROR, "the save directory is not writable", R.string.mobileSaveDirNotWritable, "dir" to dir, cause = e,
        )
    }

    private suspend fun dispatch(pending: Pending, plan: CapturePlan.Dispatch) {
        val target = plan.target
        val session = try {
            pending.link.session()
        } catch (e: HostException) {
            dispatchFailed(pending, plan, e)
            return
        }
        if (!begin(pending, pending.link, target.id)) return
        try {
            session.invoke(plan.method, plan.paramsJson())
        } catch (e: HostException) {
            if (CaptureDelivery.isDispatchUncertain(e)) {
                settled(
                    pending.incoming, pending.link, "uncertain", null, target.id,
                    app.str(R.string.dispatchDeliveryUncertain),
                )
            } else {
                notSent(pending)
                dispatchFailed(pending, plan, e)
            }
            return
        }
        settled(
            pending.incoming, pending.link, "sent", null, target.id,
            app.str(R.string.dispatchedToDevice, "device" to target.name),
        )
    }

    /** 确定没有送达：退回确认窗，仍预选规则命中的设备。 */
    private fun dispatchFailed(pending: Pending, plan: CapturePlan.Dispatch, error: HostException) = offer(
        pending.incoming,
        CaptureRequest(
            newId(), pending.incoming.source, listOf(plan.download), pending.text,
            route = CaptureRoute(plan.target.id, RoutingError.DispatchFailed), failure = fallingBack(error),
        ),
    )

    /** 即将发出请求：先记下来，进程重建后不再重复。@return 用户是否还没有关闭窗口。 */
    private suspend fun begin(pending: Pending, link: HostLink, target: String?): Boolean {
        if (!isCurrent(pending.incoming)) return false
        pending.incoming.windowKey?.let { handled.mark(it) }
        pending.incoming.stage = Stage.Sending(link, target)
        return true
    }

    /** 确定没有送达：撤回 [begin] 的记录。同一窗口里更早一次唤起留下的记录不能动，否则它会重复建任务。 */
    private suspend fun notSent(pending: Pending) {
        pending.incoming.stage = Stage.Open
        pending.incoming.windowKey?.let { handled.unmark(it) }
    }

    private fun confirm(pending: Pending, plan: CapturePlan.Confirm, failure: Failure?) {
        // 链接都取全了、只是按设备分成几张：每张只管自己的链接，带上全文会让界面认出别张的。
        val text = pending.text.takeIf { plan.groups.size == 1 }
        for (group in plan.groups) {
            offer(
                pending.incoming,
                CaptureRequest(
                    newId(), pending.incoming.source, group.downloads, text, pending.dirState, group.route, failure,
                ),
            )
        }
    }

    /** 免打扰没有成功，改由用户确认：记下原因，并交给确认窗。 */
    private fun fallingBack(error: Throwable): Failure =
        app.failureOf(error).also { AppDiagnostics.rejected("capture: falling back to confirmation", it) }

    private fun settled(
        incoming: Incoming, link: HostLink, result: String, taskId: String?, target: String?, message: String,
    ) {
        incoming.stage = Stage.Settled
        announce(link.hostId, result, taskId, target, message)
    }

    /** 内置浏览器写盘的文件，免打扰时已在本机主机建好任务。 */
    fun announceCreated(taskId: String) =
        announce(LOCAL_HOST_ID, "created", taskId, target = null, app.str(R.string.mobileDownloadStarted))

    private fun announce(hostId: String, result: String, taskId: String?, target: String?, message: String) {
        AppDiagnostics.event("capture: silent $result")
        val event = mapOf("result" to result, "hostId" to hostId, "taskId" to taskId, "target" to target)
        // 确认窗不显示这个结果，只有它可见时也要弹 Toast。
        val shown = context.ui.mainVisible.value && context.ui.sendToVisible("capture.settled", event)
        if (!shown) showToast(message)
    }

    /** 批量唤起时只保留最后一条，不让系统逐条排队。 */
    private fun showToast(message: String) {
        toast?.cancel()
        toast = Toast.makeText(app, message, Toast.LENGTH_LONG).also(Toast::show)
    }

    // ── 交给界面 ──

    private fun offer(incoming: Incoming, request: CaptureRequest) {
        incoming.stage = Stage.Settled
        incoming.batch?.let {
            it.confirmed += request
            return
        }
        if (incoming.generation != generation) {
            release(request.torrents)
            return
        }
        lastOffer = SystemClock.elapsedRealtime()
        if (queue.isEmpty) firstOffer = lastOffer
        queue.offer(request)
        incoming.windowKey?.let { opening.offered(it, request.id) }
        // 界面加载与等待后续唤起同时进行。
        window?.showConfirmation()
        deliverNext()
    }

    private fun deliverNext() {
        if (surface == null || queue.current != null || queue.isEmpty || delivery?.isActive == true) return
        delivery = context.scope.launch {
            while (queue.mayGrow) {
                val wait = minOf(lastOffer + BURST_QUIET_MS, firstOffer + BURST_MAX_MS) - SystemClock.elapsedRealtime()
                if (wait <= 0) break
                delay(wait)
            }
            val target = surface ?: return@launch
            queue.next()?.let { target.send("capture", it.toWire()) }
        }
    }

    private fun remember(request: CaptureRequest) {
        direct[request.id] = request.downloads.none { it.saveDir != null }
        if (direct.size > MAX_DIRECT) direct.remove(direct.keys.first())
    }

    private fun finish(id: String, result: CaptureResult) {
        direct.remove(id)?.let { defaultDir ->
            // 应用自己的界面还开着，没有等到答复由它说明。
            if (result == CaptureResult.Created && defaultDir) finishFolderGuide()
            return
        }
        val request = queue.current
        if (request == null || !queue.finish(id)) throw BridgeException.notFound("capture")
        if (result.releasesTorrents) release(request.torrents)
        if (result == CaptureResult.Created && request.downloads.none { it.saveDir != null }) finishFolderGuide()
        opening.finished(id)?.let { key -> context.scope.launch { handled.mark(key) } }
        if (result == CaptureResult.Uncertain) {
            AppDiagnostics.event("capture: closed without an answer")
            // 必须在关窗之前：没有通知权限时，系统会拦下后台应用新发的 Toast，已经发出的照常显示。
            showToast(app.str(R.string.dispatchDeliveryUncertain))
        }
        if (queue.isEmpty) settleWindow() else deliverNext()
    }

    /**
     * 用户在确认窗里看着保存位置开始了下载，就算选过目录：之后免打扰可以直接建任务。
     * 否则一直用默认目录的用户，每次都会被拦下来确认。
     */
    private fun finishFolderGuide() {
        if (context.hosts.current.value !== context.hosts.local) return
        if (context.prefs.bool(PublicDownloadGuide.DONE_PREF, false)) return
        context.scope.launch { context.prefs.set(mapOf(PublicDownloadGuide.DONE_PREF to true)) }
    }

    private fun release(torrents: List<TorrentToken>) = torrents.forEach { context.torrents.remove(it.token) }

    private fun newId() = UUID.randomUUID().toString()

    private companion object {
        const val MAX_DIRECT = 32
        const val SNAPSHOT_TIMEOUT_MS = 15_000L

        /** 主机已连上时不闪现等待状态。 */
        const val WAITING_DELAY_MS = 600L

        /** 浏览器批量下载逐条唤起：安静这么久就开始确认，整批再长也不超过上限。 */
        const val BURST_QUIET_MS = 1_000L
        const val BURST_MAX_MS = 3_000L
        const val SERVICE_START_MS = 2_000L

        /** 网盘类来源可能要先下载种子。 */
        const val READ_TIMEOUT_MS = 15_000L

        /** 每个种子最多占 4 MiB，读取时还要翻倍；一次分享可能有几十个。 */
        const val PARALLEL_READS = 4

        /** 来源虽慢但一直有进展时，过了这么久也不再读新的，不让后面的唤起一直等。 */
        const val SHARE_TIMEOUT_MS = 60_000L
        const val WRITE_TIMEOUT_MS = 10_000L
    }
}

/**
 * 最近一个已经处理过首次唤起的窗口。进程被回收后系统会带着原来的 Intent 重建窗口，
 * 已经建过任务的不能再建一次。
 */
private class HandledCapture(context: Context) {
    private val file = File(context.noBackupFilesDir, "capture_handled")

    /** 按调用顺序读写：上一个窗口收尾的记录不能盖掉下一个窗口的。 */
    private val lock = Mutex()

    suspend fun matches(key: String): Boolean = locked { read() == key }

    suspend fun mark(key: String) = locked { write(key) }

    /** 只撤回 [key] 自己的记录。 */
    suspend fun unmark(key: String) = locked { if (read() == key) write("") }

    private suspend fun <T> locked(block: () -> T): T = lock.withLock { withContext(Dispatchers.IO) { block() } }

    private fun read(): String? = try {
        file.readText()
    } catch (_: FileNotFoundException) {
        null
    } catch (e: IOException) {
        AppDiagnostics.event("capture: handled marker unreadable (${e.javaClass.simpleName})")
        null
    }

    private fun write(value: String) {
        try {
            file.writeText(value)
        } catch (e: IOException) {
            AppDiagnostics.event("capture: handled marker not written (${e.javaClass.simpleName})")
        }
    }
}

private fun saveDirPolicy(context: Context): ExternalSaveDir {
    // Android 11 起其他应用即使获准访问所有文件，也改写不了 Android/data 下的应用专属目录；旧版与可移除存储
    // 没有这个保证。直接拼路径，避免 getExternalFilesDir() 提前建目录。
    val protected = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R &&
        Environment.getExternalStorageState() == Environment.MEDIA_MOUNTED &&
        Environment.isExternalStorageEmulated() && !Environment.isExternalStorageRemovable()
    ) File(Environment.getExternalStorageDirectory(), "Android/data/${context.packageName}/files") else null
    return ExternalSaveDir(
        listOf(context.dataDir, context.createDeviceProtectedStorageContext().dataDir),
        protected,
        ::isLocalDirWritable,
    )
}
